fn main() {
    println!("cargo:rerun-if-changed=fastview.rc");
    println!("cargo:rerun-if-changed=../../assets/icon/out/fastview.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("fastview.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("embed icon resource");
    }
}
