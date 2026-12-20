use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn find_windres() -> Option<PathBuf> {
    let candidates = [
        "windres.exe",
        "x86_64-w64-mingw32-windres.exe",
        r"C:\msys64\mingw64\bin\windres.exe",
        r"C:\msys64\ucrt64\bin\windres.exe",
    ];
    for c in candidates {
        if Command::new(c).arg("--version").output().is_ok() {
            return Some(PathBuf::from(c));
        }
    }
    None
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets_dir = manifest_dir.join("..").join("..").join("assets");
    let rc_path = assets_dir.join("ducktape.rc");
    let ico_path = assets_dir.join("ducktape.ico");
    let mf_path = assets_dir.join("ducktape.manifest");

    println!("cargo:rerun-if-changed={}", rc_path.display());
    println!("cargo:rerun-if-changed={}", ico_path.display());
    println!("cargo:rerun-if-changed={}", mf_path.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let res_obj = out_dir.join("ducktape_res.o");

    // Minimal zero-GCC preprocessor wrapper so windres works even without MinGW gcc/cc1
    let pp_cmd = out_dir.join("rc_pp.cmd");
    fs::write(
        &pp_cmd,
        "@echo off\r\nset \"LAST=\"\r\nfor %%A in (%*) do set \"LAST=%%~A\"\r\ntype \"%LAST%\"\r\n",
    )
    .expect("write rc_pp.cmd");

    if let Some(windres) = find_windres() {
        let status = Command::new(&windres)
            .arg("--use-temp-file")
            .arg(format!("--preprocessor={}", pp_cmd.display()))
            .arg("-I")
            .arg(&assets_dir)
            .arg("-i")
            .arg(&rc_path)
            .arg("-o")
            .arg(&res_obj)
            .arg("--target=pe-x86-64")
            .status()
            .expect("invoke windres");
        assert!(status.success(), "windres failed compiling ducktape.rc");
        println!("cargo:rustc-link-arg-bin=ducktape={}", res_obj.display());
    } else {
        panic!("windres.exe not found; ensure C:\\msys64\\mingw64\\bin is available");
    }
}
