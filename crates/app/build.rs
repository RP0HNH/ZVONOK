use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/zvonok.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    let target = env::var("TARGET").unwrap();
    if !target.ends_with("windows-msvc") {
        return;
    }
    println!("cargo:rerun-if-changed=src/tray.cpp");
    println!("cargo:rerun-if-changed=src/adapter.cpp");
    cc::Build::new()
        .cpp(true)
        .file("src/adapter.cpp")
        .flag("/utf-8")
        .compile("zvadapter");
    println!("cargo:rustc-link-lib=iphlpapi");
    println!("cargo:rustc-link-lib=ws2_32");
    cc::Build::new()
        .cpp(true)
        .file("src/tray.cpp")
        .flag("/utf-8")
        .compile("zvtray");
    for lib in ["comctl32", "advapi32", "shell32", "user32"] {
        println!("cargo:rustc-link-lib={lib}");
    }
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("app.res");
    let mut rc =
        cc::windows_registry::find(&target, "rc.exe").unwrap_or_else(|| Command::new("rc.exe"));
    let status = rc
        .arg("/nologo")
        .arg("/fo")
        .arg(&output)
        .arg("assets/app.rc")
        .status()
        .expect("Windows SDK rc.exe");
    assert!(status.success(), "Windows icon resource compilation failed");
    println!("cargo:rustc-link-arg-bin=zvonok={}", output.display());
}
