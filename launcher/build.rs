fn main() {
    println!("cargo:rerun-if-changed=images/icon.ico");
    println!("cargo:rerun-if-changed=icon.rc");
    // Does nothing unless the target is Windows.
    embed_resource::compile("icon.rc", embed_resource::NONE).manifest_optional().expect("add the icon to the program");
}
