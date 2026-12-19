fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" {
        if target_env == "msvc" {
            // Increase main thread stack from 1 MiB (Windows default) to 8 MiB
            // to avoid STATUS_STACK_OVERFLOW in debug builds with async futures + schemars.
            println!("cargo:rustc-link-arg-bins=/STACK:8388608");
        } else if target_env == "gnu" {
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608");
        }
    }
}
