fn main() {
    slint_build::compile("ui/app.slint").expect("compilación de la interfaz Slint");
    embed_windows_icon();
}

/// Embebe assets/icon.ico y los metadatos de versión en el .exe.
/// Fuera de Windows no hace nada.
#[cfg(windows)]
fn embed_windows_icon() {
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let mut res = winresource::WindowsResource::new();
    res.set_icon(&icon.to_string_lossy());
    res.set("ProductName", "Rift Companion");
    res.set(
        "FileDescription",
        "Compañero de selección de campeón para League of Legends (solo Rankeds)",
    );
    res.set("CompanyName", "fmanso");
    // FileVersion/ProductVersion salen de la versión del paquete.
    res.compile().expect("embeber el icono en el .exe");
}

#[cfg(not(windows))]
fn embed_windows_icon() {}
