//! Embeds Windows Explorer icon, Per-Monitor V2 DPI manifest, and version metadata
//! into `Noise.exe` when building with `--features windows-desktop` on Windows.
//! Completely skipped on non-Windows targets (e.g. Linux Docker server builds).

fn main() {
    println!("cargo:rerun-if-changed=desktop/Noise.manifest");
    println!("cargo:rerun-if-changed=Cargo.toml");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_none()
        || std::env::var_os("CARGO_FEATURE_WINDOWS_DESKTOP").is_none()
    {
        return;
    }

    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "release".into());
    let ico_path = manifest_dir
        .join("target")
        .join(&profile)
        .join("desktop-brand")
        .join("Noise.ico");
    let manifest_path = manifest_dir.join("desktop").join("Noise.manifest");

    let ver = env!("CARGO_PKG_VERSION");
    let mut parts = ver.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let major = parts.next().unwrap_or(1);
    let minor = parts.next().unwrap_or(4);
    let patch = parts.next().unwrap_or(0);

    let mut rc = String::new();
    if ico_path.exists() {
        println!("cargo:rerun-if-changed={}", ico_path.display());
        let escaped = ico_path.display().to_string().replace('\\', "\\\\");
        rc.push_str(&format!("1 ICON \"{escaped}\"\n"));
    }
    if manifest_path.exists() {
        let escaped = manifest_path.display().to_string().replace('\\', "\\\\");
        rc.push_str(&format!("1 24 \"{escaped}\"\n"));
    }
    rc.push_str(&format!(
        r#"1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Noise"
      VALUE "FileDescription", "Noise Desktop Client"
      VALUE "FileVersion", "{major}.{minor}.{patch}.0"
      VALUE "InternalName", "Noise"
      VALUE "OriginalFilename", "Noise.exe"
      VALUE "ProductName", "Noise"
      VALUE "ProductVersion", "{ver}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    ));

    let rc_file = out_dir.join("noise_desktop.rc");
    let res_file = out_dir.join("noise_desktop.res");
    if std::fs::write(&rc_file, &rc).is_err() {
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        return;
    };
    let status = std::process::Command::new(rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();
    if let Ok(s) = status
        && s.success()
        && res_file.exists()
    {
        println!("cargo:rustc-link-arg-bin=Noise={}", res_file.display());
    }
}

fn find_rc_exe() -> Option<std::path::PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let kits = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(kits) {
        let mut versions: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        versions.sort();
        for dir in versions.into_iter().rev() {
            let candidate = dir.join("x64").join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
