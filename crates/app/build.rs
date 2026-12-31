fn main() {
    println!("cargo:rerun-if-changed=res/app.rc");
    println!("cargo:rerun-if-changed=res/app.manifest");
    println!("cargo:rerun-if-changed=res/app.ico");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_resource::compile_for("res/app.rc", ["desktop_widgets"], embed_resource::NONE)
            .manifest_required()
            .expect("failed to compile and embed Windows resources from res/app.rc");
    }
}
