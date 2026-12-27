//! Private, versioned, verified build archive. No APK path is taken from JSON.
use crate::{BuildSettings, load_or_create, sign_project_apk};
use apkforge_core::{ProjectInfo, ProjectStore, content_hash};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub(crate) static BUILD_LOCK: Mutex<()> = Mutex::new(());
pub const MAX_APK_BYTES: u64 = 128 * 1024 * 1024;
pub(crate) const MAX_CODE: u32 = 2_100_000_000;

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct BuildRecord {
    pub project: String,
    pub package: String,
    pub code: u32,
    pub version: String,
    pub timestamp: u64,
    pub bytes: u64,
    pub sha256: String,
    pub certificate: String,
    pub sources: Option<String>,
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) fn directory(path: PathBuf) -> io::Result<PathBuf> {
    match fs::create_dir(&path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err(io::Error::other("Небезопасная папка приложения"));
    }
    Ok(path)
}
pub(crate) fn read(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || m.len() > limit {
        return Err(io::Error::other("Недопустимый файл или размер"));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("Превышен размер файла"));
    }
    Ok(bytes)
}
pub(crate) fn atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let part = path.with_file_name(format!(
        ".item-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let mut f = fs::File::create_new(&part)?;
    let res = f
        .write_all(bytes)
        .and_then(|_| f.sync_all())
        .and_then(|_| fs::rename(&part, path));
    if res.is_err() {
        let _ = fs::remove_file(part);
    }
    res
}
pub(crate) fn native(store: &ProjectStore, id: &str) -> Result<ProjectInfo> {
    let p = store.get(id)?;
    if p.legacy {
        return Err("Сначала создай редактируемую копию проекта.".into());
    }
    Ok(p)
}
fn archive(store: &ProjectStore, id: &str) -> Result<PathBuf> {
    native(store, id)?;
    let base = directory(store.workspace_root().join("apk-archive"))?;
    Ok(directory(base.join(id))?)
}
fn settings_path(store: &ProjectStore, id: &str) -> Result<PathBuf> {
    native(store, id)?;
    Ok(directory(store.workspace_root().join("build-settings"))?.join(id))
}
pub fn settings(store: &ProjectStore, id: &str) -> Result<BuildSettings> {
    let p = native(store, id)?;
    let settings: BuildSettings = match read(&settings_path(store, id)?, 8192) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => BuildSettings::for_project(&p),
        Err(e) => return Err(e.into()),
    };
    settings.validate()?;
    let locked =
        directory(store.workspace_root().join("project-signing"))?.join(format!("{id}.package"));
    match read(&locked, 180) {
        Ok(v) if v != settings.package.as_bytes() => {
            return Err(
                "Идентификатор приложения не совпадает с первой сборкой. Проверь резервную копию."
                    .into(),
            );
        }
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(settings)
}
pub fn save_settings(store: &ProjectStore, id: &str, value: &BuildSettings) -> Result<()> {
    let _lock = BUILD_LOCK.lock().map_err(|_| "Сборка прервана")?;
    value.validate()?;
    let old = settings(store, id)?;
    if old.package != value.package && last_version(store, id)? > 0 {
        return Err("После первой сборки нельзя заменить идентификатор приложения.".into());
    }
    if value.package != old.package {
        for p in store
            .list()?
            .into_iter()
            .filter(|p| !p.legacy && p.id != id)
        {
            if settings(store, &p.id)?.package == value.package {
                return Err("Этот пакет уже принадлежит другому проекту.".into());
            }
        }
    }
    if !value.icon.is_empty() {
        value.icon_bytes(store, id)?;
    }
    atomic(&settings_path(store, id)?, &serde_json::to_vec(value)?)?;
    Ok(())
}
pub fn last_version(store: &ProjectStore, id: &str) -> Result<u32> {
    native(store, id)?;
    let p = directory(store.workspace_root().join("build-versions"))?.join(id);
    let previous = match read(&p, 24) {
        Ok(data) => String::from_utf8(data)?.parse::<u32>()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e.into()),
    };
    if previous > MAX_CODE {
        return Err("Неверный счётчик версии".into());
    }
    let mut high = previous;
    for item in fs::read_dir(archive(store, id)?)? {
        let item = item?;
        if item.file_type()?.is_dir()
            && let Some(code) = item
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
        {
            high = high.max(code);
        }
    }
    let legacy = directory(store.workspace_root().join("builds"))?.join(format!("{id}.apk"));
    if high == 0 && legacy.try_exists()? {
        high = inspect(store, id, &legacy, None)?.code;
    }
    Ok(high)
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_APK_BYTES {
        return Err("Недопустимый размер APK.".into());
    }
    let mut h = Sha256::new();
    let mut reader = fs::File::open(path)?.take(MAX_APK_BYTES + 1);
    let mut buffer = [0u8; 32768];
    let mut read = 0u64;
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        h.update(&buffer[..n]);
        read += n as u64;
    }
    if read != meta.len() {
        return Err("APK изменён во время чтения.".into());
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn inspect(
    store: &ProjectStore,
    id: &str,
    path: &Path,
    sources: Option<String>,
) -> Result<BuildRecord> {
    let expected = settings(store, id)?;
    let sha256 = sha256_file(path)?;
    let keys = directory(store.workspace_root().join("project-signing"))?;
    let cert = read(&keys.join(format!("{id}.der")), 8192)?;
    let verified = apk::sign::verify(path)?;
    if verified.signers().len() != 1 || verified.certificate().der() != cert {
        return Err("Подпись не совпадает с сертификатом проекта.".into());
    }
    let mut apk = apk::Apk::open(path)?;
    let manifest = apk.manifest()?;
    if manifest.package() != Some(expected.package.as_str()) {
        return Err("У APK другой идентификатор пакета.".into());
    }
    let code = manifest
        .version_code()
        .filter(|c| *c > 0 && *c <= MAX_CODE)
        .ok_or("Неверный versionCode")?;
    let m = fs::metadata(path)?;
    Ok(BuildRecord {
        project: id.into(),
        package: expected.package,
        code,
        version: manifest
            .version_name()
            .ok_or("Нет версии приложения")?
            .into(),
        timestamp: m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or_else(now, |t| t.as_millis() as u64),
        bytes: m.len(),
        sha256,
        certificate: content_hash(&cert),
        sources,
    })
}

fn persist(store: &ProjectStore, id: &str, path: &Path, record: &BuildRecord) -> Result<()> {
    let root = archive(store, id)?;
    let dest = root.join(record.code.to_string());
    if dest.try_exists()? {
        return Err("Сборка с этой версией уже существует.".into());
    }
    let pending = root.join(format!(".build-{}-{}", std::process::id(), now()));
    fs::create_dir(&pending)?;
    let result = (|| -> Result<()> {
        let output = pending.join("app.apk");
        fs::copy(path, &output)?;
        if sha256_file(&output)? != record.sha256 {
            return Err("Ошибка записи APK в архив.".into());
        }
        fs::File::open(&output)?.sync_all()?;
        atomic(&pending.join("record.json"), &serde_json::to_vec(record)?)?;
        fs::rename(&pending, dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&pending);
    }
    result
}

/// Import v1.8.8's most recent signed output without removing the original.
pub fn history(store: &ProjectStore, id: &str) -> Result<Vec<BuildRecord>> {
    let _lock = BUILD_LOCK.lock().map_err(|_| "Сборка прервана")?;
    let root = archive(store, id)?;
    let old = directory(store.workspace_root().join("builds"))?.join(format!("{id}.apk"));
    let marker = root.join(".imported");
    if old.try_exists()? && !marker.try_exists()? {
        let item = inspect(store, id, &old, None)?;
        if !root.join(item.code.to_string()).try_exists()? {
            persist(store, id, &old, &item)?;
        }
        atomic(&marker, item.sha256.as_bytes())?;
    }
    let mut records = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let Some(code) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let rec: BuildRecord =
            serde_json::from_slice(&read(&entry.path().join("record.json"), 4096)?)?;
        if rec.code != code
            || code == 0
            || code > MAX_CODE
            || rec.project != id
            || rec.sha256.len() != 64
            || rec.certificate.len() != 64
        {
            return Err("Неверные метаданные в истории сборок.".into());
        }
        records.push(rec);
    }
    records.sort_by_key(|r| std::cmp::Reverse(r.code));
    Ok(records)
}

impl BuildRecord {
    /// Verify at use time: files might have been touched by a terminal command.
    pub fn verified_path(&self, store: &ProjectStore) -> Result<PathBuf> {
        let root = archive(store, &self.project)?.join(self.code.to_string());
        if !fs::symlink_metadata(&root)?.is_dir() {
            return Err("Сборка недоступна".into());
        }
        let path = root.join("app.apk");
        let actual = inspect(store, &self.project, &path, None)?;
        if actual.code != self.code
            || actual.version != self.version
            || actual.package != self.package
            || actual.sha256 != self.sha256
            || actual.certificate != self.certificate
            || actual.bytes != self.bytes
        {
            return Err("Файл отличается от проверенной сборки. Собери APK заново.".into());
        }
        Ok(path)
    }
    /// Return the verified archive bytes, never a freshly rebuilt or user-provided file.
    pub fn verified_bytes(&self, store: &ProjectStore) -> Result<Vec<u8>> {
        let path = self.verified_path(store)?;
        let data = read(&path, MAX_APK_BYTES)?;
        if self.bytes != data.len() as u64 || content_hash(&data) != self.sha256 {
            return Err("Содержимое APK изменилось во время чтения.".into());
        }
        Ok(data)
    }
    pub fn delete(&self, store: &ProjectStore) -> Result<()> {
        let _lock = BUILD_LOCK.lock().map_err(|_| "Сборка прервана")?;
        let dir = archive(store, &self.project)?.join(self.code.to_string());
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err("Архив недоступен".into());
        }
        // Keep the counter even if this was an old pre-counter APK.
        let version = last_version(store, &self.project)?;
        atomic(
            &directory(store.workspace_root().join("build-versions"))?.join(&self.project),
            version.to_string().as_bytes(),
        )?;
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}

pub enum Input<'a> {
    Html(&'a [u8]),
    Native(&'a Path),
}

/// Every build has its own staging folder. Signing and verification finish
/// before the archive directory appears. The counter never rolls backwards.
pub fn build(
    store: &ProjectStore,
    id: &str,
    input: Input<'_>,
    expected_hash: &str,
) -> Result<BuildRecord> {
    let _lock = BUILD_LOCK.lock().map_err(|_| "Сборка прервана")?;
    let options = settings(store, id)?;
    let root = store.workspace_root();
    let previous = last_version(store, id)?;
    let code = previous
        .max(1)
        .checked_add(1)
        .filter(|v| *v <= MAX_CODE)
        .ok_or("Исчерпаны номера версий")?;
    if store.source_hash(id)? != expected_hash {
        return Err("Во время сборки исходники изменились. Повтори сборку.".into());
    }
    let dir = directory(root.join("builds"))?;
    let stage = dir.join(format!(".stage-{}-{}", std::process::id(), now()));
    fs::create_dir(&stage)?;
    let result = (|| -> Result<BuildRecord> {
        let unsigned = stage.join("unsigned.apk");
        match input {
            Input::Html(template) => {
                crate::build_html_configured(store, id, template, &unsigned, &options, code)?
            }
            Input::Native(library) => {
                crate::build_native_configured(store, id, library, &unsigned, &options, code)?
            }
        }
        let keys = directory(root.join("project-signing"))?;
        if previous > 0
            && (!keys.join(format!("{id}.pk8")).try_exists()?
                || !keys.join(format!("{id}.der")).try_exists()?)
        {
            return Err("Нет исходного ключа подписи. Восстанови резервную копию проекта.".into());
        }
        let signed = stage.join("app.apk");
        let key = load_or_create(&keys, id)?;
        sign_project_apk(&unsigned, &signed, keys, id)?;
        let record = inspect(store, id, &signed, Some(expected_hash.into()))?;
        if record.certificate != content_hash(&key.certificate_der)
            || record.code != code
            || record.version != options.version_for(code)
        {
            return Err("Ошибка проверки версии или подписи APK.".into());
        }
        if store.source_hash(id)? != expected_hash || settings(store, id)? != options {
            return Err("Во время сборки проект изменился. Повтори сборку.".into());
        }
        atomic(
            &root.join("project-signing").join(format!("{id}.package")),
            options.package.as_bytes(),
        )?;
        atomic(
            &directory(root.join("build-versions"))?.join(id),
            code.to_string().as_bytes(),
        )?;
        persist(store, id, &signed, &record)?;
        Ok(record)
    })();
    let _ = fs::remove_dir_all(stage);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use apkforge_core::ProjectKind;
    const DEX: &[u8] = include_bytes!("../../apkforge-android/assets/html-runtime.apk");

    fn fixture() -> (ProjectStore, String) {
        let dir = std::env::temp_dir().join(format!(
            "apkforge-releases-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let s = ProjectStore::open(dir).unwrap();
        let p = s.create("Первый проект", ProjectKind::Html).unwrap();
        (s, p.id)
    }
    fn make(s: &ProjectStore, id: &str) -> BuildRecord {
        build(s, id, Input::Html(DEX), &s.source_hash(id).unwrap()).unwrap()
    }
    #[test]
    fn retains_verified_releases_and_does_not_reuse_version_numbers() {
        let (s, id) = fixture();
        let mut config = settings(&s, &id).unwrap();
        config.label = "Проверка & тест".into();
        config.package = "org.example.testapp".into();
        config.version = "2.1.0".into();
        config.internet = false;
        save_settings(&s, &id, &config).unwrap();
        s.write_text(&id, ".env", "not for upload").unwrap();
        let a = make(&s, &id);
        assert_eq!(a.version, "2.1.0");
        assert_eq!(a.package, "org.example.testapp");
        let path = a.verified_path(&s).unwrap();
        assert_eq!(a.verified_bytes(&s).unwrap(), fs::read(&path).unwrap());
        let mut parsed = apk::Apk::open(&path).unwrap();
        assert!(!parsed.contains("assets/.env"));
        assert!(parsed.contains("resources.arsc"));
        assert_eq!(parsed.label().unwrap().as_deref(), Some("Проверка & тест"));
        config.version.clear();
        config.package = "org.example.other".into();
        assert!(save_settings(&s, &id, &config).is_err());
        config.package = a.package.clone();
        save_settings(&s, &id, &config).unwrap();
        let hash = s.source_hash(&id).unwrap();
        s.write_text(&id, "app.js", "console.log(42)").unwrap();
        assert!(build(&s, &id, Input::Html(DEX), &hash).is_err());
        let b = make(&s, &id);
        assert_eq!(b.version, format!("1.0.{}", b.code));
        assert_eq!(a.certificate, b.certificate);
        assert_eq!(b.code, a.code + 1);
        assert_ne!(b.sha256, a.sha256);
        let s = ProjectStore::open(s.workspace_root()).unwrap();
        assert_eq!(history(&s, &id).unwrap(), vec![b.clone(), a.clone()]);
        assert_eq!(a.verified_path(&s).unwrap(), path);
        fs::copy(b.verified_path(&s).unwrap(), &path).unwrap();
        assert!(a.verified_path(&s).is_err());
        b.delete(&s).unwrap();
        let c = make(&s, &id);
        assert!(c.code > b.code);
        fs::remove_dir_all(s.workspace_root()).unwrap();
    }

    #[test]
    fn adopts_old_signed_apk_once_and_keeps_key() {
        let (s, id) = fixture();
        let root = s.workspace_root();
        let unsigned = root.join("old-unsigned.apk");
        let old = directory(root.join("builds"))
            .unwrap()
            .join(format!("{id}.apk"));
        crate::build_html_version(
            &s,
            &id,
            DEX,
            &unsigned,
            &settings(&s, &id).unwrap().package,
            "Старая версия",
            8,
        )
        .unwrap();
        sign_project_apk(&unsigned, &old, root.join("project-signing"), &id).unwrap();
        let h = history(&s, &id).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].code, 8);
        assert_eq!(sha256_file(&old).unwrap(), h[0].sha256);
        let b = make(&s, &id);
        assert_eq!(b.code, 9);
        assert_eq!(b.certificate, h[0].certificate);
        h[0].delete(&s).unwrap();
        assert_eq!(history(&s, &id).unwrap(), vec![b]);
        assert!(old.exists());
        fs::remove_dir_all(root.join("project-signing")).unwrap();
        assert!(build(&s, &id, Input::Html(DEX), &s.source_hash(&id).unwrap()).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_invalid_settings_and_reserved_ids() {
        let (s, id) = fixture();
        let mut value = settings(&s, &id).unwrap();
        for pkg in [
            "org.apkforge.mobile",
            "org.apkforge.mobile.preview",
            "a..b",
            "bad name",
            "a.b\"<",
            "../app",
            "a.123",
        ] {
            value.package = pkg.into();
            assert!(save_settings(&s, &id, &value).is_err(), "{pkg}");
        }
        value.package = "one.two".into();
        value.icon = "icon.png".into();
        s.write_binary_bounded(&id, "icon.png", b"broken").unwrap();
        assert!(save_settings(&s, &id, &value).is_err());
        let valid = settings(&s, &id).unwrap().icon_bytes(&s, &id).unwrap();
        s.write_binary_bounded(&id, "icon.png", &valid).unwrap();
        save_settings(&s, &id, &value).unwrap();
        let p = s.create("Второй", ProjectKind::Html).unwrap();
        value.icon.clear();
        assert!(save_settings(&s, &p.id, &value).is_err());
        fs::remove_dir_all(s.workspace_root()).unwrap();
    }
}
