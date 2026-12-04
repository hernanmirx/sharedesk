use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/sharedesk.ico");
    println!("cargo:rerun-if-changed=assets/sharedesk.rc");
    println!("cargo:rerun-if-changed=assets/icon_128.rgba");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let assets_dir = manifest_dir.join("assets");
    let rc_file = assets_dir.join("sharedesk.rc");

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" {
        let obj_file = out_dir.join("sharedesk_icon.o");
        let windres = if Command::new("x86_64-w64-mingw32-windres")
            .arg("--version")
            .output()
            .is_ok()
        {
            "x86_64-w64-mingw32-windres"
        } else {
            "windres"
        };

        let status = Command::new(windres)
            .arg("-I")
            .arg(&assets_dir)
            .arg("-i")
            .arg(&rc_file)
            .arg("-o")
            .arg(&obj_file)
            .status();

        match status {
            Ok(s) if s.success() => {
                println!("cargo:rustc-link-arg-bin=sharedesk={}", obj_file.display());
            }
            Ok(s) => {
                println!("cargo:warning=windres exited with {s}; Windows .exe icon skipped");
            }
            Err(err) => {
                println!("cargo:warning=windres not available ({err}); Windows .exe icon skipped");
            }
        }
    } else if target_env == "msvc" {
        let res_file = out_dir.join("sharedesk_icon.res");
        let status = Command::new("rc.exe")
            .arg("/fo")
            .arg(&res_file)
            .arg("/I")
            .arg(&assets_dir)
            .arg(&rc_file)
            .status();
        if let Ok(s) = status {
            if s.success() {
                println!("cargo:rustc-link-arg-bin=sharedesk={}", res_file.display());
            }
        }
    }
}

