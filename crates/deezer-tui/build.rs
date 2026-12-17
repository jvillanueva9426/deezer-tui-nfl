use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=deezer-tui.rc");
    println!("cargo:rerun-if-changed=../../installer/deezer-tui.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let rc_path = manifest_dir.join("deezer-tui.rc");
    let ico_path = manifest_dir.join("../../installer/deezer-tui.ico");
    if !rc_path.exists() || !ico_path.exists() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let res_path = out_dir.join("deezer-tui.res");

    let status = Command::new("rc.exe")
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bin=deezer-tui={}", res_path.display());
        }
        Ok(s) => {
            println!(
                "cargo:warning=rc.exe failed with status {s}; executable built without embedded icon"
            );
        }
        Err(e) => {
            println!(
                "cargo:warning=rc.exe not found ({e}); executable built without embedded icon"
            );
        }
    }
}
