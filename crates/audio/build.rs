fn main() {
    println!("cargo:rerun-if-changed=src/loopback.cpp");
    println!("cargo:rustc-link-lib=Mmdevapi");
    cc::Build::new()
        .cpp(true)
        .file("src/loopback.cpp")
        .compile("zvloopback");
}
