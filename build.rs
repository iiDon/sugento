//! Build script: embeds the app icon in the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=assets/logo/sugento.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/logo/sugento.ico");
        if let Err(error) = resource.compile() {
            println!("cargo:warning=could not embed the icon: {error}");
        }
    }
}
