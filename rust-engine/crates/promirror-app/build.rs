use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rustc-link-arg=/EXPORT:NvOptimusEnablement,DATA");
    println!("cargo:rustc-link-arg=/EXPORT:AmdPowerXpressRequestHighPerformance,DATA");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let local_icon = manifest_dir.join("assets").join("app.ico");
    let installer_icon = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .map(|r| r.join("installer").join("app.ico"));
    let icon_path = if local_icon.is_file() {
        local_icon
    } else if let Some(p) = installer_icon.filter(|p| p.is_file()) {
        p
    } else {
        return;
    };
    println!("cargo:rerun-if-changed={}", icon_path.display());

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("promirror_app.rc");
    let res_path = out_dir.join("promirror_app.res");

    let icon_escaped = icon_path
        .canonicalize()
        .unwrap_or(icon_path)
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "\\\\");

    let pkg_ver = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "2.4.0".to_string());
    let parts: Vec<u16> = pkg_ver
        .split('.')
        .filter_map(|s| s.parse::<u16>().ok())
        .collect();
    let v_maj = parts.first().copied().unwrap_or(2);
    let v_min = parts.get(1).copied().unwrap_or(4);
    let v_pat = parts.get(2).copied().unwrap_or(0);
    let ver_comma = format!("{v_maj},{v_min},{v_pat},0");
    let ver_dot = format!("{v_maj}.{v_min}.{v_pat}.0");

    let rc_content = format!(
        r#"1 ICON "{icon_escaped}"

1 VERSIONINFO
FILEVERSION {ver_comma}
PRODUCTVERSION {ver_comma}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "ProMirror"
            VALUE "FileDescription", "ProMirror Screen Mirroring"
            VALUE "FileVersion", "{ver_dot}"
            VALUE "InternalName", "ProMirror.exe"
            VALUE "OriginalFilename", "ProMirror.exe"
            VALUE "ProductName", "ProMirror"
            VALUE "ProductVersion", "{ver_dot}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    );

    if std::fs::write(&rc_path, rc_content).is_err() {
        return;
    }

    let mut rc_exe = PathBuf::from("rc.exe");
    let kits = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(&kits) {
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("x64").join("rc.exe"))
            .filter(|p| p.is_file())
            .collect();
        versions.sort();
        if let Some(latest) = versions.pop() {
            rc_exe = latest;
        }
    }

    let status = Command::new(&rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_path)
        .status();

    if let Ok(s) = status {
        if s.success() && res_path.is_file() {
            println!("cargo:rustc-link-arg={}", res_path.display());
        }
    }
}
