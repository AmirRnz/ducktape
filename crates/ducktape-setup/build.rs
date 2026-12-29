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
    let root = manifest_dir.join("..").join("..");
    let assets_dir = root.join("assets");
    let rc_path = assets_dir.join("setup.rc");
    let ico_path = assets_dir.join("ducktape.ico");
    let mf_path = assets_dir.join("setup.manifest");

    println!("cargo:rerun-if-changed={}", rc_path.display());
    println!("cargo:rerun-if-changed={}", ico_path.display());
    println!("cargo:rerun-if-changed={}", mf_path.display());
    println!("cargo:rerun-if-changed={}", root.join("LICENSE").display());
    println!(
        "cargo:rerun-if-changed={}",
        root.join("THIRD_PARTY_LICENSES.md").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        root.join("scripts").join("optimize-wifi.ps1").display()
    );
    println!("cargo:rerun-if-env-changed=DUCKTAPE_VDD_DIR");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    // Locate compiled release ducktape.exe (check CARGO_TARGET_DIR, root/target, then dist/)
    let target_base = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let target_exe = target_base
        .join("x86_64-pc-windows-gnu")
        .join("release")
        .join("ducktape.exe");
    let dist_exe = root.join("dist").join("ducktape.exe");
    println!("cargo:rerun-if-changed={}", target_exe.display());
    println!("cargo:rerun-if-changed={}", dist_exe.display());

    let src_exe = if target_exe.exists() {
        Some(target_exe)
    } else if dist_exe.exists() {
        Some(dist_exe)
    } else {
        None
    };

    let compressed_out = out_dir.join("ducktape.exe.lz4");
    if let Some(exe_path) = src_exe {
        let raw = fs::read(&exe_path).expect("read ducktape.exe payload");
        let lz4 = lz4_flex::compress_prepend_size(&raw);
        fs::write(&compressed_out, lz4).expect("write compressed payload");
    } else {
        println!(
            "cargo:warning=ducktape.exe not built yet; embedding placeholder payload (build ducktape-app --release first)"
        );
        fs::write(&compressed_out, b"").expect("write placeholder payload");
    }

    // Pack the 4 signed MIT Virtual Display Driver files into vdd_bundle.lz4 if available.
    // Format: [u32 file_count] + for each file: [u16 name_len][name_utf8][u32 data_len][data]
    let vdd_dir = env::var_os("DUCKTAPE_VDD_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| target_base.join("vdd_26.12.3"));
    let vdd_files = ["MttVDD.cat", "MttVDD.dll", "MttVDD.inf", "vdd_settings.xml"];
    for f in &vdd_files {
        println!("cargo:rerun-if-changed={}", vdd_dir.join(f).display());
    }
    let vdd_bundle_out = out_dir.join("vdd_bundle.lz4");
    let all_vdd_present = vdd_files.iter().all(|f| vdd_dir.join(f).exists());
    if all_vdd_present {
        let mut raw_bundle = Vec::with_capacity(512 * 1024);
        raw_bundle.extend_from_slice(&(vdd_files.len() as u32).to_le_bytes());
        for f in &vdd_files {
            let name_bytes = f.as_bytes();
            let data = fs::read(vdd_dir.join(f)).expect("read VDD file");
            raw_bundle.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            raw_bundle.extend_from_slice(name_bytes);
            raw_bundle.extend_from_slice(&(data.len() as u32).to_le_bytes());
            raw_bundle.extend_from_slice(&data);
        }
        let lz4 = lz4_flex::compress_prepend_size(&raw_bundle);
        fs::write(&vdd_bundle_out, lz4).expect("write vdd_bundle.lz4");
    } else {
        fs::write(&vdd_bundle_out, b"").expect("write empty vdd_bundle.lz4 placeholder");
    }

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // Only embed the requireAdministrator manifest in release builds so `cargo test`
    // (debug profile) can execute unit tests cleanly without OS error 740 elevation block.
    if env::var("PROFILE").as_deref() != Ok("release") {
        return;
    }

    let res_obj = out_dir.join("setup_res.o");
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
        assert!(status.success(), "windres failed compiling setup.rc");
        println!("cargo:rustc-link-arg-bin=DuckTape-Setup={}", res_obj.display());
    } else {
        panic!("windres.exe not found; ensure C:\\msys64\\mingw64\\bin is available");
    }
}
