use std::path::Path;

fn main() {
    // Element queries in the window tests need debug info; release builds stay lean.
    let debug = std::env::var("PROFILE").as_deref() == Ok("debug");
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_debug_info(debug);
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI compiles");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
}

/// The icon and the version of the program. A cross build without a resource compiler goes
/// on without them.
fn windows_resources() {
    let var = |name: &str| std::env::var(name).expect("set by cargo");
    let icon = Path::new(&var("CARGO_MANIFEST_DIR")).join("icons/live-translate.ico");
    println!("cargo::rerun-if-changed={}", icon.display());
    let version = var("CARGO_PKG_VERSION");
    let numbers = ["MAJOR", "MINOR", "PATCH"]
        .map(|part| var(&format!("CARGO_PKG_VERSION_{part}")))
        .join(",");
    let text = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
FILETYPE 1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "FileDescription", "Live Translate"
            VALUE "FileVersion", "{version}"
            VALUE "OriginalFilename", "live-translate.exe"
            VALUE "ProductName", "Live Translate"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        icon = icon.display().to_string().replace('\\', "/"),
    );
    let file = Path::new(&var("OUT_DIR")).join("live-translate.rc");
    std::fs::write(&file, text).expect("OUT_DIR is writable");
    let compiled = embed_resource::compile(&file, embed_resource::NONE);
    if let embed_resource::CompilationResult::NotAttempted(_) = &compiled {
        println!("cargo::warning=live-translate.exe gets no icon and version: {compiled}");
    }
    compiled.manifest_optional().expect("resources compile");
}
