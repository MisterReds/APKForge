//! On-device, project-scoped signing identity.
//! Never ship private keys in APKForge assets or source control.
//! Keys are created in app-private storage and used only for that project.
use apk::sign::{Signer, SigningIdentity};
use rcgen::{CertifiedKey, generate_simple_self_signed};
use std::{fs, io, path::Path, sync::Mutex};
use zeroize::Zeroizing;

static IDENTITY: Mutex<()> = Mutex::new(());
pub struct ProjectSigningKey {
    pub private_pkcs8: Zeroizing<Vec<u8>>,
    pub certificate_der: Vec<u8>,
}

fn bad(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

impl ProjectSigningKey {
    pub fn verified(self) -> Result<Self, Box<dyn std::error::Error>> {
        let _identity = SigningIdentity::from_der(&self.private_pkcs8, &self.certificate_der)?;
        Ok(self)
    }
}

fn check_dir(base: &Path, project_id: &str) -> io::Result<()> {
    if !(4..=80).contains(&project_id.len())
        || !project_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(bad("invalid project ID"));
    }
    fs::create_dir_all(base)?;
    if !fs::symlink_metadata(base)?.is_dir() {
        return Err(bad("signing key directory is not a directory"));
    }
    Ok(())
}
fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() && info.len() > 0 && info.len() <= 8192 => Ok(true),
        Ok(_) => Err(bad("invalid signing identity file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
fn read_key(base: &Path, project_id: &str) -> crate::releases::Result<Option<ProjectSigningKey>> {
    check_dir(base, project_id)?;
    let key = base.join(format!("{project_id}.pk8"));
    let cert = base.join(format!("{project_id}.der"));
    let found = (exists(&key)?, exists(&cert)?);
    if found == (false, false) {
        return Ok(None);
    }
    if found != (true, true) {
        return Err(bad("incomplete project signing identity").into());
    }
    let pk = Zeroizing::new(crate::releases::read(&key, 8192)?);
    let der = crate::releases::read(&cert, 8192)?;
    Ok(Some(
        ProjectSigningKey {
            private_pkcs8: pk,
            certificate_der: der,
        }
        .verified()?,
    ))
}
fn store_key(base: &Path, id: &str, key: &ProjectSigningKey) -> io::Result<()> {
    use std::io::Write;
    check_dir(base, id)?;
    let private = base.join(format!("{id}.pk8"));
    let public = base.join(format!("{id}.der"));
    // The temporary directory is exclusively ours. Links are installed
    // without replacing an existing key, even if another process races us.
    let stage = base.join(format!(
        ".keys-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos()
    ));
    fs::create_dir(&stage)?;
    let result = (|| {
        let stage_key = stage.join("private");
        let stage_cert = stage.join("certificate");
        for (path, data) in [
            (&stage_key, key.private_pkcs8.as_slice()),
            (&stage_cert, key.certificate_der.as_slice()),
        ] {
            let mut options = fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut f = options.open(path)?;
            f.write_all(data)?;
            f.sync_all()?;
        }
        fs::hard_link(&stage_key, &private)?;
        if let Err(e) = fs::hard_link(&stage_cert, &public) {
            let _ = fs::remove_file(private);
            return Err(e);
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(stage);
    result
}

/// Keep v1 project identifiers and never replace a signing key.
pub fn load_or_create(
    base: impl AsRef<Path>,
    project_id: &str,
) -> crate::releases::Result<ProjectSigningKey> {
    let _guard = IDENTITY.lock().map_err(|_| "Подготовка ключа прервана.")?;
    let base = base.as_ref();
    if let Some(existing) = read_key(base, project_id)? {
        return Ok(existing);
    }
    let CertifiedKey {
        cert: certificate,
        signing_key,
    } = generate_simple_self_signed(vec![format!("{project_id}.apkforge.local")])?;
    let key = ProjectSigningKey {
        private_pkcs8: Zeroizing::new(signing_key.serialize_der()),
        certificate_der: certificate.der().to_vec(),
    }
    .verified()?;
    store_key(base, project_id, &key)?;
    Ok(key)
}
pub(crate) fn existing(
    base: &Path,
    id: &str,
) -> crate::releases::Result<Option<ProjectSigningKey>> {
    let _guard = IDENTITY.lock().map_err(|_| "Ошибка ключа")?;
    read_key(base, id)
}
pub(crate) fn install_restored(
    base: &Path,
    id: &str,
    key: ProjectSigningKey,
) -> crate::releases::Result<()> {
    let _guard = IDENTITY.lock().map_err(|_| "Ошибка ключа")?;
    if read_key(base, id)?.is_some() {
        return Err("Этот проект уже подписан".into());
    }
    store_key(base, id, &key.verified()?)?;
    Ok(())
}

/// Convenience method for a single output APK signed with a project-scoped
/// identity. A new identity MUST NOT be created on every build.
pub fn sign_project_apk(
    unsigned: impl AsRef<Path>,
    output: impl AsRef<Path>,
    keys: impl AsRef<Path>,
    project_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let key = load_or_create(keys, project_id)?;
    let identity = SigningIdentity::from_der(&key.private_pkcs8, &key.certificate_der)?;
    Signer::new(identity).sign(unsigned, output.as_ref())?;
    apk::sign::verify(output)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pure_rust_generated_identity_signs_valid_apk() {
        use apk::{ApkBuilder, Manifest};
        let base = std::env::temp_dir().join(format!(
            "apkforge-sign-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        let manifest=Manifest::parse(r#"
            <manifest xmlns:android="http://schemas.android.com/apk/res/android"
                package="org.apkforge.generated.signingtest">
                <uses-sdk android:minSdkVersion="26" android:targetSdkVersion="28"/>
                <application>
                    <activity android:name="org.apkforge.webapp.WebActivity" android:exported="true">
                        <intent-filter><action android:name="android.intent.action.MAIN"/>
                            <category android:name="android.intent.category.LAUNCHER"/>
                        </intent-filter>
                    </activity>
                </application>
            </manifest>"#).unwrap();
        let mut builder = ApkBuilder::new(manifest);
        builder.dex(
            b"dex\n035\0"
                .iter()
                .copied()
                .chain([0; 32])
                .collect::<Vec<_>>(),
        );
        let unsigned = base.join("unsigned.apk");
        let signed = base.join("signed.apk");
        builder.write(&unsigned).unwrap();
        sign_project_apk(&unsigned, &signed, base.join("keys"), "p-coolproject").unwrap();
        let signer = apk::sign::verify(&signed).unwrap();
        assert!(!signer.signers().is_empty());
        let same_cert = load_or_create(base.join("keys"), "p-coolproject")
            .unwrap()
            .certificate_der;
        assert_eq!(signer.certificate().der(), same_cert);
        let signed2 = base.join("signed-again.apk");
        sign_project_apk(&unsigned, &signed2, base.join("keys"), "p-coolproject").unwrap();
        assert_eq!(
            apk::sign::verify(&signed2).unwrap().certificate().der(),
            same_cert
        );
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn signing_identity_is_stable_and_not_shared_with_another_project() {
        let base = std::env::temp_dir().join(format!(
            "apkforge-identity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let a = load_or_create(&base, "p-project-one").unwrap();
        let b = load_or_create(&base, "p-project-one").unwrap();
        assert_eq!(*a.private_pkcs8, *b.private_pkcs8);
        assert_eq!(a.certificate_der, b.certificate_der);
        let c = load_or_create(&base, "p-project-two").unwrap();
        assert_ne!(a.certificate_der, c.certificate_der);
        assert!(load_or_create(&base, "../bad").is_err());
        std::fs::remove_dir_all(base).unwrap();
    }
}
