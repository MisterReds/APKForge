//! Import a source project ZIP shared to APKForge by the Android system.
//! No authored Java/Kotlin: ContentResolver + Intent API via JNI from Rust.
use apkforge_core::{ProjectInfo, ProjectStore, zip_project::import_source_zip};
use apkforge_runtime::{DEBIAN_ARM64_SHA256, InstallReport, install_pinned_rootfs};
use jni::{JValue, JavaVM, jni_sig, jni_str, objects::JObject, refs::Global};
use std::{
    error::Error,
    fs::{self},
    io::{Read, Write},
    path::Path,
};
use winit::platform::android::activity::AndroidApp;

/// A user-initiated system Sharesheet import. The old project files and
/// pre-existing Debian installation remain untouched.
pub enum ImportedAsset {
    SourceProject(ProjectInfo),
    #[cfg(feature = "native-html-build")]
    Backup(Vec<u8>),
    DebianInstalled(InstallReport),
}
/// Only initial ACTION_SEND and ACTION_VIEW content-URI intents are handled.
/// The Android file manager grants a temporary content URI read permission;
/// it is not a general filesystem permission. Call on a Rust worker thread,
/// not the UI thread; Debian extraction can take multiple seconds.
pub fn import_initial_shared_asset(
    app: &AndroidApp,
    root: &Path,
) -> Result<Option<ImportedAsset>, Box<dyn Error>> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let raw_activity = app.activity_as_ptr() as jni::sys::jobject;
    let archive = vm.attach_current_thread(
        |env| -> Result<Option<std::path::PathBuf>, Box<dyn Error>> {
            let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw_activity)? };
            let intent = env
                .call_method(
                    &activity,
                    jni_str!("getIntent"),
                    jni_sig!("()Landroid/content/Intent;"),
                    &[],
                )?
                .l()?;
            if intent.is_null() {
                return Ok(None);
            }
            let data = env
                .call_method(
                    &intent,
                    jni_str!("getData"),
                    jni_sig!("()Landroid/net/Uri;"),
                    &[],
                )?
                .l()?;
            let uri = if !data.is_null() {
                data
            } else {
                let extra = env.new_string("android.intent.extra.STREAM")?;
                env.call_method(
                    &intent,
                    jni_str!("getParcelableExtra"),
                    jni_sig!("(Ljava/lang/String;)Landroid/os/Parcelable;"),
                    &[JValue::Object(&extra)],
                )?
                .l()?
            };
            if uri.is_null() {
                return Ok(None);
            }
            if !env.is_instance_of(&uri, jni_str!("android/net/Uri"))? {
                return Err("Shared object was not a content URI".into());
            }
            let scheme = env
                .call_method(
                    &uri,
                    jni_str!("getScheme"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            if scheme.is_null() {
                return Err("Shared URI has no scheme".into());
            }
            let content = env.new_string("content")?;
            let valid_scheme = env
                .call_method(
                    &scheme,
                    jni_str!("equals"),
                    jni_sig!("(Ljava/lang/Object;)Z"),
                    &[JValue::Object(&content)],
                )?
                .z()?;
            if !valid_scheme {
                return Err("Only Android content:// URIs can be imported".into());
            }
            let resolver = env
                .call_method(
                    &activity,
                    jni_str!("getContentResolver"),
                    jni_sig!("()Landroid/content/ContentResolver;"),
                    &[],
                )?
                .l()?;
            let stream = env
                .call_method(
                    &resolver,
                    jni_str!("openInputStream"),
                    jni_sig!("(Landroid/net/Uri;)Ljava/io/InputStream;"),
                    &[JValue::Object(&uri)],
                )?
                .l()?;
            if stream.is_null() {
                return Err("Android cannot open shared ZIP URI".into());
            }
            let import_dir = root.join("imports");
            fs::create_dir_all(&import_dir)?;
            let filename = format!(
                "incoming-{}-{}.zip",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos()
            );
            let destination = import_dir.join(filename);
            let result = (|| -> Result<(), Box<dyn Error>> {
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&destination)?;
                let buffer = env.byte_array_from_slice(&vec![0u8; 64 * 1024])?;
                let mut total = 0u64;
                loop {
                    let count = env
                        .call_method(
                            &stream,
                            jni_str!("read"),
                            jni_sig!("([B)I"),
                            &[JValue::Object(&buffer)],
                        )?
                        .i()?;
                    if count < 0 {
                        break;
                    }
                    if count == 0 {
                        continue;
                    }
                    total = total.checked_add(count as u64).ok_or("ZIP size overflow")?;
                    if total > 64 * 1024 * 1024 {
                        return Err("Shared archive exceeds 64 MiB limit".into());
                    }
                    let bytes = env.convert_byte_array(&buffer)?;
                    file.write_all(&bytes[..count as usize])?;
                }
                file.sync_all()?;
                Ok(())
            })();
            let closed = env.call_method(&stream, jni_str!("close"), jni_sig!("()V"), &[]);
            if let Err(error) = result {
                let _ = fs::remove_file(&destination);
                return Err(error);
            }
            closed?;
            Ok(Some(destination))
        },
    )?;
    let Some(archive) = archive else {
        return Ok(None);
    };
    let imported = (|| -> Result<ImportedAsset, Box<dyn Error>> {
        let mut input = fs::File::open(&archive)?;
        let mut signature = [0u8; 4];
        input.read_exact(&mut signature)?;
        let compressed = fs::metadata(&archive)?.len();
        if signature.starts_with(b"PK\x03\x04") {
            if compressed > 16 * 1024 * 1024 {
                return Err("ZIP size exceeds 16 MiB".into());
            }
            #[cfg(feature = "native-html-build")]
            if let Some(encrypted) = apkforge_packager::backup::read_if_backup(&archive)? {
                return Ok(ImportedAsset::Backup(encrypted));
            }
            let store = ProjectStore::open(root)?;
            Ok(ImportedAsset::SourceProject(import_source_zip(
                &store,
                &archive,
                "Импортированный проект",
            )?))
        } else if signature.starts_with(&[0x1f, 0x8b]) {
            let private_files = root
                .parent()
                .ok_or("APKForge private workspace has no parent")?;
            let runtime = private_files.join("arm64-linux");
            // The installation is SHA256-pinned; untrusted shared gzip
            // cannot ever replace the existing rootfs or unpack arbitrary
            // payload unless the exact previously audited hash matches.
            Ok(ImportedAsset::DebianInstalled(install_pinned_rootfs(
                &archive,
                &runtime,
                DEBIAN_ARM64_SHA256,
            )?))
        } else {
            Err("Выбери ZIP проекта (Rust или HTML) либо архив Debian ARM64".into())
        }
    })();
    let _ = fs::remove_file(archive);
    imported.map(Some)
}
