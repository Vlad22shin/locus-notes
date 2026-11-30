fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=assets/locus.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/locus.ico")
            .set_manifest_file("assets/app.manifest")
            .set("ProductName", "Locus Notes")
            .set("FileDescription", "Locus Notes")
            .set("OriginalFilename", "LocusNotes.exe")
            .compile()?;
    }
    Ok(())
}
