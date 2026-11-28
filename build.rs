use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/agent-awake.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = manifest_dir.join("assets").join("app.rc");
    let ico_dir = manifest_dir.join("assets");

    if !rc_path.exists() {
        return;
    }

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    // 1. MSVC toolchain (e.g. GitHub Actions windows-latest): try Windows SDK rc.exe
    if target_env == "msvc" {
        let res_path = out_dir.join("agent_awake_icon.res");
        let rc_ok = Command::new("rc.exe")
            .current_dir(&manifest_dir)
            .arg("/nologo")
            .arg("/I")
            .arg(&ico_dir)
            .arg("/fo")
            .arg(&res_path)
            .arg(&rc_path)
            .status()
            .is_ok_and(|s| s.success());
        if rc_ok && res_path.exists() {
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
            return;
        }
    }

    // 2. GNU / gnullvm / fallback: try windres / llvm-windres
    let obj_path = out_dir.join("agent_awake_icon.res.o");
    let candidates = ["x86_64-w64-mingw32-windres", "llvm-windres", "windres"];
    for tool in candidates {
        let ok = Command::new(tool)
            .current_dir(&manifest_dir)
            .arg("-I")
            .arg(&ico_dir)
            .arg("-i")
            .arg(&rc_path)
            .arg("-o")
            .arg(&obj_path)
            .arg("-O")
            .arg("coff")
            .status()
            .is_ok_and(|s| s.success());
        if ok && obj_path.exists() {
            println!("cargo:rustc-link-arg-bins={}", obj_path.display());
            return;
        }
    }

    println!(
        "cargo:warning=Resource compiler (rc.exe / windres) not found; skipping PE icon resource embedding (window and tray still use embedded RGBA icons)."
    );
}
