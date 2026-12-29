//! Native Windows x64 primitives for NexusMuxer:
//! Job Objects (kill-on-close), AppMutex for installer/single-instance detection,
//! child process priorities, and free disk space queries.

use std::path::{Path, PathBuf};

/// Win32 `CREATE_NO_WINDOW` flag: prevents console windows from flashing
/// when spawning external tools (ffmpeg, mkvmerge, dovi_tool, NVEncC64, etc.).
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// CPU priority class assigned to external pipeline child processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProcessPriority {
    Normal,
    /// Recommended: uses all available CPU/I/O without starving Windows or the GUI.
    #[default]
    BelowNormal,
    Idle,
}

/// Display adapter metadata read from the Windows Display class registry key.
#[derive(Debug, Clone)]
pub struct Win32DisplayAdapter {
    pub name: String,
    pub provider: Option<String>,
    pub driver_version: Option<String>,
    pub vram_mb: Option<u32>,
    pub matching_device_id: Option<String>,
}

/// Returns candidate Windows installation directories for NexusMuxer,
/// prioritizing `%ProgramFiles%\NexusMuxer` (admin installer) and
/// `%LocalAppData%\Programs\NexusMuxer` (non-admin Inno Setup `{autopf}`),
/// while retaining `%LocalAppData%\NexusMuxer` for backwards compatibility.
pub fn default_install_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let p = PathBuf::from(pf).join("NexusMuxer");
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p_programs = PathBuf::from(&local).join("Programs").join("NexusMuxer");
        if !dirs.contains(&p_programs) {
            dirs.push(p_programs);
        }
        let p = PathBuf::from(local).join("NexusMuxer");
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

/// Returns the primary installation directory (`%ProgramFiles%\NexusMuxer` or
/// `%LocalAppData%\NexusMuxer`), preferring whichever already exists on disk.
pub fn default_install_dir() -> Option<PathBuf> {
    let dirs = default_install_dirs();
    if let Some(existing) = dirs.iter().find(|d| d.is_dir()) {
        return Some(existing.clone());
    }
    dirs.into_iter().next()
}

/// Returns `%AppData%\NexusMuxer` for settings, profiles, and queue history.
pub fn default_data_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("NexusMuxer"))
}

/// Returns `%AppData%\NexusMuxer\presets` for user-created custom Smart Presets.
pub fn default_presets_dir() -> Option<PathBuf> {
    default_data_dir().map(|d| d.join("presets"))
}

/// Returns `%LocalAppData%\NexusMuxer\ocr-models` for optional local OCR models
/// (falling back to `%AppData%\NexusMuxer\ocr-models` if `LOCALAPPDATA` is unset).
pub fn default_ocr_models_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("NexusMuxer").join("ocr-models"))
        .or_else(|| default_data_dir().map(|d| d.join("ocr-models")))
}

/// Returns `%LocalAppData%\NexusMuxer\ocr-models\vision-llm` for the optional
/// local Vision-LLM OCR add-on (`llama-server.exe` + `GLM-OCR-Q8_0.gguf` + `mmproj`).
pub fn vision_llm_addon_dir() -> Option<PathBuf> {
    default_ocr_models_dir().map(|d| d.join("vision-llm"))
}

/// Normalizes long paths (>260 chars) on Windows with the extended-length `\\?\` prefix.
pub fn to_extended_length_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if s.starts_with(r"\\?\") {
            return path.to_path_buf();
        }
        if let Ok(canon) = std::fs::canonicalize(path) {
            return canon;
        }
        path.to_path_buf()
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

#[cfg(windows)]
mod imp {
    use super::ProcessPriority;
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, FALSE, HANDLE, HLOCAL,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, KEY_READ, REG_BINARY, REG_DWORD, REG_QWORD, REG_SZ,
    };
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, GetCurrentProcess, OpenProcess, OpenProcessToken, ProcessPowerThrottling,
        SetPriorityClass, SetProcessInformation, WaitForSingleObject, BELOW_NORMAL_PRIORITY_CLASS,
        IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        PROCESS_SET_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };

    /// RAII wrapper around a Windows Job Object configured with
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: when released (drop, cancellation,
    /// or daemon crash), Windows immediately terminates all assigned child processes.
    pub struct Win32JobObject {
        handle: HANDLE,
    }

    unsafe impl Send for Win32JobObject {}
    unsafe impl Sync for Win32JobObject {}

    impl Win32JobObject {
        pub fn new() -> io::Result<Self> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }

            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            let ok = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };

            if ok == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    CloseHandle(handle);
                }
                return Err(err);
            }

            Ok(Self { handle })
        }

        /// Assigns a child process (identified by PID) to this Job Object.
        pub fn assign_pid(&self, pid: u32) -> io::Result<()> {
            let proc_handle =
                unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, FALSE, pid) };
            if proc_handle.is_null() {
                return Err(io::Error::last_os_error());
            }

            let ok = unsafe { AssignProcessToJobObject(self.handle, proc_handle) };
            let err = if ok == 0 {
                Some(io::Error::last_os_error())
            } else {
                None
            };

            unsafe {
                CloseHandle(proc_handle);
            }

            match err {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }
    }

    impl Drop for Win32JobObject {
        fn drop(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.handle);
                }
            }
        }
    }

    /// Named Windows session mutex (`CreateMutexW`) used both to prevent
    /// duplicate daemon instances and to integrate with Inno Setup's `AppMutex`.
    pub struct Win32AppMutex {
        handle: HANDLE,
        already_exists: bool,
    }

    unsafe impl Send for Win32AppMutex {}
    unsafe impl Sync for Win32AppMutex {}

    impl Win32AppMutex {
        pub fn acquire(name: &str) -> io::Result<Self> {
            let wide: Vec<u16> = std::ffi::OsStr::new(name)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let handle = unsafe { CreateMutexW(std::ptr::null(), FALSE, wide.as_ptr()) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }

            let last_err = unsafe { GetLastError() };
            Ok(Self {
                handle,
                already_exists: last_err == ERROR_ALREADY_EXISTS,
            })
        }

        /// True if another process in the same session already holds this mutex.
        pub fn already_exists(&self) -> bool {
            self.already_exists
        }
    }

    impl Drop for Win32AppMutex {
        fn drop(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.handle);
                }
            }
        }
    }

    /// `SYNCHRONIZE` handle on an external process (e.g. the GUI that spawned the daemon).
    /// The handle stays open for the lifetime of the watcher so Windows PID reuse
    /// cannot cause false "process still alive" results.
    pub struct Win32ProcessWatch {
        handle: HANDLE,
    }

    unsafe impl Send for Win32ProcessWatch {}
    unsafe impl Sync for Win32ProcessWatch {}

    impl Win32ProcessWatch {
        pub fn open(pid: u32) -> io::Result<Self> {
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, FALSE, pid) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle })
        }

        /// True if the watched process has exited (for any reason, including crash).
        pub fn has_exited(&self) -> bool {
            unsafe { WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0 }
        }
    }

    impl Drop for Win32ProcessWatch {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    CloseHandle(self.handle);
                }
            }
        }
    }

    /// Sets the CPU priority class of a child process.
    pub fn set_process_priority(pid: u32, priority: ProcessPriority) -> io::Result<()> {
        let class = match priority {
            ProcessPriority::Normal => NORMAL_PRIORITY_CLASS,
            ProcessPriority::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
            ProcessPriority::Idle => IDLE_PRIORITY_CLASS,
        };

        let proc_handle = unsafe { OpenProcess(PROCESS_SET_INFORMATION, FALSE, pid) };
        if proc_handle.is_null() {
            return Err(io::Error::last_os_error());
        }

        let ok = unsafe { SetPriorityClass(proc_handle, class) };
        let err = if ok == 0 {
            Some(io::Error::last_os_error())
        } else {
            None
        };

        unsafe {
            CloseHandle(proc_handle);
        }

        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Explicitly disables Windows 10/11 EcoQoS / Power Throttling
    /// (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED`) on the child process.
    /// Prevents the Windows scheduler from parking headless (`CREATE_NO_WINDOW`)
    /// `BelowNormal` processes (e.g. single-threaded `mkvextract.exe`) on E-cores or reduced clocks,
    /// while keeping `BelowNormal` priority intact for desktop responsiveness.
    pub fn disable_process_power_throttling(pid: u32) -> io::Result<()> {
        let proc_handle = unsafe { OpenProcess(PROCESS_SET_INFORMATION, FALSE, pid) };
        if proc_handle.is_null() {
            return Err(io::Error::last_os_error());
        }

        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };

        let ok = unsafe {
            SetProcessInformation(
                proc_handle,
                ProcessPowerThrottling,
                (&state as *const PROCESS_POWER_THROTTLING_STATE).cast::<c_void>(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        };
        let err = if ok == 0 {
            Some(io::Error::last_os_error())
        } else {
            None
        };

        unsafe {
            CloseHandle(proc_handle);
        }

        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Returns free bytes available to the user on the volume containing `path`.
    /// If `path` does not exist yet, walks up to the first existing parent directory.
    pub fn free_disk_space_bytes(path: &Path) -> io::Result<u64> {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()?.join(path)
        };

        let mut probe: PathBuf = abs;
        while !probe.exists() {
            if let Some(parent) = probe.parent() {
                if parent.as_os_str().is_empty() {
                    break;
                }
                probe = parent.to_path_buf();
            } else {
                break;
            }
        }

        let wide: Vec<u16> = probe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let mut free_available: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };

        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(free_available)
        }
    }

    /// Creates a Win32 anonymous pipe with a larger kernel buffer (e.g. 8 MiB) to wire
    /// `producer.stdout` directly into `consumer.stdin`, eliminating extra RAM copies
    /// and millions of Tokio `spawn_blocking` calls on Windows.
    pub fn create_large_pipe(
        buffer_bytes: u32,
    ) -> io::Result<(std::process::Stdio, std::process::Stdio)> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::System::Pipes::CreatePipe;

        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: FALSE,
        };

        let mut read_handle: HANDLE = std::ptr::null_mut();
        let mut write_handle: HANDLE = std::ptr::null_mut();
        let ok = unsafe { CreatePipe(&mut read_handle, &mut write_handle, &sa, buffer_bytes) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }

        let read_owned = unsafe { OwnedHandle::from_raw_handle(read_handle as _) };
        let write_owned = unsafe { OwnedHandle::from_raw_handle(write_handle as _) };
        Ok((
            std::process::Stdio::from(read_owned),
            std::process::Stdio::from(write_owned),
        ))
    }

    /// Windows security descriptor (protected DACL) restricting Named Pipe access
    /// exclusively to the current user's SID and `NT AUTHORITY\SYSTEM`.
    /// Prevents other local users on shared PCs from sending commands to the daemon.
    pub struct CurrentUserPipeSecurity {
        sd_ptr: *mut c_void,
        sddl: String,
    }

    unsafe impl Send for CurrentUserPipeSecurity {}
    unsafe impl Sync for CurrentUserPipeSecurity {}

    impl CurrentUserPipeSecurity {
        pub fn new() -> io::Result<Self> {
            let mut token: HANDLE = std::ptr::null_mut();
            let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
            if ok == 0 || token.is_null() {
                return Err(io::Error::last_os_error());
            }

            let sid_res = (|| -> io::Result<String> {
                let mut needed: u32 = 0;
                unsafe {
                    GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
                }
                if needed == 0 {
                    return Err(io::Error::last_os_error());
                }

                let mut buf = vec![0u8; needed as usize];
                let ok = unsafe {
                    GetTokenInformation(
                        token,
                        TokenUser,
                        buf.as_mut_ptr().cast::<c_void>(),
                        needed,
                        &mut needed,
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }

                let token_user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
                let mut sid_wide_ptr: *mut u16 = std::ptr::null_mut();
                let ok = unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_wide_ptr) };
                if ok == 0 || sid_wide_ptr.is_null() {
                    return Err(io::Error::last_os_error());
                }

                let mut len = 0usize;
                while unsafe { *sid_wide_ptr.add(len) } != 0 {
                    len += 1;
                }
                let slice = unsafe { std::slice::from_raw_parts(sid_wide_ptr, len) };
                let sid_str = String::from_utf16_lossy(slice);
                unsafe {
                    LocalFree(sid_wide_ptr as HLOCAL);
                }
                Ok(sid_str)
            })();

            unsafe {
                CloseHandle(token);
            }
            let user_sid = sid_res?;

            // D:P = protected DACL (no inheritance), GA = Generic All for current user and SYSTEM only.
            let sddl = format!("D:P(A;;GA;;;{user_sid})(A;;GA;;;SY)");
            let sddl_wide: Vec<u16> = std::ffi::OsStr::new(&sddl)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let mut sd_ptr: *mut c_void = std::ptr::null_mut();
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl_wide.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd_ptr,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || sd_ptr.is_null() {
                return Err(io::Error::last_os_error());
            }

            Ok(Self { sd_ptr, sddl })
        }

        pub fn security_attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.sd_ptr,
                bInheritHandle: FALSE,
            }
        }

        pub fn sddl(&self) -> &str {
            &self.sddl
        }
    }

    impl Drop for CurrentUserPipeSecurity {
        fn drop(&mut self) {
            if !self.sd_ptr.is_null() {
                unsafe {
                    LocalFree(self.sd_ptr as HLOCAL);
                }
                self.sd_ptr = std::ptr::null_mut();
            }
        }
    }

    fn to_wide_z(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn read_reg_sz(hkey: HKEY, value_name: &str) -> Option<String> {
        let name_w = to_wide_z(value_name);
        let mut val_type: u32 = 0;
        let mut size: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if rc != 0 || size == 0 || val_type != REG_SZ {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                buf.as_mut_ptr(),
                &mut size,
            )
        };
        if rc != 0 || val_type != REG_SZ {
            return None;
        }
        let u16_len = (size as usize) / 2;
        let mut wide = Vec::with_capacity(u16_len);
        for chunk in buf[..u16_len * 2].chunks_exact(2) {
            let ch = u16::from_le_bytes([chunk[0], chunk[1]]);
            if ch == 0 {
                break;
            }
            wide.push(ch);
        }
        let s = String::from_utf16_lossy(&wide).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    fn read_reg_vram_mb(hkey: HKEY) -> Option<u32> {
        let qw_name = to_wide_z("HardwareInformation.qwMemorySize");
        let mut val_type: u32 = 0;
        let mut data_qword: [u8; 8] = [0; 8];
        let mut size: u32 = 8;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                qw_name.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                data_qword.as_mut_ptr(),
                &mut size,
            )
        };
        if rc == 0 && size == 8 && (val_type == REG_QWORD || val_type == REG_BINARY) {
            let bytes = u64::from_le_bytes(data_qword);
            if bytes > 0 {
                return Some((bytes / (1024 * 1024)).min(u32::MAX as u64) as u32);
            }
        }

        let mem_name = to_wide_z("HardwareInformation.MemorySize");
        let mut data_dword: [u8; 4] = [0; 4];
        size = 4;
        val_type = 0;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                mem_name.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                data_dword.as_mut_ptr(),
                &mut size,
            )
        };
        if rc == 0 && size == 4 && (val_type == REG_DWORD || val_type == REG_BINARY) {
            let bytes = u32::from_le_bytes(data_dword);
            if bytes > 0 {
                return Some(bytes / (1024 * 1024));
            }
        }
        None
    }

    /// Enumerates installed Windows display adapters from the Display class registry key.
    pub fn enumerate_display_adapters() -> Vec<super::Win32DisplayAdapter> {
        const DISPLAY_CLASS_KEY: &str =
            r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
        let class_w = to_wide_z(DISPLAY_CLASS_KEY);
        let mut root: HKEY = std::ptr::null_mut();
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                class_w.as_ptr(),
                0,
                KEY_READ,
                &mut root,
            )
        };
        if rc != 0 || root.is_null() {
            return Vec::new();
        }

        let mut adapters = Vec::new();
        let mut idx: u32 = 0;
        let mut name_buf = vec![0u16; 256];

        loop {
            let mut name_len: u32 = name_buf.len() as u32;
            let rc = unsafe {
                RegEnumKeyExW(
                    root,
                    idx,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc != 0 {
                break;
            }
            idx += 1;

            let subkey_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            if subkey_name.len() != 4 || !subkey_name.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }

            let sub_w = to_wide_z(&subkey_name);
            let mut sub: HKEY = std::ptr::null_mut();
            let rc = unsafe { RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut sub) };
            if rc != 0 || sub.is_null() {
                continue;
            }

            if let Some(desc) = read_reg_sz(sub, "DriverDesc") {
                adapters.push(super::Win32DisplayAdapter {
                    name: desc,
                    provider: read_reg_sz(sub, "ProviderName"),
                    driver_version: read_reg_sz(sub, "DriverVersion"),
                    vram_mb: read_reg_vram_mb(sub),
                    matching_device_id: read_reg_sz(sub, "MatchingDeviceId"),
                });
            }

            unsafe {
                RegCloseKey(sub);
            }
        }

        unsafe {
            RegCloseKey(root);
        }
        adapters
    }

    /// Reads the real Windows OS apps theme from `HKCU\...\Themes\Personalize\AppsUseLightTheme`
    /// (`Some(true)` = Dark mode, `Some(false)` = Light mode, `None` = unavailable).
    /// Unlike WebView2 `prefers-color-scheme`, this is unaffected by per-window theme overrides.
    pub fn is_windows_apps_dark_mode() -> Option<bool> {
        const PERSONALIZE_KEY: &str =
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
        let key_w = to_wide_z(PERSONALIZE_KEY);
        let mut hkey: HKEY = std::ptr::null_mut();
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                key_w.as_ptr(),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if rc != 0 || hkey.is_null() {
            return None;
        }

        let name_w = to_wide_z("AppsUseLightTheme");
        let mut val_type: u32 = 0;
        let mut raw: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let qrc = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                (&mut raw as *mut u32).cast::<u8>(),
                &mut size,
            )
        };
        unsafe {
            RegCloseKey(hkey);
        }

        if qrc == 0 && val_type == REG_DWORD && size == std::mem::size_of::<u32>() as u32 {
            Some(raw == 0)
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::ProcessPriority;
    use std::io;
    use std::path::Path;

    pub struct Win32JobObject;

    impl Win32JobObject {
        pub fn new() -> io::Result<Self> {
            Ok(Self)
        }
        pub fn assign_pid(&self, _pid: u32) -> io::Result<()> {
            Ok(())
        }
    }

    pub struct Win32AppMutex;

    impl Win32AppMutex {
        pub fn acquire(_name: &str) -> io::Result<Self> {
            Ok(Self)
        }
        pub fn already_exists(&self) -> bool {
            false
        }
    }

    pub struct Win32ProcessWatch;

    impl Win32ProcessWatch {
        pub fn open(_pid: u32) -> io::Result<Self> {
            Ok(Self)
        }
        pub fn has_exited(&self) -> bool {
            false
        }
    }

    pub fn set_process_priority(_pid: u32, _priority: ProcessPriority) -> io::Result<()> {
        Ok(())
    }

    pub fn disable_process_power_throttling(_pid: u32) -> io::Result<()> {
        Ok(())
    }

    pub fn free_disk_space_bytes(_path: &Path) -> io::Result<u64> {
        Ok(u64::MAX)
    }

    pub fn create_large_pipe(
        _buffer_bytes: u32,
    ) -> io::Result<(std::process::Stdio, std::process::Stdio)> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Win32 CreatePipe is not available on this platform",
        ))
    }

    pub struct CurrentUserPipeSecurity;

    impl CurrentUserPipeSecurity {
        pub fn new() -> io::Result<Self> {
            Ok(Self)
        }
        pub fn sddl(&self) -> &str {
            ""
        }
    }

    pub fn enumerate_display_adapters() -> Vec<super::Win32DisplayAdapter> {
        Vec::new()
    }

    pub fn is_windows_apps_dark_mode() -> Option<bool> {
        None
    }
}

pub use imp::{
    create_large_pipe, disable_process_power_throttling, enumerate_display_adapters,
    free_disk_space_bytes, is_windows_apps_dark_mode, set_process_priority,
    CurrentUserPipeSecurity, Win32AppMutex, Win32JobObject, Win32ProcessWatch,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_and_drops_job_object() {
        let jo = Win32JobObject::new().expect("CreateJobObjectW should succeed");
        drop(jo);
    }

    #[test]
    fn acquires_and_detects_duplicate_app_mutex() {
        let name = format!("NexusMuxerTestMutex_{}", std::process::id());
        let first = Win32AppMutex::acquire(&name).expect("First CreateMutexW should succeed");
        assert!(!first.already_exists());

        #[cfg(windows)]
        {
            let second = Win32AppMutex::acquire(&name).expect("Second CreateMutexW should succeed");
            assert!(second.already_exists());
            drop(second);
        }

        drop(first);
    }

    #[test]
    fn queries_free_disk_space_for_temp_dir() {
        let tmp = std::env::temp_dir().join("nexusmuxer_nonexistent_probe_file.mkv");
        let free = free_disk_space_bytes(&tmp).expect("GetDiskFreeSpaceExW should succeed");
        assert!(free > 0);
    }

    #[cfg(windows)]
    #[test]
    fn creates_large_os_pipe() {
        let (read_end, write_end) =
            create_large_pipe(8 * 1024 * 1024).expect("CreatePipe should succeed");
        drop(read_end);
        drop(write_end);
    }

    #[cfg(windows)]
    #[test]
    fn disables_power_throttling_on_current_process() {
        disable_process_power_throttling(std::process::id())
            .expect("SetProcessInformation(ProcessPowerThrottling) should succeed");
    }

    #[cfg(windows)]
    #[test]
    fn builds_current_user_only_pipe_security_descriptor() {
        let sec = CurrentUserPipeSecurity::new().expect("Current-user SDDL should succeed");
        let sddl = sec.sddl();
        assert!(
            sddl.starts_with("D:P(A;;GA;;;S-1-"),
            "Unexpected SDDL: {sddl}"
        );
        assert!(sddl.contains("(A;;GA;;;SY)"), "Missing SYSTEM ACL: {sddl}");
        assert!(!sddl.contains(";;;WD)"), "Must not grant access to Everyone");
        assert!(!sddl.contains(";;;AU)"), "Must not grant access to Authenticated Users");
        assert!(!sddl.contains(";;;BU)"), "Must not grant access to Users");
        let sa = sec.security_attributes();
        assert!(!sa.lpSecurityDescriptor.is_null());
    }

    #[cfg(windows)]
    #[test]
    fn enumerates_display_adapters_without_panicking() {
        let adapters = enumerate_display_adapters();
        for a in &adapters {
            assert!(!a.name.trim().is_empty());
        }
    }

    #[cfg(windows)]
    #[test]
    fn reads_windows_apps_dark_mode_without_panicking() {
        let _ = is_windows_apps_dark_mode();
    }
}
