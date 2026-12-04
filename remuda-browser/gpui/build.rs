fn main() {
    println!("cargo:rerun-if-changed=remuda-icon.rc");
    println!("cargo:rerun-if-changed=assets/remuda.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("ios") {
        println!("cargo:rerun-if-changed=ios/dictation.m");
        cc::Build::new()
            .file("ios/dictation.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("remuda_dictation");
        for framework in ["AVFoundation", "Foundation", "Speech", "UIKit"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for("remuda-icon.rc", ["remuda-gui"], embed_resource::NONE)
            .manifest_required()
            .expect("embed the Windows application icon");
    }
}
