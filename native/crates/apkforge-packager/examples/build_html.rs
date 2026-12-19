//! K11 demonstration with an external WebView template.
//! Usage: cargo run -p apkforge-packager --example build_html --
//!        <template.apk> <output.apk> [private_key.pk8 certificate.der signed.apk]
//! Never embed the host IDE's signing key in a distributed APK.
use apkforge_core::{ProjectKind, ProjectStore};
use apkforge_packager::{build_unsigned_html, sign_user_apk};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 && args.len() != 6 {
        return Err("usage: build_html <template> <output> [key.pk8 cert.der signed.apk]".into());
    }
    let base = std::env::temp_dir().join(format!("apkforge-packager-demo-{}", std::process::id()));
    let store = ProjectStore::open(&base)?;
    let p = store.create("Rust APK packager demo", ProjectKind::Html)?;
    store.write_text(
        &p.id,
        "index.html",
        "<h1>APKForge built an Android APK without Java tooling</h1>",
    )?;
    store.write_text(&p.id, "js/app.js", "console.log('built by Rust');")?;
    build_unsigned_html(
        &store,
        &p.id,
        &args[1],
        &args[2],
        "org.apkforge.generated.rustdemo",
        "Rust Demo",
    )?;
    println!("Unsigned HTML APK created: {}", args[2]);
    if args.len() == 6 {
        sign_user_apk(
            &args[2],
            &args[5],
            std::fs::read(&args[3])?,
            &std::fs::read(&args[4])?,
        )?;
        println!("Signed HTML APK: {}", args[5]);
    }
    Ok(())
}
