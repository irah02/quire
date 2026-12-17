fn main() {
    // Embeds the app icon in the Windows executable (does nothing elsewhere).
    println!("cargo:rerun-if-changed=packaging/quire.rc");
    println!("cargo:rerun-if-changed=packaging/dev.ripplet.Quire.ico");
    embed_resource::compile("packaging/quire.rc", embed_resource::NONE)
        .manifest_required()
        .expect("embedding the Windows icon");
}
