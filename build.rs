use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_windows_rc() -> Option<PathBuf> {
    if Command::new("rc.exe")
        .arg("/?")
        .output()
        .map(|_| true)
        .unwrap_or(false)
    {
        return Some(PathBuf::from("rc.exe"));
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(kits_bin) {
        let mut versions: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path().join("x64").join("rc.exe")))
            .filter(|p| p.is_file())
            .collect();
        versions.sort();
        if let Some(latest) = versions.pop() {
            return Some(latest);
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=assets/app_icon.ico");
    println!("cargo:rerun-if-changed=assets/app_icon.rc");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let rc_file = Path::new("assets/app_icon.rc");
    let ico_file = Path::new("assets/app_icon.ico");
    if !rc_file.is_file() || !ico_file.is_file() {
        return;
    }

    let Some(rc_bin) = find_windows_rc() else {
        return;
    };

    let out_dir = match env::var("OUT_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => return,
    };
    let res_path = out_dir.join("app_icon.res");

    let status = Command::new(rc_bin)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(rc_file)
        .status();

    if status.map(|s| s.success()).unwrap_or(false) && res_path.is_file() {
        println!(
            "cargo:rustc-link-arg-bin=lunii-pack-builder={}",
            res_path.display()
        );
    }
}
