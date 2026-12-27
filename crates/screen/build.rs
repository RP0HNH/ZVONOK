fn main() {
    println!("cargo:rerun-if-changed=src/processor.cpp");
    cc::Build::new()
        .cpp(true)
        .file("src/processor.cpp")
        .compile("zvprocessor");
}
