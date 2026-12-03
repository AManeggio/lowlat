fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let source = "src/stream/macos.m";
    println!("cargo:rerun-if-changed={source}");
    let mut native = cc::Build::new();
    native
        .file(source)
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .flag("-Werror=unguarded-availability")
        .compile("lowlat_macos_host");

    // Clang lowers Objective-C @available into a call to its runtime.
    // Rust's release linker passes -nodefaultlibs and needs it explicitly.
    const RUNTIME: &str = "libclang_rt.osx.a";
    let output = native
        .get_compiler()
        .to_command()
        .arg(format!("--print-file-name={RUNTIME}"))
        .output()
        .expect("query the Apple clang runtime");
    let runtime = String::from_utf8(output.stdout).expect("UTF-8 clang runtime path");
    let archive = std::path::Path::new(runtime.trim());
    assert!(
        output.status.success() && archive.is_absolute() && archive.is_file(),
        "Apple clang runtime archive not found: {}",
        archive.display()
    );
    let lib_dir = archive.parent().expect("clang runtime library directory");
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static:-bundle=clang_rt.osx");

    for framework in [
        "Foundation",
        "CoreGraphics",
        "CoreMedia",
        "CoreVideo",
        "ScreenCaptureKit",
        "VideoToolbox",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
