fn main() {
    // Zig leaves Intel executables unsigned. Reserve space for rcodesign's load command.
    const ZIG_INTEL_TARGET: &str = "CARGO_ZIGBUILD_TARGET_x86_64_apple_darwin";
    println!("cargo:rerun-if-env-changed={ZIG_INTEL_TARGET}");
    if cfg!(target_os = "linux")
        && std::env::var("TARGET").as_deref() == Ok("x86_64-apple-darwin")
        && std::env::var_os(ZIG_INTEL_TARGET).is_some()
    {
        println!("cargo:rustc-link-arg-bin=captain-salvage=-Wl,-headerpad,0x1000");
    }

    tauri_build::build()
}
