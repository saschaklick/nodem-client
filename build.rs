// Gives the Windows executable its icon (the file icon in Explorer and the taskbar). Nothing to
// do for other targets.
fn main() {
    println!("cargo:rerun-if-changed=assets/nodem-client.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/nodem-client.ico");
        if let Err(e) = resource.compile() {
            println!("cargo:warning=no icon for the executable: {e}");
        }
    }
}
