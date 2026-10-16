// Embeds the app manifest (Windows 10/11 compatibility, PerMonitorV2) into the exe with the
// MSVC linker. Set XAML_ISLAND_SPARSE=1 to embed app.sparse.manifest instead, which adds the
// <msix> element that binds the exe to the sparse package in pkg\ (see SPIKES.md for why that
// route is not the default).
fn main() {
    println!("cargo:rerun-if-env-changed=XAML_ISLAND_SPARSE");
    let file = if std::env::var("XAML_ISLAND_SPARSE").as_deref() == Ok("1") {
        "app.sparse.manifest"
    } else {
        "app.manifest"
    };
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
}
