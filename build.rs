fn main() {
    println!("cargo:rerun-if-changed=web/icons/rustshelf.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut r = winresource::WindowsResource::new();
        r.set_icon("web/icons/rustshelf.ico").set("ProductName", "rustshelf").set("FileDescription", "rustshelf audiobook server").set("LegalCopyright", "GPL-3.0-or-later");
        if let Err(e) = r.compile() { println!("cargo:warning=The program has no icon: {e}") }
    }
}
