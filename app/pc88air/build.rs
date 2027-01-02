//! Embeds the Windows icon, manifest and version information. SDL needs nothing here:
//! it is linked statically on every OS (see the workspace `sdl3` dependency).

/// `build-number` in the workspace manifest; Cargo does not pass metadata to
/// build scripts.
fn build_number() -> u16 {
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    std::fs::read_to_string("../../Cargo.toml")
        .expect("read the workspace manifest")
        .lines()
        .find_map(|line| line.strip_prefix("build-number = "))
        .and_then(|number| number.parse().ok())
        .expect("Cargo.toml has a build-number from 0 to 65535")
}

/// Keeps Windows 11 24H2 and later from opening a console window when the
/// program starts outside a shell. It stays a console program, so shells wait
/// for it and `pc88air mcp` keeps its standard streams. Earlier versions ignore
/// the setting; `console::close_own` covers them.
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <consoleAllocationPolicy xmlns="http://schemas.microsoft.com/SMI/2024/WindowsSettings">detached</consoleAllocationPolicy>
    </windowsSettings>
  </application>
</assembly>
"#;

/// Resource script with the icon, the manifest and the version shown in Explorer.
fn resource_script() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let major = env!("CARGO_PKG_VERSION_MAJOR");
    let minor = env!("CARGO_PKG_VERSION_MINOR");
    let patch = env!("CARGO_PKG_VERSION_PATCH");
    let build = build_number();
    // Resource type 24 is RT_MANIFEST, and ID 1 is the one an executable uses.
    // 0x40004 is VOS_NT_WINDOWS32 and 1 is VFT_APP. The strings are US English
    // (0x0409) in Unicode (1200 = 0x04B0).
    format!(
        r#"1 ICON "pc88air.ico"
1 24 "pc88air.manifest"
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},{build}
PRODUCTVERSION {major},{minor},{patch},{build}
FILEOS 0x40004
FILETYPE 1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "PC88Air"
            VALUE "FileVersion", "{major}.{minor}.{patch}.{build}"
            VALUE "InternalName", "pc88air"
            VALUE "OriginalFilename", "pc88air.exe"
            VALUE "ProductName", "PC88Air"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    )
}

fn embed_windows_resources() {
    use std::{env, fs, path::PathBuf, process::Command};

    println!("cargo:rerun-if-changed=../../assets/pc88air.ico");
    println!("cargo:rerun-if-env-changed=RC");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    let resource = out.join("pc88air.res");
    fs::write(out.join("pc88air.rc"), resource_script()).expect("write resource script");
    fs::write(out.join("pc88air.manifest"), MANIFEST).expect("write manifest");
    fs::copy("../../assets/pc88air.ico", out.join("pc88air.ico")).expect("stage icon");
    // Plain Cargo shells often lack the SDK bin directory on PATH.
    let rc = env::var_os("RC")
        .map(PathBuf::from)
        .or_else(|| {
            let kits = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10/bin");
            let host = if cfg!(target_arch = "aarch64") {
                "arm64"
            } else {
                "x64"
            };
            fs::read_dir(kits)
                .ok()?
                .flatten()
                .map(|dir| dir.path().join(host).join("rc.exe"))
                .filter(|path| path.is_file())
                .max()
        })
        .unwrap_or_else(|| "rc.exe".into());
    let result = Command::new(rc)
        .current_dir(&out)
        .args(["/nologo", "/fo", "pc88air.res", "pc88air.rc"])
        .status()
        .expect("run Windows SDK resource compiler");
    assert!(result.success(), "could not compile the PC88Air resources");
    println!("cargo:rustc-link-arg-bin=pc88air={}", resource.display());
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        embed_windows_resources();
    }
}
