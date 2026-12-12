//! Embeds Windows Explorer icon, Per-Monitor V2 DPI manifest, and version metadata
//! into `Noise.exe` when building with `--features windows-desktop` on Windows.
//! Completely skipped on non-Windows targets (e.g. Linux Docker server builds).

fn main() {
    println!("cargo:rerun-if-changed=desktop/Noise.manifest");
    println!("cargo:rerun-if-changed=Cargo.toml");

    // Noise for Windows' own version: the package version with the desktop
    // prerelease tag (`[package.metadata.noise] desktop_prerelease`).
    let ver = env!("CARGO_PKG_VERSION");
    let prerelease = desktop_prerelease();
    let desktop_version = if prerelease.is_empty() { ver.to_owned() } else { format!("{ver}-{prerelease}") };
    println!("cargo:rustc-env=NOISE_DESKTOP_VERSION={desktop_version}");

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

    let mut parts = ver.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let major = parts.next().unwrap_or(1);
    let minor = parts.next().unwrap_or(4);
    let patch = parts.next().unwrap_or(0);
    // The fourth field orders release candidates below their release (see
    // `fourth_field`), so Windows Installer's file versioning always
    // replaces an rc's binaries with the final ones.
    let build = fourth_field(&prerelease);

    use std::fmt::Write;
    let mut rc = String::new();
    if ico_path.exists() {
        println!("cargo:rerun-if-changed={}", ico_path.display());
        let escaped = ico_path.display().to_string().replace('\\', "\\\\");
        let _ = writeln!(rc, "1 ICON \"{escaped}\"");
    }
    if manifest_path.exists() {
        let escaped = manifest_path.display().to_string().replace('\\', "\\\\");
        let _ = writeln!(rc, "1 24 \"{escaped}\"");
    }
    let _ = write!(
        rc,
        r#"1 VERSIONINFO
FILEVERSION {major},{minor},{patch},{build}
PRODUCTVERSION {major},{minor},{patch},{build}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Noise"
      VALUE "FileDescription", "Noise"
      VALUE "FileVersion", "{major}.{minor}.{patch}.{build}"
      VALUE "InternalName", "Noise"
      VALUE "OriginalFilename", "Noise.exe"
      VALUE "ProductName", "Noise"
      VALUE "ProductVersion", "{desktop_version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    );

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

/// `desktop_prerelease` from Cargo.toml's `[package.metadata.noise]`
/// ("" when absent): letters, digits and dots only.
fn desktop_prerelease() -> String {
    let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("Cargo.toml");
    let text = std::fs::read_to_string(manifest).unwrap_or_default();
    let value = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("desktop_prerelease"))
        .filter_map(|rest| rest.trim().strip_prefix('='))
        .map(|v| v.trim().trim_matches('"').to_owned())
        .next()
        .unwrap_or_default();
    assert!(
        value.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'),
        "desktop_prerelease must be like rc.3"
    );
    value
}

/// The version's fourth field, for FILEVERSION and the MSI's Version
/// (desktop/package.ps1 computes the same):
///
/// - `rc.N` (1..=999): N. 2.0.0-rc.3 is 2.0.0.3.
/// - the final release (no prerelease): 1000. 2.0.0 is 2.0.0.1000, above
///   every rc of 2.0.0, so the installer replaces rc binaries (file
///   versioning compares all four fields).
/// - any other prerelease: 0, below every rc.
///
/// The MSI upgrade path stays silent: Windows Installer compares only the
/// first three fields of the product version, and `MajorUpgrade
/// AllowSameVersionUpgrades` upgrades 2.0.0 (rc.2's MSI), 2.0.0.3 and
/// 2.0.0.1000 over one another in that order.
fn fourth_field(prerelease: &str) -> u32 {
    if prerelease.is_empty() {
        return 1000;
    }
    prerelease
        .strip_prefix("rc.")
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| (1..=999).contains(n))
        .unwrap_or(0)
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
