; NexusMuxer (NexMux) - Windows x64 Installer Script (Inno Setup 6)
; Automatically invoked by the release build workflow: scripts\build-release.ps1

#ifndef MyAppVersion
  #define MyAppVersion "1.8.0"
#endif

#define MyAppName "NexusMuxer"
#define MyAppShortName "NexMux"
#define MyAppPublisher "Edoardo Flore"
#define MyAppExeName "nexusmuxer.exe"
#define MyGuiExeName "NexusMuxer-v" + MyAppVersion + ".exe"
#define MyStagingDir "..\dist\staging"

[Setup]
AppId={{8F6E1D92-4C3B-4A8F-9E21-7D5B0F1A6C42}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion} ({#MyAppShortName})
AppPublisher={#MyAppPublisher}
AppPublisherURL=https://github.com/edoflore/nexusmuxer
AppSupportURL=https://github.com/edoflore/nexusmuxer/issues
AppUpdatesURL=https://github.com/edoflore/nexusmuxer/releases
AppMutex=NexusMuxerAppMutex,NexusMuxerGuiMutex
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\dist
OutputBaseFilename=NexusMuxer-v{#MyAppVersion}-Setup
Compression=lzma2/ultra64
SolidCompression=yes
#if VER >= 0x06070000
WizardStyle=modern dark windows11 includetitlebar
WizardBackColor=#0a0b0e
WizardSmallImageBackColor=none
#else
WizardStyle=modern
#endif
WizardImageStretch=yes
UsePreviousTasks=no
ShowLanguageDialog=yes
LanguageDetectionMethod=none
ChangesEnvironment=yes
UninstallDisplayName={#MyAppName} ({#MyAppShortName})
UninstallDisplayIcon={app}\{#MyGuiExeName}
#ifdef EnableCodeSign
SignTool=nexmuxsign
SignedUninstaller=yes
#endif
#if FileExists("..\assets\nexusmuxer.ico")
SetupIconFile=..\assets\nexusmuxer.ico
#endif
#if VER >= 0x06070000
  #if FileExists("..\assets\wizard-back.png")
WizardBackImageFile=..\assets\wizard-back.png
  #endif
  #if FileExists("..\assets\wizard-large.png")
WizardImageFile=..\assets\wizard-large.png
  #elif FileExists("..\assets\wizard-large.bmp")
WizardImageFile=..\assets\wizard-large.bmp
  #endif
  #if FileExists("..\assets\wizard-small.png")
WizardSmallImageFile=..\assets\wizard-small.png
  #elif FileExists("..\assets\wizard-small.bmp")
WizardSmallImageFile=..\assets\wizard-small.bmp
  #endif
#else
  #if FileExists("..\assets\wizard-large.bmp")
WizardImageFile=..\assets\wizard-large.bmp
  #endif
  #if FileExists("..\assets\wizard-small.bmp")
WizardSmallImageFile=..\assets\wizard-small.bmp
  #endif
#endif
LicenseFile={#MyStagingDir}\licenses\THIRD_PARTY_NOTICES.md

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "italian"; MessagesFile: "compiler:Languages\Italian.isl"
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "portuguese"; MessagesFile: "compiler:Languages\Portuguese.isl"
Name: "brazilianportuguese"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "chinesesimplified"; MessagesFile: "compiler:Default.isl,languages\ChineseSimplified.isl"
Name: "german"; MessagesFile: "compiler:Languages\German.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"

[CustomMessages]
english.CreateDesktopIcon=Create a desktop shortcut
english.ShortcutsGroup=Additional shortcuts:
english.AddToPath=Add NexusMuxer (nexusmuxer / nexmux) to the Windows system PATH
english.SystemIntegrationGroup=System integration:
english.UninstallApp=Uninstall %1
english.LaunchApp=Launch %1 v%2
english.InstallingVCRedist=Installing Microsoft Visual C++ Redistributable (x64)...
english.AppRunningPrompt=NexusMuxer is still running (open window or background engine nexusmuxer.exe).%n%nDo you want to close it automatically and continue?%nAny running jobs will be interrupted.

italian.CreateDesktopIcon=Crea un collegamento sul Desktop
italian.ShortcutsGroup=Collegamenti:
italian.AddToPath=Aggiungi NexusMuxer (nexusmuxer / nexmux) al PATH di sistema di Windows
italian.SystemIntegrationGroup=Integrazione sistema:
italian.UninstallApp=Disinstalla %1
italian.LaunchApp=Avvia %1 v%2
italian.InstallingVCRedist=Installazione di Microsoft Visual C++ Redistributable (x64)...
italian.AppRunningPrompt=NexusMuxer è ancora in esecuzione (finestra aperta oppure motore in background nexusmuxer.exe).%n%nVuoi chiuderlo automaticamente e continuare?%nEventuali job in corso verranno interrotti.

spanish.CreateDesktopIcon=Crear un acceso directo en el escritorio
spanish.ShortcutsGroup=Accesos directos adicionales:
spanish.AddToPath=Añadir NexusMuxer (nexusmuxer / nexmux) al PATH del sistema de Windows
spanish.SystemIntegrationGroup=Integración del sistema:
spanish.UninstallApp=Desinstalar %1
spanish.LaunchApp=Iniciar %1 v%2
spanish.InstallingVCRedist=Instalando Microsoft Visual C++ Redistributable (x64)...
spanish.AppRunningPrompt=NexusMuxer sigue en ejecución (ventana abierta o motor en segundo plano nexusmuxer.exe).%n%n¿Desea cerrarlo automáticamente y continuar?%nLos trabajos en curso se interrumpirán.

french.CreateDesktopIcon=Créer un raccourci sur le Bureau
french.ShortcutsGroup=Raccourcis supplémentaires :
french.AddToPath=Ajouter NexusMuxer (nexusmuxer / nexmux) au PATH système de Windows
french.SystemIntegrationGroup=Intégration système :
french.UninstallApp=Désinstaller %1
french.LaunchApp=Lancer %1 v%2
french.InstallingVCRedist=Installation de Microsoft Visual C++ Redistributable (x64)...
french.AppRunningPrompt=NexusMuxer est toujours en cours d'exécution (fenêtre ouverte ou moteur en arrière-plan nexusmuxer.exe).%n%nVoulez-vous le fermer automatiquement et continuer ?%nLes tâches en cours seront interrompues.

portuguese.CreateDesktopIcon=Criar um atalho na Área de Trabalho
portuguese.ShortcutsGroup=Atalhos adicionais:
portuguese.AddToPath=Adicionar NexusMuxer (nexusmuxer / nexmux) ao PATH do sistema do Windows
portuguese.SystemIntegrationGroup=Integração do sistema:
portuguese.UninstallApp=Desinstalar %1
portuguese.LaunchApp=Iniciar %1 v%2
portuguese.InstallingVCRedist=A instalar o Microsoft Visual C++ Redistributable (x64)...
portuguese.AppRunningPrompt=O NexusMuxer ainda está em execução (janela aberta ou motor em segundo plano nexusmuxer.exe).%n%nPretende fechá-lo automaticamente e continuar?%nAs tarefas em curso serão interrompidas.

brazilianportuguese.CreateDesktopIcon=Criar um atalho na Área de Trabalho
brazilianportuguese.ShortcutsGroup=Atalhos adicionais:
brazilianportuguese.AddToPath=Adicionar NexusMuxer (nexusmuxer / nexmux) ao PATH do sistema do Windows
brazilianportuguese.SystemIntegrationGroup=Integração do sistema:
brazilianportuguese.UninstallApp=Desinstalar %1
brazilianportuguese.LaunchApp=Iniciar %1 v%2
brazilianportuguese.InstallingVCRedist=Instalando o Microsoft Visual C++ Redistributable (x64)...
brazilianportuguese.AppRunningPrompt=O NexusMuxer ainda está em execução (janela aberta ou mecanismo em segundo plano nexusmuxer.exe).%n%nDeseja fechá-lo automaticamente e continuar?%nAs tarefas em andamento serão interrompidas.

chinesesimplified.CreateDesktopIcon=创建桌面快捷方式
chinesesimplified.ShortcutsGroup=附加快捷方式:
chinesesimplified.AddToPath=将 NexusMuxer (nexusmuxer / nexmux) 添加到 Windows 系统 PATH
chinesesimplified.SystemIntegrationGroup=系统集成:
chinesesimplified.UninstallApp=卸载 %1
chinesesimplified.LaunchApp=启动 %1 v%2
chinesesimplified.InstallingVCRedist=正在安装 Microsoft Visual C++ Redistributable (x64)...
chinesesimplified.AppRunningPrompt=NexusMuxer 仍在运行（窗口已打开或后台引擎 nexusmuxer.exe）。%n%n是否自动关闭并继续？%n正在进行的任务将被中断。

german.CreateDesktopIcon=Desktop-Verknüpfung erstellen
german.ShortcutsGroup=Zusätzliche Verknüpfungen:
german.AddToPath=NexusMuxer (nexusmuxer / nexmux) zum Windows-System-PATH hinzufügen
german.SystemIntegrationGroup=Systemintegration:
german.UninstallApp=%1 deinstallieren
german.LaunchApp=%1 v%2 starten
german.InstallingVCRedist=Microsoft Visual C++ Redistributable (x64) wird installiert...
german.AppRunningPrompt=NexusMuxer wird noch ausgeführt (geöffnetes Fenster oder Hintergrund-Engine nexusmuxer.exe).%n%nMöchten Sie es automatisch beenden und fortfahren?%nLaufende Aufträge werden abgebrochen.

russian.CreateDesktopIcon=Создать значок на Рабочем столе
russian.ShortcutsGroup=Дополнительные значки:
russian.AddToPath=Добавить NexusMuxer (nexusmuxer / nexmux) в системный PATH Windows
russian.SystemIntegrationGroup=Интеграция с системой:
russian.UninstallApp=Удалить %1
russian.LaunchApp=Запустить %1 v%2
russian.InstallingVCRedist=Установка Microsoft Visual C++ Redistributable (x64)...
russian.AppRunningPrompt=NexusMuxer всё ещё запущен (открыто окно или фоновый движок nexusmuxer.exe).%n%nЗакрыть его автоматически и продолжить?%nВыполняемые задания будут прерваны.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:ShortcutsGroup}"
Name: "addtopath"; Description: "{cm:AddToPath}"; GroupDescription: "{cm:SystemIntegrationGroup}"

[InstallDelete]
Type: files; Name: "{app}\NexusMuxer-v*.exe"
Type: files; Name: "{userdesktop}\{#MyAppName}.lnk"; Tasks: desktopicon
Type: files; Name: "{commondesktop}\{#MyAppName}.lnk"; Tasks: desktopicon; Check: IsAdminInstallMode
Type: files; Name: "{userdesktop}\{#MyAppName} *.lnk"; Tasks: desktopicon
Type: files; Name: "{commondesktop}\{#MyAppName} *.lnk"; Tasks: desktopicon; Check: IsAdminInstallMode
Type: files; Name: "{userdesktop}\{#MyAppName}-*.lnk"; Tasks: desktopicon
Type: files; Name: "{commondesktop}\{#MyAppName}-*.lnk"; Tasks: desktopicon; Check: IsAdminInstallMode

[Files]
; Versioned desktop GUI executable
Source: "{#MyStagingDir}\{#MyGuiExeName}"; DestDir: "{app}"; Flags: ignoreversion

; Rust backend daemon/CLI binary (nexmux.exe is created via NTFS hardlink in CurStepChanged)
Source: "{#MyStagingDir}\bin\nexusmuxer.exe"; DestDir: "{app}\bin"; Flags: ignoreversion

; Isolated open-source external toolchain in tools\ (including ffmpeg, gpac, nvencc, qsvencc, vceencc, subtitleedit subdirectories)
Source: "{#MyStagingDir}\tools\*"; DestDir: "{app}\tools"; Flags: ignoreversion recursesubdirs createallsubdirs

; IPC protocol v1.14.0 JSON schemas for GUI integration and external scripts
Source: "{#MyStagingDir}\schemas\*"; DestDir: "{app}\schemas"; Flags: ignoreversion recursesubdirs createallsubdirs

; Documentation, source offer, and full open-source licenses (GPL, LGPL, Apache, MIT, BSD)
Source: "{#MyStagingDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#MyStagingDir}\README.txt"; DestDir: "{app}"; Flags: ignoreversion

; Microsoft Visual C++ 2015-2022 Redistributable (x64) runtime
Source: "{#MyStagingDir}\redist\vc_redist.x64.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall; Check: NeedsVCRedist

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyGuiExeName}"
Name: "{group}\{cm:UninstallApp,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyGuiExeName}"; Tasks: desktopicon

[Run]
Filename: "{tmp}\vc_redist.x64.exe"; Parameters: "/install /quiet /norestart"; StatusMsg: "{cm:InstallingVCRedist}"; Flags: waituntilterminated; Check: NeedsVCRedist
Filename: "{app}\{#MyGuiExeName}"; Description: "{cm:LaunchApp,{#MyAppName},{#MyAppVersion}}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallDelete]
Type: files; Name: "{app}\default-language.txt"
Type: files; Name: "{app}\bin\nexmux.exe"
Type: dirifempty; Name: "{app}\bin"
Type: filesandordirs; Name: "{app}\tools\ocr\__pycache__"
Type: filesandordirs; Name: "{app}\tools\vs\__pycache__"
Type: dirifempty; Name: "{app}\tools\ocr"
Type: dirifempty; Name: "{app}\tools\vs"
Type: dirifempty; Name: "{app}\tools"
Type: dirifempty; Name: "{app}"
Type: filesandordirs; Name: "{localappdata}\NexusMuxer"
Type: filesandordirs; Name: "{localappdata}\org.nexusmuxer.app"
Type: filesandordirs; Name: "{userappdata}\NexusMuxer"
Type: filesandordirs; Name: "{userappdata}\org.nexusmuxer.app"

[Code]
#ifdef UNICODE
  #define AW "W"
#else
  #define AW "A"
#endif

function CreateHardLink(lpFileName, lpExistingFileName: string; lpSecurityAttributes: Cardinal): Boolean;
  external 'CreateHardLink{#AW}@kernel32.dll stdcall';

procedure CreateAliasExecutable(const SrcExe, AliasExe: string);
begin
  if FileExists(AliasExe) then
    DeleteFile(AliasExe);
  if not CreateHardLink(AliasExe, SrcExe, 0) then
  begin
    // Automatic fallback for non-NTFS volumes (e.g. exFAT)
    CopyFile(SrcExe, AliasExe, False);
  end;
end;

const
  NexusMuxerMutexes = 'NexusMuxerAppMutex,NexusMuxerGuiMutex';

// Detects both the GUI and the headless daemon (which runs with CREATE_NO_WINDOW and is invisible)
// and, after user confirmation, terminates them before the standard AppMutex check triggers.
// Installer executables (NexusMuxer-v*-Setup) are excluded from the filter.
function CloseRunningNexusMuxer(): Boolean;
var
  ResultCode, I: Integer;
  PsCmd: string;
begin
  Result := True;
  if not CheckForMutexes(NexusMuxerMutexes) then
    Exit;

  if SuppressibleMsgBox(CustomMessage('AppRunningPrompt'), mbConfirmation, MB_YESNO, IDYES) <> IDYES then
  begin
    Result := False;
    Exit;
  end;

  PsCmd :=
    '$gui = Get-Process -Name ''NexusMuxer-v*'' -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -notlike ''*Setup*'' }; ' +
    'if ($gui) { $gui | Stop-Process -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 300 }; ' +
    'Get-Process -Name ''nexusmuxer'',''nexmux'' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue; ' +
    'Get-CimInstance -ClassName Win32_Process -ErrorAction SilentlyContinue | Where-Object { $_.Name -eq ''llama-server.exe'' -and $_.CommandLine -like ''*NexusMuxer*ocr-models*'' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }; ' +
    'Get-CimInstance -ClassName Win32_Process -ErrorAction SilentlyContinue | Where-Object { $_.Name -eq ''msedgewebview2.exe'' -and $_.CommandLine -like ''*org.nexusmuxer.app*'' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }';
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "' + PsCmd + '"',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode);

  // Wait for mutexes to be released (max ~10s); if still held, fall back to standard AppMutex prompt.
  for I := 1 to 40 do
  begin
    if not CheckForMutexes(NexusMuxerMutexes) then
      Exit;
    Sleep(250);
  end;
end;

function InitializeSetup(): Boolean;
begin
  Result := CloseRunningNexusMuxer();
end;

function InitializeUninstall(): Boolean;
begin
  Result := CloseRunningNexusMuxer();
end;

function NeedsVCRedist(): Boolean;
var
  Installed, Major, Minor: Cardinal;
begin
  // Standard non-admin users cannot silently install system-wide VC++ Redistributable.
  if not IsAdminInstallMode then
  begin
    Result := False;
    Exit;
  end;

  Result := True;
  if RegQueryDWordValue(HKLM, 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64', 'Installed', Installed) then
  begin
    if Installed = 1 then
    begin
      if RegQueryDWordValue(HKLM, 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64', 'Major', Major) and
         RegQueryDWordValue(HKLM, 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64', 'Minor', Minor) then
      begin
        if (Major > 14) or ((Major = 14) and (Minor >= 40)) then
          Result := False;
      end;
    end;
  end;
end;

procedure AddDirToPath(const DirToAdd: string);
var
  RootKey: Integer;
  SubKeyName, OldPath, UpperOld, UpperDir: string;
begin
  if IsAdminInstallMode then
  begin
    RootKey := HKLM;
    SubKeyName := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  end
  else
  begin
    RootKey := HKCU;
    SubKeyName := 'Environment';
  end;

  if not RegQueryStringValue(RootKey, SubKeyName, 'Path', OldPath) then
    OldPath := '';

  UpperOld := ';' + UpperCase(OldPath) + ';';
  UpperDir := ';' + UpperCase(DirToAdd) + ';';

  if Pos(UpperDir, UpperOld) = 0 then
  begin
    if (Length(OldPath) > 0) and (OldPath[Length(OldPath)] <> ';') then
      OldPath := OldPath + ';';
    OldPath := OldPath + DirToAdd;
    RegWriteExpandStringValue(RootKey, SubKeyName, 'Path', OldPath);
  end;
end;

procedure RemoveDirFromPathInHive(const RootKey: Integer; const SubKeyName, DirToRemove: string);
var
  OldPath, NewPath, Entry, UpperTarget: string;
  P: Integer;
begin
  if not RegQueryStringValue(RootKey, SubKeyName, 'Path', OldPath) then
    Exit;

  UpperTarget := UpperCase(DirToRemove);
  NewPath := '';

  while Length(OldPath) > 0 do
  begin
    P := Pos(';', OldPath);
    if P = 0 then
    begin
      Entry := OldPath;
      OldPath := '';
    end
    else
    begin
      Entry := Copy(OldPath, 1, P - 1);
      Delete(OldPath, 1, P);
    end;

    if (Length(Entry) > 0) and (UpperCase(Entry) <> UpperTarget) then
    begin
      if Length(NewPath) > 0 then
        NewPath := NewPath + ';';
      NewPath := NewPath + Entry;
    end;
  end;

  RegWriteExpandStringValue(RootKey, SubKeyName, 'Path', NewPath);
end;

function MapInstallerLangToAppCode(const LangName: string): string;
begin
  if LangName = 'italian' then
    Result := 'it'
  else if LangName = 'english' then
    Result := 'en'
  else if LangName = 'spanish' then
    Result := 'es'
  else if LangName = 'french' then
    Result := 'fr'
  else if (LangName = 'portuguese') or (LangName = 'brazilianportuguese') then
    Result := 'pt'
  else if LangName = 'chinesesimplified' then
    Result := 'zh'
  else if LangName = 'german' then
    Result := 'de'
  else if LangName = 'russian' then
    Result := 'ru'
  else
    Result := 'en';
end;

procedure WriteAppLanguageConfig(const LangCode: string);
var
  DefaultLangFile, DataDir, SettingsFile, SettingsJson: string;
begin
  DefaultLangFile := ExpandConstant('{app}\default-language.txt');
  SaveStringToFile(DefaultLangFile, LangCode, False);

  DataDir := ExpandConstant('{userappdata}\NexusMuxer');
  if ForceDirectories(DataDir) then
  begin
    SettingsFile := DataDir + '\settings.json';
    if not FileExists(SettingsFile) then
    begin
      SettingsJson := '{' + #13#10 + '  "language": "' + LangCode + '"' + #13#10 + '}' + #13#10;
      SaveStringToFile(SettingsFile, SettingsJson, False);
    end;
  end;
end;

procedure RemoveLegacyDesktopShortcutsInDir(const DirPath, CurrentTargetUpper: string);
var
  Shell, Shortcut: Variant;
  FindRec: TFindRec;
  LnkPath, RawTarget, TargetUpper: string;
begin
  if (DirPath = '') or (not DirExists(DirPath)) then
    Exit;

  try
    Shell := CreateOleObject('WScript.Shell');
  except
    Exit;
  end;

  if FindFirst(DirPath + '\*.lnk', FindRec) then
  begin
    try
      repeat
        if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
        begin
          LnkPath := DirPath + '\' + FindRec.Name;
          RawTarget := '';
          TargetUpper := '';
          try
            Shortcut := Shell.CreateShortcut(LnkPath);
            RawTarget := Shortcut.TargetPath;
            TargetUpper := UpperCase(Trim(RawTarget));
          except
            TargetUpper := '';
          end;

          if (TargetUpper <> '') and (TargetUpper <> CurrentTargetUpper) then
          begin
            if (Pos('\NEXUSMUXER-V', TargetUpper) > 0) or
               (Pos('\NEXUSMUXER-GUI.EXE', TargetUpper) > 0) or
               (Pos('\NEXUSMUXER\NEXUSMUXER', TargetUpper) > 0) then
            begin
              DeleteFile(LnkPath);
            end;
          end;
        end;
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;
end;

procedure RemoveObsoleteDesktopShortcuts();
var
  CurrentTargetUpper, UserDesktop, CommonDesktop: string;
begin
  CurrentTargetUpper := UpperCase(ExpandConstant('{app}\{#MyGuiExeName}'));
  UserDesktop := ExpandConstant('{userdesktop}');
  CommonDesktop := ExpandConstant('{commondesktop}');

  RemoveLegacyDesktopShortcutsInDir(UserDesktop, CurrentTargetUpper);
  if IsAdminInstallMode and (UpperCase(CommonDesktop) <> UpperCase(UserDesktop)) then
    RemoveLegacyDesktopShortcutsInDir(CommonDesktop, CurrentTargetUpper);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  BinDir, MainExe: string;
begin
  if CurStep = ssInstall then
  begin
    if WizardIsTaskSelected('desktopicon') then
      RemoveObsoleteDesktopShortcuts();
  end
  else if CurStep = ssPostInstall then
  begin
    BinDir := ExpandConstant('{app}\bin');
    MainExe := BinDir + '\nexusmuxer.exe';

    // Create NTFS hardlink nexmux.exe -> nexusmuxer.exe (zero duplicated disk space)
    CreateAliasExecutable(MainExe, BinDir + '\nexmux.exe');

    if WizardIsTaskSelected('addtopath') then
      AddDirToPath(BinDir);

    // Save the language chosen in the installer for the NexusMuxer GUI
    WriteAppLanguageConfig(MapInstallerLangToAppCode(ActiveLanguage));
  end;
end;

procedure StopNexusMuxerWebView2();
var
  ResultCode: Integer;
  PsCmd: string;
begin
  PsCmd :=
    'Get-CimInstance -ClassName Win32_Process -ErrorAction SilentlyContinue | ' +
    'Where-Object { $_.Name -eq ''msedgewebview2.exe'' -and $_.CommandLine -like ''*org.nexusmuxer.app*'' } | ' +
    'ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }';
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "' + PsCmd + '"',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

procedure RemoveDirTreeWithRetry(const DirPath: string);
var
  Attempt: Integer;
begin
  if (DirPath = '') or (not DirExists(DirPath)) then
    Exit;

  for Attempt := 1 to 4 do
  begin
    if DelTree(DirPath, True, True, True) or (not DirExists(DirPath)) then
      Exit;
    if Attempt = 1 then
      StopNexusMuxerWebView2();
    Sleep(350);
  end;
end;

procedure RemoveResidualUserData();
var
  SubKeys: TArrayOfString;
  ProfileDir, SysDrive: string;
  I: Integer;
begin
  // Always clean the active user's Local and Roaming AppData folders (including redirected paths).
  RemoveDirTreeWithRetry(ExpandConstant('{localappdata}\NexusMuxer'));
  RemoveDirTreeWithRetry(ExpandConstant('{localappdata}\org.nexusmuxer.app'));
  RemoveDirTreeWithRetry(ExpandConstant('{userappdata}\NexusMuxer'));
  RemoveDirTreeWithRetry(ExpandConstant('{userappdata}\org.nexusmuxer.app'));

  // For system-wide (admin) uninstalls, also clean residual data across all local user profiles
  // (e.g. when uninstalling via UAC elevation under a separate admin account or multi-user PC).
  if IsAdminInstallMode then
  begin
    SysDrive := GetEnv('SystemDrive');
    if RegGetSubkeyNames(HKLM, 'SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList', SubKeys) then
    begin
      for I := 0 to GetArrayLength(SubKeys) - 1 do
      begin
        if Pos('S-1-5-21-', UpperCase(SubKeys[I])) = 1 then
        begin
          if RegQueryStringValue(HKLM, 'SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\' + SubKeys[I], 'ProfileImagePath', ProfileDir) then
          begin
            ProfileDir := Trim(ProfileDir);
            if (SysDrive <> '') and (Pos('%SYSTEMDRIVE%', UpperCase(ProfileDir)) = 1) then
              ProfileDir := SysDrive + Copy(ProfileDir, 14, Length(ProfileDir));
            ProfileDir := RemoveBackslashUnlessRoot(ProfileDir);
            if (ProfileDir <> '') and DirExists(ProfileDir) then
            begin
              RemoveDirTreeWithRetry(ProfileDir + '\AppData\Local\NexusMuxer');
              RemoveDirTreeWithRetry(ProfileDir + '\AppData\Local\org.nexusmuxer.app');
              RemoveDirTreeWithRetry(ProfileDir + '\AppData\Roaming\NexusMuxer');
              RemoveDirTreeWithRetry(ProfileDir + '\AppData\Roaming\org.nexusmuxer.app');
            end;
          end;
        end;
      end;
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  BinDir: string;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    BinDir := ExpandConstant('{app}\bin');
    if IsAdminInstallMode then
      RemoveDirFromPathInHive(HKLM, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', BinDir);
    RemoveDirFromPathInHive(HKCU, 'Environment', BinDir);
    RemoveResidualUserData();
  end;
end;
