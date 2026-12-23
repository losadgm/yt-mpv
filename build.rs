fn main() {
    // Estilo base para los pocos widgets estándar que se usan (listas, menús);
    // el resto de la interfaz se dibuja con la paleta GTK del sistema.
    // Textos en español; las traducciones (lang/<idioma>/LC_MESSAGES/yt-mpv.po)
    // van dentro del programa y Rust usa las mismas (ver src/i18n.rs).
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_bundled_translations("lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/app.slint", config)
        .expect("error al compilar la interfaz Slint");
    println!("cargo:rerun-if-changed=ui");
    println!("cargo:rerun-if-changed=lang");
    println!("cargo:rerun-if-changed=data/yt-mpv.svg");
}
