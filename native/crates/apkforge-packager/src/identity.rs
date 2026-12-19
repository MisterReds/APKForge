//! On-device, project-scoped signing identity.
//! Never ship private keys in APKForge assets or source control.
//! Keys are created in app-private storage and used only for that project.
use apk::sign::{Signer, SigningIdentity};
use rcgen::{CertifiedKey, generate_simple_self_signed};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

#[derive(Debug)]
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

/// Create one signing identity per user project, encrypted storage to be added.
/// The directory should be app-private (the Android OS enforces app sandbox).
/// Never replace an existing key; otherwise updates to user-built APKs fail.
pub fn load_or_create(
    base: impl AsRef<Path>,
    project_id: &str,
) -> Result<ProjectSigningKey, Box<dyn std::error::Error>> {
    if project_id.len() < 4
        || project_id.len() > 80
        || !project_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(bad("invalid project ID").into());
    }
    let base = base.as_ref();
    fs::create_dir_all(base)?;
    if fs::symlink_metadata(base)?.file_type().is_symlink() {
        return Err(bad("signing key directory is a symlink").into());
    }
    let key = base.join(format!("{project_id}.pk8"));
    let cert = base.join(format!("{project_id}.der"));
    if key.exists() || cert.exists() {
        if !key.is_file() || !cert.is_file() {
            return Err(bad("incomplete project signing identity").into());
        }
        if fs::symlink_metadata(&key)?.file_type().is_symlink()
            || fs::symlink_metadata(&cert)?.file_type().is_symlink()
        {
            return Err(bad("project signing identity is a symlink").into());
        }
        let pk = fs::read(&key)?;
        let der = fs::read(&cert)?;
        if pk.len() > 8192 || der.len() > 8192 {
            return Err(bad("oversized signing identity").into());
        }
        return ProjectSigningKey {
            private_pkcs8: Zeroizing::new(pk),
            certificate_der: der,
        }
        .verified();
    }
    let CertifiedKey {
        cert: certificate,
        signing_key,
    } = generate_simple_self_signed(vec![format!("{project_id}.apkforge.local")])?;
    let priv_der = Zeroizing::new(signing_key.serialize_der());
    let cert_der = certificate.der().to_vec();
    let _ = SigningIdentity::from_der(&priv_der, &cert_der)?;
    // Temporary files are exclusive and permission-restricted.
    let key_temp = PathBuf::from(format!("{}.partial-{}", key.display(), std::process::id()));
    let cert_temp = PathBuf::from(format!("{}.partial-{}", cert.display(), std::process::id()));
    let result = (|| -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&key_temp)?;
            use std::io::Write;
            f.write_all(&priv_der)?;
            f.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&key_temp, &*priv_der)?;
        }
        fs::write(&cert_temp, &cert_der)?;
        fs::rename(&key_temp, &key)?;
        fs::rename(&cert_temp, &cert)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&key_temp);
        let _ = fs::remove_file(&cert_temp);
        // If only the private key was moved, do not let next run regenerate a
        // different identity; it will see incomplete identity and fail closed.
    }
    result?;
    ProjectSigningKey {
        private_pkcs8: priv_der,
        certificate_der: cert_der,
    }
    .verified()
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
