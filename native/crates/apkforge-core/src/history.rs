//! Immutable snapshots of native Rust projects, restored as *new* projects.
//! The old workspace and its previous snapshots are never overwritten.
use super::{ProjectInfo, ProjectStore, check_id, check_name, invalid, safe_relative};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_SNAPSHOTS: usize = 30;
const MAX_FILE: u64 = 512 * 1024;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeSnapshot {
    pub id: String,
    pub label: String,
    pub timestamp: u64,
    pub file_count: usize,
    pub bytes: u64,
    pub sha256: Option<String>,
}

fn millis() -> io::Result<u128> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis())
}
fn id_valid(id: &str) -> bool {
    id.starts_with("s-")
        && id.len() > 8
        && id.len() < 95
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}
fn read_snapshot(root: &Path, id: &str) -> io::Result<NativeSnapshot> {
    if !id_valid(id) {
        return Err(invalid("invalid snapshot ID"));
    }
    let path = root.join(id);
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(invalid("snapshot directory invalid"));
    }
    let path = path.join("metadata.json");
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 8192 {
        return Err(invalid("snapshot metadata invalid"));
    }
    let v: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let label = v
        .get("label")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("missing label"))?;
    check_name(label)?;
    let timestamp = v
        .get("timestamp")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| invalid("missing timestamp"))?;
    let file_count = v
        .get("file_count")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| invalid("missing file count"))? as usize;
    let bytes = v
        .get("bytes")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| invalid("missing bytes"))?;
    Ok(NativeSnapshot {
        id: id.to_owned(),
        label: label.to_owned(),
        timestamp,
        file_count,
        bytes,
        sha256: match v.get("sha256") {
            Some(value) => Some(
                value
                    .as_str()
                    .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or_else(|| invalid("invalid snapshot digest"))?
                    .to_owned(),
            ),
            None => None,
        },
    })
}

impl ProjectStore {
    fn native_history_root(&self, project_id: &str) -> io::Result<PathBuf> {
        check_id(project_id)?;
        if self.get(project_id)?.legacy {
            return Err(invalid("only native project history supported"));
        }
        let project = self.root.join("projects").join(project_id);
        let meta = fs::symlink_metadata(&project)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(invalid("invalid project folder"));
        }
        let path = project.join(".snapshots");
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                Err(invalid("snapshot directory is unsafe"))
            }
            Ok(_) => Ok(path),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(path),
            Err(err) => Err(err),
        }
    }

    /// Return native snapshots without including them in project-files count.
    pub fn native_snapshots(&self, id: &str) -> io::Result<Vec<NativeSnapshot>> {
        let path = self.native_history_root(id)?;
        if !path.exists() {
            return Ok(Vec::new());
        }
        let mut snapshots = Vec::new();
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let Some(name) = entry.file_name().into_string().ok() else {
                continue;
            };
            if !id_valid(&name) {
                continue;
            }
            snapshots.push(read_snapshot(&path, &name)?);
            if snapshots.len() > MAX_SNAPSHOTS {
                return Err(invalid("too many stored snapshots"));
            }
        }
        snapshots.sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then(a.id.cmp(&b.id)));
        Ok(snapshots)
    }

    /// Keep an undo point for external tools, reusing an identical verified
    /// snapshot to avoid filling history when opening a shell repeatedly.
    pub fn checkpoint(&self, id: &str, label: &str) -> io::Result<NativeSnapshot> {
        if let Some(latest) = self.native_snapshots(id)?.pop()
            && latest.sha256.as_deref() == Some(&self.source_hash(id)?)
            && self.snapshot_sources(id, &latest.id).is_ok()
        {
            return Ok(latest);
        }
        self.snapshot_native(id, label)
    }

    /// Create a complete, immutable snapshot of the current project's files.
    pub fn snapshot_native(&self, id: &str, label: &str) -> io::Result<NativeSnapshot> {
        let label = check_name(label)?;
        let path = self.native_history_root(id)?;
        if self.native_snapshots(id)?.len() >= MAX_SNAPSHOTS {
            return Err(invalid(
                "Уже есть 30 снимков. Удали ненужный снимок в истории.",
            ));
        }
        let live = self.project_files(id)?;
        fs::create_dir_all(&path)?;
        let unique = format!(
            "s-{}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_nanos(),
            std::process::id()
        );
        let staging = path.join(format!(".partial-{}", unique));
        fs::create_dir(&staging)?;
        let result = (|| -> io::Result<NativeSnapshot> {
            let workspace = staging.join("files");
            fs::create_dir(&workspace)?;
            let mut count = 0usize;
            let mut bytes = 0u64;
            let mut hash = Sha256::new();
            for file in live {
                let rel = safe_relative(&file.path)?;
                let data = self.read_binary_bounded(id, &file.path, MAX_FILE)?;
                if data.len() as u64 != file.bytes {
                    return Err(invalid("project source changed during snapshot"));
                }
                super::editing::append_hash(&mut hash, &file.path, &data);
                let dest = workspace.join(rel);
                fs::create_dir_all(dest.parent().ok_or_else(|| invalid("missing parent"))?)?;
                let mut output = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(dest)?;
                use std::io::Write;
                output.write_all(&data)?;
                output.sync_all()?;
                count += 1;
                bytes = bytes
                    .checked_add(data.len() as u64)
                    .ok_or_else(|| invalid("snapshot size overflow"))?;
            }
            let snap = NativeSnapshot {
                id: unique.clone(),
                label: label.into(),
                timestamp: millis()? as u64,
                file_count: count,
                bytes,
                sha256: Some(super::editing::hex(&hash.finalize())),
            };
            let metadata = serde_json::json!({"label":snap.label,"timestamp":snap.timestamp,
                "file_count":snap.file_count,"bytes":snap.bytes,"sha256":snap.sha256});
            fs::write(
                staging.join("metadata.json"),
                serde_json::to_vec(&metadata)?,
            )?;
            fs::rename(&staging, path.join(&snap.id))?;
            Ok(snap)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(staging);
        }
        result
    }

    pub fn snapshot_sources(
        &self,
        project_id: &str,
        snapshot_id: &str,
    ) -> io::Result<Vec<(String, Vec<u8>)>> {
        let root = self.native_history_root(project_id)?;
        let snap = read_snapshot(&root, snapshot_id)?;
        let files_root = root.join(snapshot_id).join("files");
        let files = super::migrate::regular_tree(&files_root, false)?;
        if files.len() != snap.file_count
            || files.iter().map(|f| f.bytes).sum::<u64>() != snap.bytes
        {
            return Err(invalid("Содержимое снимка не совпадает с описанием"));
        }
        let mut hash = Sha256::new();
        let mut result = Vec::with_capacity(files.len());
        for file in files {
            super::check_public_path(&file.path)?;
            let data = super::bounded_file(&files_root.join(&file.path), MAX_FILE)?;
            if data.len() as u64 != file.bytes {
                return Err(invalid("Размер файла снимка изменился"));
            }
            super::editing::append_hash(&mut hash, &file.path, &data);
            result.push((file.path, data));
        }
        if let Some(expected) = snap.sha256 {
            if expected != super::editing::hex(&hash.finalize()) {
                return Err(invalid("Контрольная сумма снимка не совпадает"));
            }
        }
        Ok(result)
    }

    pub fn delete_snapshot(&self, project_id: &str, snapshot_id: &str) -> io::Result<()> {
        let root = self.native_history_root(project_id)?;
        if !id_valid(snapshot_id) {
            return Err(invalid("invalid snapshot ID"));
        }
        let path = root.join(snapshot_id);
        if !fs::symlink_metadata(&path)?.is_dir() {
            return Err(invalid("invalid snapshot directory"));
        }
        fs::remove_dir_all(path)
    }

    /// Safe restore: create a fresh editable project, leave all current and
    /// historical work intact. A failed restore removes only its new copy.
    pub fn restore_native_snapshot_as_copy(
        &self,
        project_id: &str,
        snapshot_id: &str,
    ) -> io::Result<ProjectInfo> {
        let original = self.get(project_id)?;
        let files = self.snapshot_sources(project_id, snapshot_id)?;
        let restored_name = format!(
            "Восстановлено: {}",
            original.name.chars().take(59).collect::<String>()
        );
        let clone = self.create_project(&restored_name, original.kind, false)?;
        let clone_root = self.root.join("projects").join(&clone.id);
        let result = (|| -> io::Result<()> {
            for (path, data) in files {
                self.write_binary_bounded(&clone.id, &path, &data)?;
            }
            fs::write(
                clone_root.join(".apkforge-restored-from"),
                format!("{}:{}", project_id, snapshot_id),
            )?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = fs::remove_dir_all(&clone_root);
            return Err(error);
        }
        Ok(clone)
    }
}

#[cfg(test)]
mod tests {
    use super::super::ProjectKind;
    use super::*;
    #[test]
    fn snapshots_round_trip_without_destroying_current_work() {
        let root = std::env::temp_dir().join(format!(
            "apkforge-snapshot-{}-{}",
            std::process::id(),
            millis().unwrap()
        ));
        let store = ProjectStore::open(root.join("apkforge")).unwrap();
        let p = store.create("Перекличка", ProjectKind::Html).unwrap();
        store
            .write_text(&p.id, "index.html", "<h1>Первый</h1>")
            .unwrap();
        store
            .write_binary_bounded(&p.id, "assets/logo.png", &[0, 128, 255])
            .unwrap();
        let a = store.snapshot_native(&p.id, "Начальная версия").unwrap();
        store
            .write_text(&p.id, "index.html", "<h1>Изменён</h1>")
            .unwrap();
        let b = store.snapshot_native(&p.id, "Вторая версия").unwrap();
        assert_eq!(store.native_snapshots(&p.id).unwrap(), vec![a.clone(), b]);
        assert_eq!(store.project_files(&p.id).unwrap().len(), 2);
        let copy = store.restore_native_snapshot_as_copy(&p.id, &a.id).unwrap();
        assert_eq!(
            store.read_text(&copy.id, "index.html").unwrap(),
            "<h1>Первый</h1>"
        );
        assert_eq!(
            store.read_text(&p.id, "index.html").unwrap(),
            "<h1>Изменён</h1>"
        );
        assert_eq!(
            store
                .read_binary_bounded(&copy.id, "assets/logo.png", 512 * 1024)
                .unwrap(),
            vec![0, 128, 255]
        );
        assert_eq!(store.native_snapshots(&p.id).unwrap().len(), 2);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn editor_cannot_violate_legacy_workspace_file_limits() {
        let root = std::env::temp_dir().join(format!(
            "apkforge-quota-{}-{}",
            std::process::id(),
            millis().unwrap()
        ));
        let store = ProjectStore::open(root.join("apkforge")).unwrap();
        let p = store.create("Quota", ProjectKind::Html).unwrap();
        assert!(
            store
                .write_text(&p.id, "huge.txt", &"A".repeat(512 * 1024 + 1))
                .is_err()
        );
        assert!(
            store
                .write_binary_bounded(&p.id, "huge.png", &vec![42u8; 512 * 1024 + 1])
                .is_err()
        );
        assert_eq!(store.project_files(&p.id).unwrap().len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn metadata_is_immutable_to_editor() {
        let root = std::env::temp_dir().join(format!(
            "apkforge-meta-{}-{}",
            std::process::id(),
            millis().unwrap()
        ));
        let store = ProjectStore::open(root.join("apkforge")).unwrap();
        let p = store
            .create("Test", super::super::ProjectKind::Html)
            .unwrap();
        for name in [
            ".apkforge-name",
            ".snapshots/s-evil/files/index.html",
            ".legacy-metadata",
        ] {
            assert!(store.write_text(&p.id, name, "data").is_err());
            assert!(store.write_binary_bounded(&p.id, name, b"data").is_err());
        }
        assert_eq!(store.get(&p.id).unwrap().name, "Test");
        fs::remove_dir_all(root).unwrap();
    }
}
