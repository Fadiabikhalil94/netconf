use embed_manifest::{embed_manifest, new_manifest};

fn main() {
    // The default manifest asks for modern controls, per-monitor scaling and
    // no administrator rights.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest(new_manifest("Netconf")).expect("could not embed the manifest");
        // What Windows shows in the file's properties.
        winresource::WindowsResource::new()
            .set_icon("assets/netconf.ico")
            .set("FileDescription", "Netconf")
            .set("ProductName", "Netconf")
            .set("CompanyName", "Fadi Abi Khalil")
            .set("LegalCopyright", "\u{a9} 2026 Fadi Abi Khalil")
            .set("OriginalFilename", "netconf.exe")
            .compile()
            .expect("could not embed the file details");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/netconf.ico");
}
