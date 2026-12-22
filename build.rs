fn main() {
    println!("cargo:rerun-if-changed=assets");
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon_with_id("assets/xuan.ico", "1")
        .set_icon_with_id("assets/xuan-paused.ico", "2")
        .set("ProductName", "Xuan")
        .set("FileDescription", "Xuan")
        .set("LegalCopyright", "")
        .set_manifest_file("assets/xuan.manifest");
    resource
        .compile()
        .expect("resource compiler of the Windows SDK");
}
