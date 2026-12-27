//! SDK-free, Gradle-free Android APK packager written entirely in Rust.
//!
//! The host IDE contains no authored Java/Kotlin or WebView. HTML projects
//! need a DEX runtime inside the *generated app* (normally a WebView host).
//! The IDE passes its bundled HTML template as data. Signing keys stay separate.
#[cfg(feature = "project-keygen")]
pub mod backup;
#[cfg(feature = "project-keygen")]
mod identity;
#[cfg(feature = "project-keygen")]
pub mod releases;
mod settings;
#[cfg(feature = "project-keygen")]
pub use identity::{ProjectSigningKey, load_or_create, sign_project_apk};
pub use settings::BuildSettings;

use apk::{
    Apk, ApkBuilder, Manifest,
    sign::{Signer, SigningIdentity},
};
use apkforge_core::{ProjectKind, ProjectStore};
use std::{fs, path::Path};
use zeroize::Zeroizing;

/// Project output constraints match the old APKForge workspace policy.
pub const MAX_FILES: usize = 150;
pub const MAX_FILE_BYTES: u64 = 512 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 6 * 1024 * 1024;
pub const MAX_TEMPLATE_BYTES: u64 = 4 * 1024 * 1024;

/// Generate an unsigned Android APK with an HTML project, preserving its
/// asset paths so relative links to .js, .css, fonts and images still work.
/// Signing is intentionally a separate operation: callers must bring a
/// project-specific private key from protected storage, not from app assets.
pub fn build_unsigned_html(
    store: &ProjectStore,
    project_id: &str,
    template_path: impl AsRef<Path>,
    output_path: impl AsRef<Path>,
    package_id: &str,
    label: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if fs::metadata(template_path.as_ref())?.len() > MAX_TEMPLATE_BYTES {
        return Err("HTML runtime template exceeds size limit".into());
    }
    let template = fs::read(template_path)?;
    build_unsigned_html_from_bytes(store, project_id, &template, output_path, package_id, label)
}

/// Use the runtime shipped with this IDE build, without a stale copy in app data.
pub fn build_unsigned_html_from_bytes(
    store: &ProjectStore,
    project_id: &str,
    template_bytes: &[u8],
    output_path: impl AsRef<Path>,
    package_id: &str,
    label: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    build_html_version(
        store,
        project_id,
        template_bytes,
        output_path,
        package_id,
        label,
        1,
    )
}
pub fn build_html_version(
    store: &ProjectStore,
    project_id: &str,
    template_bytes: &[u8],
    output_path: impl AsRef<Path>,
    package_id: &str,
    label: &str,
    code: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let options = BuildSettings {
        package: package_id.into(),
        label: label.into(),
        internet: true,
        ..Default::default()
    };
    if label.trim().is_empty() {
        return Err("invalid display label".into());
    }
    build_html_configured(
        store,
        project_id,
        template_bytes,
        output_path,
        &options,
        code,
    )
}
pub fn build_html_configured(
    store: &ProjectStore,
    project_id: &str,
    template_bytes: &[u8],
    output_path: impl AsRef<Path>,
    settings: &BuildSettings,
    code: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let project = store.get(project_id)?;
    settings.validate()?;
    let package_id = settings.package.as_str();
    let label = settings.label_for(&project);
    let version_name = settings.version_for(code);
    apk::VersionCode::try_new(code).map_err(|_| "Invalid version")?;
    if template_bytes.len() as u64 > MAX_TEMPLATE_BYTES {
        return Err("HTML runtime template exceeds size limit".into());
    }
    if store.get(project_id)?.kind != ProjectKind::Html {
        return Err("HTML APK output requires an HTML project".into());
    }
    if label.trim().is_empty() || label.chars().count() > 80 || label.chars().any(char::is_control)
    {
        return Err("invalid display label".into());
    }
    let parsed: apk::types::PackageName = package_id.parse()?;
    if matches!(
        package_id,
        "org.apkforge.mobile" | "org.apkforge.mobile.preview" | "org.apkforge.mobile.verify"
    ) {
        return Err("cannot build over the APKForge IDE package ID".into());
    }
    let mut template = Apk::from_bytes(template_bytes)?;
    let dex = template.read_limited("classes.dex", MAX_TEMPLATE_BYTES)?;
    if dex.len() < 16 || &dex[..4] != b"dex\n" {
        return Err("HTML runtime template does not contain valid DEX magic".into());
    }
    let manifest = format!(
        r#"
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
  package="{package_id}"
  android:versionCode="{code}" android:versionName="{version_name}">
  <uses-sdk android:minSdkVersion="26" android:targetSdkVersion="34"/>
  <application android:label="{label_escaped}" android:allowBackup="false" android:theme="@android:style/Theme.DeviceDefault.NoActionBar">
    <activity android:name="org.apkforge.webapp.WebActivity" android:exported="true">
      <intent-filter>
        <action android:name="android.intent.action.MAIN"/>
        <category android:name="android.intent.category.LAUNCHER"/>
      </intent-filter>
    </activity>
  </application>
</manifest>"#,
        label_escaped = label
            .trim()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    );
    let mut builder = ApkBuilder::new(Manifest::parse(&manifest)?);
    settings.configure(store, project_id, &mut builder)?;
    builder.dex(dex);
    let files = store.shareable_files(project_id)?;
    if files.len() > MAX_FILES {
        return Err("too many project files".into());
    }
    let mut total = 0u64;
    let mut has_html = false;
    for file in files {
        if file.bytes > MAX_FILE_BYTES {
            return Err("project file is too large".into());
        }
        total = total
            .checked_add(file.bytes)
            .ok_or("project size overflow")?;
        if total > MAX_TOTAL_BYTES {
            return Err("project exceeds size limit".into());
        }
        if file.path == "index.html" {
            has_html = true;
        }
        // For legacy projects the engine returns validated paths, rejects symlinks.
        // Read only bounded source payload. Binary projects may contain PNG/WASM.
        let bytes = store.read_binary_bounded(project_id, &file.path, MAX_FILE_BYTES)?;
        builder.asset(&file.path, bytes)?;
    }
    if !has_html {
        return Err("HTML project is missing index.html".into());
    }
    builder.write(output_path.as_ref())?;
    // Validate the output manifest and ensure it did not accidentally become APKForge.
    let mut apk = Apk::open(output_path)?;
    if apk.manifest()?.package() != Some(parsed.as_str()) {
        return Err("output package ID verification failed".into());
    }
    Ok(())
}

/// Package an ARM64 Rust NativeActivity without Java, DEX, WebView or Gradle.
/// The ELF is checked by rust-apk (ABI, page size and Android dependencies).
pub fn build_unsigned_native(
    store: &ProjectStore,
    project_id: &str,
    library: impl AsRef<Path>,
    output: impl AsRef<Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    build_native_version(store, project_id, library, output, 1)
}
pub fn build_native_version(
    store: &ProjectStore,
    project_id: &str,
    library: impl AsRef<Path>,
    output: impl AsRef<Path>,
    code: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let project = store.get(project_id)?;
    build_native_configured(
        store,
        project_id,
        library,
        output,
        &BuildSettings::for_project(&project),
        code,
    )
}
pub fn build_native_configured(
    store: &ProjectStore,
    project_id: &str,
    library: impl AsRef<Path>,
    output: impl AsRef<Path>,
    settings: &BuildSettings,
    code: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let project = store.get(project_id)?;
    settings.validate()?;
    if project.kind != ProjectKind::Rust {
        return Err("NativeActivity output requires a Rust project".into());
    }
    let library = library.as_ref();
    let info = fs::symlink_metadata(library)?;
    if !info.is_file() || info.len() == 0 || info.len() > 32 * 1024 * 1024 {
        return Err("expected a native library of at most 32 MiB".into());
    }
    if library.file_name().and_then(|s| s.to_str()) != Some("libforge_project.so") {
        return Err("unexpected NativeActivity library name".into());
    }
    let package: apk::PackageName = settings.package.parse()?;
    let mut builder = ApkBuilder::native_activity(package.clone(), "forge_project".parse()?);
    builder
        .label(settings.label_for(&project))
        .min_sdk(apk::ApiLevel::O)
        .target_sdk(apk::ApiLevel::VANILLA_ICE_CREAM)
        .version(
            apk::VersionCode::try_new(code).map_err(|_| "Invalid version")?,
            &settings.version_for(code),
        );
    settings.configure(store, project_id, &mut builder)?;
    let bytes = fs::read(library)?;
    let elf = goblin::elf::Elf::parse(&bytes)?;
    let entry = elf.dynsyms.iter().any(|symbol| {
        symbol.st_type() == goblin::elf::sym::STT_FUNC
            && symbol.st_bind() == goblin::elf::sym::STB_GLOBAL
            && symbol.st_visibility() == goblin::elf::sym::STV_DEFAULT
            && symbol.st_shndx != goblin::elf::section_header::SHN_UNDEF as usize
            && elf.dynstrtab.get_at(symbol.st_name) == Some("ANativeActivity_onCreate")
    });
    if !entry {
        return Err("export ANativeActivity_onCreate in src/main.rs".into());
    }
    builder.native_library_bytes(apk::Abi::Arm64V8a, "forge_project".parse()?, bytes)?;
    builder.write(output.as_ref())?;
    let mut artifact = Apk::open(output)?;
    if artifact.manifest()?.package() != Some(package.as_str()) {
        return Err("output package ID verification failed".into());
    }
    Ok(())
}

/// Sign with a per-project PKCS#8 key and certificate stored OUTSIDE the
/// distributed APKForge. No shared embedded signing key is permitted.
pub fn sign_user_apk(
    unsigned_apk: impl AsRef<Path>,
    signed_apk: impl AsRef<Path>,
    pkcs8_der: Vec<u8>,
    certificate_der: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let key = Zeroizing::new(pkcs8_der);
    let identity = SigningIdentity::from_der(&key, certificate_der)?;
    Signer::new(identity).sign(unsigned_apk, signed_apk.as_ref())?;
    let verification = apk::sign::verify(signed_apk)?;
    if verification.signers().is_empty() {
        return Err("signed APK has no verifiable signer".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_packaging_rejects_invalid_input_without_publishing_output() {
        let root = std::env::temp_dir().join(format!(
            "apkforge-invalid-native-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let store = ProjectStore::open(root.join("private")).unwrap();
        let project = store.create("Rust native", ProjectKind::Rust).unwrap();
        let library = root.join("libforge_project.so");
        let output = root.join("result.apk");
        fs::write(&library, b"not an ELF library").unwrap();
        assert!(build_unsigned_native(&store, &project.id, &library, &output).is_err());
        assert!(!output.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn builds_html_apk_with_utf8_assets_without_android_sdk() {
        // Minimal DEX fixture is enough to test packaging, not Android runtime.
        let root = std::env::temp_dir().join(format!(
            "apkforge-packager-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let template = root.join("template.apk");
        let template_manifest=Manifest::parse(r#"
            <manifest xmlns:android="http://schemas.android.com/apk/res/android"
                package="org.apkforge.template">
                <uses-sdk android:minSdkVersion="26" android:targetSdkVersion="28"/>
                <application>
                    <activity android:name="org.apkforge.webapp.WebActivity" android:exported="true">
                        <intent-filter>
                            <action android:name="android.intent.action.MAIN"/>
                            <category android:name="android.intent.category.LAUNCHER"/>
                        </intent-filter>
                    </activity>
                </application>
            </manifest>"#).unwrap();
        let mut template_builder = ApkBuilder::new(template_manifest);
        let mut dex = b"dex\n035\0".to_vec();
        dex.extend_from_slice(&[0u8; 32]);
        template_builder.dex(dex);
        template_builder.write(&template).unwrap();

        let store = ProjectStore::open(root.join("private")).unwrap();
        let project = store.create("Перекличка", ProjectKind::Html).unwrap();
        let html = "<h1>Русский & HTML</h1>";
        store.write_text(&project.id, "index.html", html).unwrap();
        store
            .write_text(&project.id, "src/app.js", "alert('всё работает');")
            .unwrap();
        let outfile = root.join("unsigned.apk");
        build_unsigned_html(
            &store,
            &project.id,
            &template,
            &outfile,
            "org.apkforge.generated.attendance",
            "Мой & продукт",
        )
        .unwrap();
        let mut output = Apk::open(&outfile).unwrap();
        assert_eq!(
            output.manifest().unwrap().package(),
            Some("org.apkforge.generated.attendance")
        );
        assert_eq!(output.read("assets/index.html").unwrap(), html.as_bytes());
        assert_eq!(
            output.read("assets/src/app.js").unwrap(),
            "alert('всё работает');".as_bytes()
        );
        assert!(!output.contains("assets/.apkforge-name"));
        assert!(!output.contains("assets/.apkforge-kind"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_bad_inputs_without_creating_unsigned_apk() {
        let dir = std::env::temp_dir().join(format!("apkforge-packager-{}", std::process::id()));
        let store = ProjectStore::open(&dir).unwrap();
        let project = store.create("test", ProjectKind::Html).unwrap();
        assert!(
            build_unsigned_html(
                &store,
                &project.id,
                dir.join("no-template"),
                dir.join("x.apk"),
                "org.apkforge.mobile",
                "Test"
            )
            .is_err()
        );
        assert!(
            build_unsigned_html(
                &store,
                &project.id,
                dir.join("no-template"),
                dir.join("x.apk"),
                "no-id",
                "Test"
            )
            .is_err()
        );
        assert!(!dir.join("x.apk").exists());
    }
}
