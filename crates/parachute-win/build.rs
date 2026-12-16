use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=speech");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let run = |args: &[&str]| {
        let status = Command::new("cmake").args(args).status().expect("Install CMake 3.24+");
        assert!(status.success(), "speech build failed: {args:?}");
    };
    let dir = out.to_str().unwrap();
    run(&["-S", "speech", "-B", dir, "-DCMAKE_BUILD_TYPE=Release"]);
    run(&["--build", dir, "--config", "Release", "--target", "recognition", "--parallel", "4"]);
    println!("cargo:rustc-link-search=native={dir}/lib");
    for lib in ["recognition", "whisper", "ggml", "ggml-cpu", "ggml-base"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    println!("cargo:rustc-link-lib=winmm");
}
