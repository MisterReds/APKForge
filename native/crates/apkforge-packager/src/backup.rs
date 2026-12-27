//! A user-initiated, password-protected project transfer. One stored ZIP
//! entry is recognized by Android sharing. No plaintext intermediate archive.
use crate::{
    BuildSettings, ProjectSigningKey, identity,
    releases::{self, Result},
};
use apkforge_core::{ProjectInfo, ProjectKind, ProjectStore};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::{
    aead, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    num::NonZeroU32,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const ENTRY: &str = "APKForge/project-v1.enc";
const HEADER: &[u8] = b"APKForge project backup v1";
const MAX: u64 = 16 * 1024 * 1024;
const PASSWORD_ERROR: &str = "Пароль неверен или архив повреждён.";
const FORMAT_ERROR: &str = "Повреждённая или неподдерживаемая копия APKForge.";
const PROVIDERS: [&str; 2] = ["chatgpt", "qwen"];

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    name: String,
    kind: String,
    settings: BuildSettings,
    counter: u32,
    sources: Vec<(String, String)>,
    chats: [Option<String>; 2],
    github: Option<String>,
}
fn check_password(text: &str) -> Result<()> {
    if text.trim().chars().count() < 10 || text.len() > 512 || text.contains(['\n', '\r', '\0']) {
        return Err(
            "Пароль должен содержать от 10 символов до 512 байт без переноса строки.".into(),
        );
    }
    Ok(())
}
fn derive(password: &str, salt: &[u8]) -> Result<aead::LessSafeKey> {
    check_password(password)?;
    let mut material = Zeroizing::new([0u8; 32]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(600_000).unwrap(),
        salt,
        password.as_bytes(),
        &mut *material,
    );
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, &*material)
        .map_err(|_| "Не удалось подготовить шифрование.")?;
    Ok(aead::LessSafeKey::new(key))
}
fn protect(bytes: &mut Vec<u8>, password: &str) -> Result<[u8; 28]> {
    // A new salt and a new nonce for every export, even with the same password.
    let mut prefix = [0u8; 28];
    SystemRandom::new()
        .fill(&mut prefix)
        .map_err(|_| "Системный генератор случайных чисел недоступен.")?;
    let key = derive(password, &prefix[..16])?;
    let nonce = aead::Nonce::assume_unique_for_key(prefix[16..].try_into()?);
    key.seal_in_place_append_tag(nonce, aead::Aad::from(HEADER), bytes)
        .map_err(|_| "Ошибка шифрования копии.")?;
    Ok(prefix)
}
fn decrypt<'a>(data: &'a mut [u8], password: &str) -> Result<&'a [u8]> {
    if data.len() < 48 {
        return Err(FORMAT_ERROR.into());
    }
    let (prefix, sealed) = data.split_at_mut(28);
    let key = derive(password, &prefix[..16])?;
    let nonce = aead::Nonce::assume_unique_for_key(prefix[16..].try_into()?);
    let clear = key
        .open_in_place(nonce, aead::Aad::from(HEADER), sealed)
        .map_err(|_| PASSWORD_ERROR)?;
    Ok(clear)
}

fn valid_repo(s: &str) -> bool {
    let parts: Vec<_> = s.split('/').collect();
    parts.len() == 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.len() <= 100
                && *part != "."
                && *part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

fn collect(store: &ProjectStore, id: &str) -> Result<Zeroizing<Vec<u8>>> {
    let _guard = releases::BUILD_LOCK.lock().map_err(|_| "Сборка прервана")?;
    let info = releases::native(store, id)?;
    let settings = releases::settings(store, id)?;
    let counter = releases::last_version(store, id)?;
    let root = store.workspace_root();
    let identity = identity::existing(&root.join("project-signing"), id)?;
    if identity.is_none() && counter > 0 {
        return Err("Ключ проекта отсутствует. Копия не создана.".into());
    }
    let before = store.source_hash(id)?;
    let mut sources = Vec::new();
    let mut total = 0u64;
    for file in store.project_files(id)? {
        let data = store.read_binary_bounded(id, &file.path, crate::MAX_FILE_BYTES)?;
        total += data.len() as u64;
        if total > crate::MAX_TOTAL_BYTES || sources.len() >= crate::MAX_FILES {
            return Err("Копия поддерживает проекты до 150 файлов и 6 МБ.".into());
        }
        sources.push((file.path, STANDARD.encode(data)));
    }
    if store.source_hash(id)? != before {
        return Err("Проект изменился во время экспорта. Повтори попытку.".into());
    }
    let mut chats = [None, None];
    for (index, provider) in PROVIDERS.iter().enumerate() {
        if !store.native_chat(id, provider)?.is_empty() {
            let chat = root
                .join("projects")
                .join(id)
                .join(format!(".apkforge-chat-{provider}.json"));
            chats[index] = Some(STANDARD.encode(releases::read(&chat, 700 * 1024)?));
        }
    }
    let github = releases::read(&root.join("github-targets").join(id), 210)
        .ok()
        .and_then(|v| String::from_utf8(v).ok())
        .filter(|s| valid_repo(s));
    let payload = Payload {
        name: info.name,
        kind: info.kind.as_str().into(),
        settings,
        counter,
        sources,
        chats,
        github,
    };
    let data = Zeroizing::new(serde_json::to_vec(&payload)?);
    if data.len() > MAX as usize - 20000 {
        return Err("Слишком большая копия.".into());
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(data.len() + 20000));
    let (pk, cert): (&[u8], &[u8]) = identity
        .as_ref()
        .map(|k| (k.private_pkcs8.as_slice(), k.certificate_der.as_slice()))
        .unwrap_or_default();
    for entry in [pk, cert] {
        bytes.extend_from_slice(&u32::try_from(entry.len())?.to_le_bytes());
        bytes.extend_from_slice(entry);
    }
    bytes.extend_from_slice(&data);
    Ok(bytes)
}

pub fn export(store: &ProjectStore, id: &str, password: &str, destination: &Path) -> Result<()> {
    check_password(password)?;
    let mut data = collect(store, id)?;
    let prefix = protect(&mut data, password)?;
    let new = fs::File::create_new(destination)?;
    let result = (|| -> Result<()> {
        let mut zip = ZipWriter::new(new);
        zip.start_file(
            ENTRY,
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )?;
        zip.write_all(&prefix)?;
        zip.write_all(&data)?;
        zip.finish()?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(destination);
    }
    result
}

/// Only encrypted bytes are retained between Android sharing and password entry.
pub fn read_if_backup(archive: &Path) -> Result<Option<Vec<u8>>> {
    let file = fs::File::open(archive)?;
    if file.metadata()?.len() > MAX {
        return Err("Архив превышает 16 МБ.".into());
    }
    let mut zip = ZipArchive::new(file)?;
    if zip.len() != 1 {
        return Ok(None);
    }
    let entry = zip.by_index(0)?;
    if entry.name()?.as_ref() != ENTRY {
        return Ok(None);
    }
    let size = entry.size();
    if !(48..MAX).contains(&size) || entry.compression() != CompressionMethod::Stored {
        return Err(FORMAT_ERROR.into());
    }
    let mut data = Vec::new();
    entry.take(MAX + 1).read_to_end(&mut data)?;
    if data.len() as u64 != size {
        return Err(FORMAT_ERROR.into());
    }
    Ok(Some(data))
}

fn field<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = u32::from_le_bytes(bytes.get(..4).ok_or(FORMAT_ERROR)?.try_into()?) as usize;
    if n > 8192 || bytes.len() < 4 + n {
        return Err(FORMAT_ERROR.into());
    }
    let value = &bytes[4..4 + n];
    *bytes = &bytes[4 + n..];
    Ok(value)
}

/// Restore to a new, private temporary store. Publish the project directory
/// last. A collision never overwrites an existing project or signing identity.
pub fn restore(
    store: &ProjectStore,
    sealed: &[u8],
    password: &str,
    only_files: bool,
) -> Result<ProjectInfo> {
    if sealed.len() as u64 > MAX {
        return Err(FORMAT_ERROR.into());
    }
    let mut data = Zeroizing::new(sealed.to_vec());
    let mut bytes = decrypt(&mut data, password)?;
    let pk = field(&mut bytes)?;
    let cert = field(&mut bytes)?;
    let saved: Payload = serde_json::from_slice(bytes).map_err(|_| FORMAT_ERROR)?;
    saved.settings.validate()?;
    if saved.counter > releases::MAX_CODE || saved.sources.len() > crate::MAX_FILES {
        return Err(FORMAT_ERROR.into());
    }
    let kind = match saved.kind.as_str() {
        "html" => ProjectKind::Html,
        "rust" => ProjectKind::Rust,
        _ => return Err(FORMAT_ERROR.into()),
    };
    let identity = if pk.is_empty() && cert.is_empty() && saved.counter == 0 {
        None
    } else {
        Some(
            ProjectSigningKey {
                private_pkcs8: Zeroizing::new(pk.to_vec()),
                certificate_der: cert.to_vec(),
            }
            .verified()?,
        )
    };
    let _guard = releases::BUILD_LOCK.lock().map_err(|_| "Сборка прервана")?;
    if !only_files {
        for p in store.list()?.into_iter().filter(|p| !p.legacy) {
            if releases::settings(store, &p.id)?.package == saved.settings.package {
                return Err("Такой пакет уже есть. Чтобы оставить установленный проект без изменений, выбери «Только файлы».".into());
            }
        }
    }
    let root = store.workspace_root();
    let stage = root.join(format!(
        ".restore-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    fs::create_dir(&stage)?;
    let mut installed = Vec::<PathBuf>::new();
    let result = (|| -> Result<ProjectInfo> {
        let tmp = ProjectStore::open(&stage)?;
        let project = tmp.create_empty(&saved.name, kind)?;
        let id = &project.id;
        let src = stage.join("projects").join(id);
        let dest = root.join("projects").join(id);
        if fs::symlink_metadata(&dest).is_ok() {
            return Err("Такой проект уже есть.".into());
        }
        let mut paths = HashSet::new();
        let mut total = 0;
        for (name, text) in saved.sources {
            if text.len() > 700_000 || !paths.insert(name.clone()) {
                return Err(FORMAT_ERROR.into());
            }
            let raw = STANDARD.decode(text)?;
            total += raw.len() as u64;
            if total > crate::MAX_TOTAL_BYTES {
                return Err(FORMAT_ERROR.into());
            }
            tmp.write_binary_bounded(id, &name, &raw)?;
        }
        if !only_files {
            for (provider, encoded) in PROVIDERS.iter().zip(saved.chats) {
                if let Some(text) = encoded {
                    let contents = STANDARD.decode(text)?;
                    if contents.len() > 700 * 1024 {
                        return Err(FORMAT_ERROR.into());
                    }
                    let file = src.join(format!(".apkforge-chat-{provider}.json"));
                    fs::File::create_new(file)?.write_all(&contents)?;
                    tmp.native_chat(id, provider)?;
                }
            }
            if let Some(key) = identity {
                identity::install_restored(&stage.join("project-signing"), id, key)?;
            }
            let mut sidecars = vec![
                (
                    PathBuf::from("build-settings").join(id),
                    serde_json::to_vec(&saved.settings)?,
                ),
                (
                    PathBuf::from("build-versions").join(id),
                    saved.counter.to_string().into_bytes(),
                ),
            ];
            if saved.counter > 0 {
                sidecars.push((
                    PathBuf::from("project-signing").join(format!("{id}.package")),
                    saved.settings.package.as_bytes().to_vec(),
                ));
            }
            if let Some(repo) = saved.github.filter(|s| valid_repo(s)) {
                sidecars.push((PathBuf::from("github-targets").join(id), repo.into_bytes()));
            }
            for (rel, contents) in &sidecars {
                let path = stage.join(rel);
                fs::create_dir_all(path.parent().ok_or(FORMAT_ERROR)?)?;
                releases::atomic(&path, contents)?;
            }
            let mut list = sidecars.into_iter().map(|(p, _)| p).collect::<Vec<_>>();
            if !pk.is_empty() {
                for ext in ["pk8", "der"] {
                    list.push(PathBuf::from("project-signing").join(format!("{id}.{ext}")));
                }
            }
            for rel in list {
                let path = root.join(&rel);
                releases::directory(path.parent().ok_or(FORMAT_ERROR)?.to_owned())?;
                apkforge_core::move_new(&stage.join(rel), &path)?;
                installed.push(path);
            }
        }
        fs::rename(&src, &dest)?;
        Ok(project)
    })();
    if result.is_err() {
        for file in installed {
            let _ = fs::remove_file(file);
        }
    }
    let _ = fs::remove_dir_all(stage);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::releases::{Input, build, save_settings};
    const TEMPLATE: &[u8] = include_bytes!("../../apkforge-android/assets/html-runtime.apk");
    const SAMPLE: &str = "учебная фраза проекта";
    fn base() -> PathBuf {
        std::env::temp_dir().join(format!(
            "forge-transfer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }
    #[test]
    fn transfer_preserves_signer_version_files_and_chat_without_overwrite() {
        let dir = base();
        let a = ProjectStore::open(dir.join("a")).unwrap();
        let p = a.create("Счётчик", ProjectKind::Html).unwrap();
        let mut config = BuildSettings::for_project(&p);
        config.package = "example.test.counter".into();
        config.internet = false;
        save_settings(&a, &p.id, &config).unwrap();
        a.write_binary_bounded(&p.id, "binary.dat", &[255, 12, 0])
            .unwrap();
        a.append_native_chat(&p.id, "chatgpt", "user", "Привет из проекта")
            .unwrap();
        let before = a.source_hash(&p.id).unwrap();
        let old = build(&a, &p.id, Input::Html(TEMPLATE), &before).unwrap();
        let key = identity::existing(&a.workspace_root().join("project-signing"), &p.id)
            .unwrap()
            .unwrap();
        let zip = dir.join("backup.zip");
        export(&a, &p.id, SAMPLE, &zip).unwrap();
        let encrypted = read_if_backup(&zip).unwrap().unwrap();
        assert!(
            !encrypted
                .windows(key.private_pkcs8.len())
                .any(|w| w == key.private_pkcs8.as_slice())
        );
        assert!(
            !encrypted
                .windows(p.name.len())
                .any(|w| w == p.name.as_bytes())
        );
        let b = ProjectStore::open(dir.join("b")).unwrap();
        assert!(restore(&b, &encrypted, "неверная учебная фраза", false).is_err());
        let mut damaged = encrypted.clone();
        damaged[40] ^= 1;
        assert!(restore(&b, &damaged, SAMPLE, false).is_err());
        assert!(b.list().unwrap().is_empty());
        let restored = restore(&b, &encrypted, SAMPLE, false).unwrap();
        assert_eq!(p.name, restored.name);
        assert_eq!(before, b.source_hash(&restored.id).unwrap());
        assert_eq!(
            a.native_chat(&p.id, "chatgpt").unwrap(),
            b.native_chat(&restored.id, "chatgpt").unwrap()
        );
        let new = build(&b, &restored.id, Input::Html(TEMPLATE), &before).unwrap();
        assert_eq!(new.certificate, old.certificate);
        assert_eq!(new.package, old.package);
        assert_eq!(new.code, old.code + 1);
        assert!(restore(&b, &encrypted, SAMPLE, false).is_err());
        assert_eq!(b.list().unwrap().len(), 1);
        let copy = restore(&b, &encrypted, SAMPLE, true).unwrap();
        assert_ne!(
            releases::settings(&b, &copy.id).unwrap().package,
            config.package
        );
        assert!(
            identity::existing(&b.workspace_root().join("project-signing"), &copy.id)
                .unwrap()
                .is_none()
        );
        assert_eq!(before, b.source_hash(&copy.id).unwrap());
        assert!(b.native_chat(&copy.id, "chatgpt").unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unsigned_rust_recovery_and_no_clobber() {
        let dir = base();
        let store = ProjectStore::open(dir.join("a")).unwrap();
        let p = store.create("Rust", ProjectKind::Rust).unwrap();
        let target = dir.join("copy.zip");
        assert!(export(&store, &p.id, "tiny", &target).is_err());
        assert!(!target.exists());
        export(&store, &p.id, SAMPLE, &target).unwrap();
        let bytes = read_if_backup(&target).unwrap().unwrap();
        assert!(export(&store, &p.id, SAMPLE, &target).is_err());
        assert_eq!(bytes, read_if_backup(&target).unwrap().unwrap());
        let b = ProjectStore::open(dir.join("b")).unwrap();
        let r = restore(&b, &bytes, SAMPLE, false).unwrap();
        assert_eq!(r.kind, ProjectKind::Rust);
        assert_eq!(
            b.source_hash(&r.id).unwrap(),
            store.source_hash(&p.id).unwrap()
        );
        assert_eq!(releases::last_version(&b, &r.id).unwrap(), 0);
        fs::remove_dir_all(dir).unwrap();
    }
}
