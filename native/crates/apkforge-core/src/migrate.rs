//! Strict, one-way, copy-on-write import of v1.8.x workspace files.
//!
//! Original files, snapshots and chats remain untouched. Refuse symlinks,
//! traversal, too many files and excessive space consumption before copying.
use super::{ProjectInfo, ProjectKind, ProjectStore, check_name, invalid, safe_relative};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

const MAX_LEGACY_FILES: usize = 150;
const MAX_LEGACY_FILE_BYTES: u64 = 512 * 1024;
const MAX_LEGACY_WORKSPACE_BYTES: u64 = 6 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectFile {
    pub path: String,
    pub bytes: u64,
}

pub(crate) fn regular_tree(root: &Path, hide_internal: bool) -> io::Result<Vec<ProjectFile>> {
    let metadata = fs::symlink_metadata(root)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(invalid("workspace root is not a real directory"));
    }
    let mut pending = vec![PathBuf::new()];
    let mut result = Vec::new();
    let mut total = 0u64;
    while let Some(dir) = pending.pop() {
        if dir.components().count() > 9 {
            return Err(invalid("workspace is nested too deeply"));
        }
        for entry in fs::read_dir(root.join(&dir))? {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.file_type().is_symlink() {
                return Err(invalid("legacy symlinks are forbidden during import"));
            }
            let name = dir.join(entry.file_name());
            let rel = name.to_str().ok_or_else(|| invalid("non-UTF-8 path"))?;
            // Never recurse into .snapshots. Filtering after scanning would
            // mistakenly count all stored snapshots as live project files.
            if hide_internal
                && dir.as_os_str().is_empty()
                && (rel == ".snapshots"
                    || rel.starts_with(".apkforge-")
                    || rel.starts_with(".legacy-"))
            {
                continue;
            }
            if hide_internal
                && (entry.file_name() == ".git"
                    || entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".apkforge-tmp-"))
            {
                continue;
            }
            safe_relative(rel)?;
            if meta.is_dir() {
                if name.components().count() > 9 {
                    return Err(invalid("workspace is nested too deeply"));
                }
                pending.push(name);
            } else if meta.is_file() {
                if meta.len() > MAX_LEGACY_FILE_BYTES {
                    return Err(invalid("legacy file exceeds workspace limit"));
                }
                total = total
                    .checked_add(meta.len())
                    .ok_or_else(|| invalid("workspace overflow"))?;
                if total > MAX_LEGACY_WORKSPACE_BYTES {
                    return Err(invalid("workspace exceeds 6 MiB limit"));
                }
                result.push(ProjectFile {
                    path: rel.to_string(),
                    bytes: meta.len(),
                });
                if result.len() > MAX_LEGACY_FILES {
                    return Err(invalid("too many legacy workspace files"));
                }
            } else {
                return Err(invalid("special files cannot be imported"));
            }
        }
    }
    result.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(result)
}

impl ProjectStore {
    /// List only source files, excluding private .apkforge metadata.
    pub fn project_files(&self, id: &str) -> io::Result<Vec<ProjectFile>> {
        if self.get(id)?.legacy {
            let dir = self.existing_legacy_project_dir(id)?;
            regular_tree(&dir.join("workspace"), false)
        } else {
            let dir = self.root.join("projects").join(id);
            let metadata = fs::symlink_metadata(&dir)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(invalid("invalid project directory"));
            }
            let mut result = regular_tree(&dir, true)?;
            result.retain(|p| {
                !p.path.starts_with(".apkforge-")
                    && !p.path.starts_with(".legacy-")
                    && !p.path.starts_with(".snapshots/")
            });
            Ok(result)
        }
    }

    /// Import legacy workspace into a new editable Rust project. Existing
    /// legacy metadata, versions, chat history and workspace never change.
    /// The origin ID allows later controlled import of snapshots and chats.
    pub fn import_legacy_project(&self, id: &str) -> io::Result<ProjectInfo> {
        let old = self.get(id)?;
        if !old.legacy {
            return Err(invalid("only historical projects can be imported"));
        }
        check_name(&old.name)?;
        let src = self.existing_legacy_project_dir(id)?.join("workspace");
        let files = regular_tree(&src, false)?;
        let new = self.create_project(&old.name, ProjectKind::Html, false)?;
        let out = self.root.join("projects").join(&new.id);
        let result = (|| -> io::Result<()> {
            for file in &files {
                let rel = safe_relative(&file.path)?;
                let src_file = src.join(&rel);
                if fs::symlink_metadata(&src_file)?.file_type().is_symlink() {
                    return Err(invalid("source became a symlink"));
                }
                let dst_file = out.join(&rel);
                if let Some(parent) = dst_file.parent() {
                    fs::create_dir_all(parent)?;
                }
                super::check_public_path(&file.path)?;
                let mut source = File::open(src_file)?.take(MAX_LEGACY_FILE_BYTES + 1);
                let mut destination = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(dst_file)?;
                let copied = io::copy(&mut source, &mut destination)?;
                if copied != file.bytes || copied > MAX_LEGACY_FILE_BYTES {
                    return Err(invalid("legacy file changed while importing"));
                }
                destination.sync_all()?;
            }
            // Preserve mapping without modifying the legacy project's files.
            fs::write(out.join(".apkforge-origin-id"), id)?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = fs::remove_dir_all(out);
            return Err(error);
        }
        Ok(new)
    }

    /// Restore a cryptographically verified v1.8.x history ZIP into a NEW
    /// native project. The original project and ZIP remain untouched.
    pub fn restore_legacy_snapshot_as_copy(
        &self,
        project_id: &str,
        revision_id: &str,
    ) -> io::Result<ProjectInfo> {
        use sha2::{Digest, Sha256};
        let project = self.get(project_id)?;
        if !project.legacy {
            return Err(invalid("only legacy snapshots supported here"));
        }
        let versions = self.legacy_versions(project_id)?;
        let revision = versions
            .iter()
            .find(|r| r.id == revision_id)
            .ok_or_else(|| invalid("legacy revision is not indexed"))?;
        let old = self.existing_legacy_project_dir(project_id)?;
        let archive = old.join("versions").join(format!("{}.zip", revision.id));
        let meta = fs::symlink_metadata(&archive)?;
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 16 * 1024 * 1024 {
            return Err(invalid("legacy revision archive is not a safe file"));
        }
        let bytes = fs::read(&archive)?;
        let hash = Sha256::digest(&bytes)
            .iter()
            .map(|v| format!("{v:02x}"))
            .collect::<String>();
        if !hash.eq_ignore_ascii_case(&revision.sha256) {
            return Err(invalid("legacy snapshot SHA-256 does not match index"));
        }
        let name = format!(
            "Из истории: {}",
            project.name.chars().take(64).collect::<String>()
        );
        let clone = super::zip_project::import_html_zip(self, &archive, &name)?;
        let created = self.root.join("projects").join(&clone.id);
        // This source project remains read-only; record origin association.
        let provenance = fs::write(created.join(".apkforge-origin-id"), project_id)
            .and_then(|_| fs::write(created.join(".apkforge-restored-from"), revision_id));
        if let Err(error) = provenance {
            let _ = fs::remove_dir_all(created);
            return Err(error);
        }
        Ok(clone)
    }

    /// Origin ID, for finding immutable legacy chats/snapshots later.
    pub fn imported_legacy_id(&self, id: &str) -> io::Result<Option<String>> {
        let p = self.get(id)?;
        if p.legacy {
            return Ok(Some(p.id));
        }
        let file = self
            .root
            .join("projects")
            .join(id)
            .join(".apkforge-origin-id");
        match fs::read_to_string(file) {
            Ok(text) => {
                let id = text.trim();
                if self.legacy_projects()?.iter().any(|p| p.id == id) {
                    Ok(Some(id.to_string()))
                } else {
                    Err(invalid("legacy origin is not indexed"))
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Rename native project without modifying historical workspace.
    pub fn rename_native(&self, id: &str, name: &str) -> io::Result<()> {
        if self.get(id)?.legacy {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "original legacy projects are immutable",
            ));
        }
        let name = check_name(name)?;
        let dir = self.root.join("projects").join(id);
        super::atomic_write(&dir.join(".apkforge-name"), name.as_bytes())
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_store() -> ProjectStore {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        ProjectStore::open(
            std::env::temp_dir()
                .join(format!("apkforge-import-{}-{unique}", std::process::id()))
                .join("apkforge"),
        )
        .unwrap()
    }

    fn make_legacy(store: &ProjectStore, id: &str) -> PathBuf {
        let root = store.root.parent().unwrap().join("apkforge-projects");
        let ws = root.join(id).join("workspace");
        fs::create_dir_all(ws.join("js")).unwrap();
        let json = format!(r#"{{"projects":[{{"id":"{id}","name":"Перекличка","versions":[]}}]}}"#);
        fs::write(root.join("projects.json"), json).unwrap();
        fs::write(ws.join("index.html"), "<h1>Моя работа</h1>").unwrap();
        fs::write(ws.join("js/app.js"), "console.log(42)").unwrap();
        ws
    }

    #[test]
    fn clone_legacy_without_mutation_and_edit_rust_copy() {
        let store = test_store();
        let id = "a1234567-0b0c-4a4a-8f8f-123456789012";
        let ws = make_legacy(&store, id);
        let old_index = fs::read(ws.join("index.html")).unwrap();
        let old_js = fs::read(ws.join("js/app.js")).unwrap();
        let clone = store.import_legacy_project(id).unwrap();
        assert!(!clone.legacy);
        assert_eq!(clone.name, "Перекличка");
        assert_eq!(
            store.imported_legacy_id(&clone.id).unwrap(),
            Some(id.to_string())
        );
        assert_eq!(
            store.read_text(&clone.id, "js/app.js").unwrap(),
            "console.log(42)"
        );
        assert_eq!(store.project_files(&clone.id).unwrap().len(), 2);
        store
            .write_text(&clone.id, "index.html", "<h1>Новая версия</h1>")
            .unwrap();
        store.rename_native(&clone.id, "Перекличка 2").unwrap();
        assert_eq!(store.get(&clone.id).unwrap().name, "Перекличка 2");
        assert_eq!(fs::read(ws.join("index.html")).unwrap(), old_index);
        assert_eq!(fs::read(ws.join("js/app.js")).unwrap(), old_js);
    }

    #[cfg(unix)]
    #[test]
    fn reject_symlink_and_keep_original_untouched() {
        use std::os::unix::fs::symlink;
        let store = test_store();
        let id = "b1234567-0b0c-4a4a-8f8f-123456789012";
        let ws = make_legacy(&store, id);
        symlink("/etc/passwd", ws.join("evil")).unwrap();
        assert!(store.import_legacy_project(id).is_err());
        assert!(
            store
                .read_text(id, "index.html")
                .unwrap()
                .contains("Моя работа")
        );
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn reject_overlarge_legacy_file_before_mutation() {
        let store = test_store();
        let id = "c1234567-0b0c-4a4a-8f8f-123456789012";
        let ws = make_legacy(&store, id);
        File::create(ws.join("big.bin"))
            .unwrap()
            .set_len(MAX_LEGACY_FILE_BYTES + 1)
            .unwrap();
        assert!(store.import_legacy_project(id).is_err());
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn restores_verified_legacy_zip_to_copy_and_rejects_tampering() {
        use sha2::{Digest, Sha256};
        use std::io::Write;
        use zip::{ZipWriter, write::SimpleFileOptions};
        let store = test_store();
        let id = "d1234567-0b0c-4a4a-8f8f-123456789012";
        let ws = make_legacy(&store, id);
        let original = fs::read(ws.join("index.html")).unwrap();
        let versions = ws.parent().unwrap().join("versions");
        fs::create_dir_all(&versions).unwrap();
        let version = "v1-1730000000000";
        let archive = versions.join(format!("{version}.zip"));
        {
            let mut zip = ZipWriter::new(File::create(&archive).unwrap());
            zip.start_file("index.html", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"<h1>Old archived</h1>").unwrap();
            zip.finish().unwrap();
        }
        let hash = Sha256::digest(fs::read(&archive).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let base = ws.parent().unwrap().parent().unwrap();
        let index = base.join("projects.json");
        let value = serde_json::json!({"projects":[{
            "id":id,"name":"Перекличка",
            "versions":[{
                "id":version,"label":"Старая версия","timestamp":1730000000000u64,
                "files":1,"bytes":21,"sha256":hash
            }]
        }]});
        fs::write(&index, value.to_string()).unwrap();
        let imported = store.restore_legacy_snapshot_as_copy(id, version).unwrap();
        assert_eq!(
            store.read_text(&imported.id, "index.html").unwrap(),
            "<h1>Old archived</h1>"
        );
        assert_eq!(fs::read(ws.join("index.html")).unwrap(), original);
        assert_eq!(
            store.imported_legacy_id(&imported.id).unwrap(),
            Some(id.to_string())
        );
        let old_count = store.list().unwrap().len();
        fs::write(&archive, b"tampered").unwrap();
        assert!(store.restore_legacy_snapshot_as_copy(id, version).is_err());
        assert_eq!(store.list().unwrap().len(), old_count);
    }

    #[test]
    fn native_workspace_renaming_preserves_legacy() {
        let store = test_store();
        let p = store.create("first", ProjectKind::Html).unwrap();
        store.rename_native(&p.id, "второй").unwrap();
        assert_eq!(store.get(&p.id).unwrap().name, "второй");
        assert_eq!(store.imported_legacy_id(&p.id).unwrap(), None);
    }
}
