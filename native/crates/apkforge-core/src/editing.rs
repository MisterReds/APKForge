//! Explicit editor target, recoverable drafts and guarded file operations.
use super::{
    ProjectFile, ProjectStore, atomic_write, bounded_file, check_id, check_public_path, invalid,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, ErrorKind, Write},
    path::PathBuf,
};

pub fn content_hash(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Keep common credentials out of public APKs, source exports and agent payloads.
/// This is a filename filter, not a general-purpose secret detector.
pub fn private_path(path: &str) -> bool {
    path.split('/').any(|part| {
        let part = part.to_ascii_lowercase();
        matches!(
            part.as_str(),
            ".git"
                | ".ssh"
                | ".gnupg"
                | ".android"
                | ".aws"
                | ".codex"
                | ".qwen"
                | ".gradle"
                | ".netrc"
                | ".npmrc"
                | ".pypirc"
                | ".git-credentials"
                | ".env"
                | "auth.json"
                | "credentials.json"
                | "service-account.json"
                | "google-services.json"
                | "local.properties"
                | "keystore.properties"
                | "key.properties"
                | "signing.properties"
                | "secrets.properties"
                | "id_rsa"
                | "id_ed25519"
                | "id_ecdsa"
        ) || part.starts_with(".env.")
            || part.starts_with(".apkforge-")
            || part.starts_with(".legacy-")
            || part == ".snapshots"
            || [
                ".jks",
                ".keystore",
                ".key",
                ".pk8",
                ".pem",
                ".p12",
                ".pfx",
                ".kdbx",
            ]
            .iter()
            .any(|ext| part.ends_with(ext))
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub path: String,
    pub base: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy)]
pub enum FileChange<'a> {
    New(&'a str),
    Duplicate(&'a str),
    Rename(&'a str),
    Delete,
}

fn validate_draft(draft: &Draft) -> io::Result<()> {
    check_public_path(&draft.path)?;
    if draft.base.len() != 64
        || !draft.base.bytes().all(|c| c.is_ascii_hexdigit())
        || draft.text.len() as u64 > super::MAX_TEXT_BYTES
        || draft.text.contains('\0')
    {
        return Err(invalid("Некорректный черновик или превышен размер 2 МБ"));
    }
    Ok(())
}

impl ProjectStore {
    pub fn shareable_files(&self, id: &str) -> io::Result<Vec<ProjectFile>> {
        let mut files = self.project_files(id)?;
        files.retain(|file| !private_path(&file.path));
        Ok(files)
    }

    pub fn source_hash(&self, id: &str) -> io::Result<String> {
        let mut hash = Sha256::new();
        for file in self.project_files(id)? {
            let data = self.read_binary_bounded(id, &file.path, 512 * 1024)?;
            if data.len() as u64 != file.bytes {
                return Err(invalid("Файлы изменились во время чтения"));
            }
            append_hash(&mut hash, &file.path, &data);
        }
        Ok(super::editing::hex(&hash.finalize()))
    }

    fn draft_path(&self, id: &str) -> io::Result<PathBuf> {
        check_id(id)?;
        self.get(id)?;
        let dir = self.root.join("drafts");
        fs::create_dir_all(&dir)?;
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(invalid("Некорректная папка черновиков"));
        }
        Ok(dir.join(format!("{id}.json")))
    }

    pub fn save_draft(&self, id: &str, draft: &Draft) -> io::Result<()> {
        validate_draft(draft)?;
        let payload = serde_json::json!({"path":draft.path,"base":draft.base,"text":draft.text});
        atomic_write(&self.draft_path(id)?, &serde_json::to_vec(&payload)?)
    }

    pub fn draft(&self, id: &str) -> io::Result<Option<Draft>> {
        let data = match bounded_file(&self.draft_path(id)?, 6 * super::MAX_TEXT_BYTES + 4096) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let obj: serde_json::Value = serde_json::from_slice(&data)?;
        let field = |key: &str| {
            obj[key]
                .as_str()
                .map(String::from)
                .ok_or_else(|| invalid("Неверный формат черновика"))
        };
        let draft = Draft {
            path: field("path")?,
            base: field("base")?,
            text: field("text")?,
        };
        validate_draft(&draft)?;
        Ok(Some(draft))
    }

    pub fn discard_draft(&self, id: &str) -> io::Result<()> {
        match fs::remove_file(self.draft_path(id)?) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    pub fn save_edited(&self, id: &str, path: &str, base: &str, text: &str) -> io::Result<()> {
        let old = self.read_text(id, path).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                invalid("Файл удалён. Сохрани черновик под другим именем.")
            } else {
                err
            }
        })?;
        if old == text {
            return Ok(());
        }
        if content_hash(old.as_bytes()) != base {
            return Err(invalid(
                "Файл изменён в терминале или агентом. Сохрани копию или перечитай с диска.",
            ));
        }
        self.write_text(id, path, text)
    }

    /// Never replace an existing destination, including the currently open file.
    pub fn create_file(&self, id: &str, path: &str, data: &[u8]) -> io::Result<()> {
        check_id(id)?;
        check_public_path(path)?;
        self.check_workspace_quota(id, path, data.len() as u64)?;
        let dest = self.checked_path(id, path)?;
        fs::create_dir_all(
            dest.parent()
                .ok_or_else(|| invalid("Нет родительской папки"))?,
        )?;
        let dest = self.checked_path(id, path)?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|e| {
                if e.kind() == ErrorKind::AlreadyExists {
                    invalid("Файл уже существует. Выбери другое имя.")
                } else {
                    e
                }
            })?;
        let result = output.write_all(data).and_then(|_| output.sync_all());
        if result.is_err() {
            let _ = fs::remove_file(dest);
        }
        result
    }

    /// Rename and deletion always retain a restorable snapshot.
    pub fn change_file(&self, id: &str, source: &str, change: FileChange<'_>) -> io::Result<()> {
        check_id(id)?;
        if let FileChange::New(name) = change {
            return self.create_file(id, name, &[]);
        }
        check_public_path(source)?;
        let path = self.checked_path(id, source)?;
        let bytes = bounded_file(&path, 512 * 1024)?;
        match change {
            FileChange::Duplicate(name) => self.create_file(id, name, &bytes),
            FileChange::Delete => {
                self.snapshot_native(id, "Перед удалением файла")?;
                fs::remove_file(path)
            }
            FileChange::Rename(name) => {
                check_public_path(name)?;
                let dest = self.checked_path(id, name)?;
                if dest.try_exists()? {
                    return Err(invalid("Имя уже занято"));
                }
                self.snapshot_native(id, "Перед переименованием файла")?;
                fs::create_dir_all(
                    dest.parent()
                        .ok_or_else(|| invalid("Нет родительской папки"))?,
                )?;
                let dest = self.checked_path(id, name)?;
                // Hard-link first for atomic no-clobber semantics on internal storage.
                fs::hard_link(&path, &dest)?;
                if let Err(e) = fs::remove_file(&path) {
                    let _ = fs::remove_file(dest);
                    return Err(e);
                }
                Ok(())
            }
            FileChange::New(_) => unreachable!(),
        }
    }
}

pub(super) fn append_hash(hash: &mut Sha256, path: &str, data: &[u8]) {
    hash.update((path.len() as u64).to_le_bytes());
    hash.update(path.as_bytes());
    hash.update((data.len() as u64).to_le_bytes());
    hash.update(data);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProjectKind::Html, tests::store};
    #[test]
    fn draft_survives_reopen_and_external_edit_never_clobbered() {
        let s = store();
        let id = s.create("Проект", Html).unwrap().id;
        let old = s.read_text(&id, "index.html").unwrap();
        let draft = Draft {
            path: "index.html".into(),
            base: content_hash(old.as_bytes()),
            text: "мой код".into(),
        };
        s.save_draft(&id, &draft).unwrap();
        let s = ProjectStore::open(s.workspace_root()).unwrap();
        assert_eq!(s.draft(&id).unwrap().as_ref(), Some(&draft));
        assert_eq!(s.project_files(&id).unwrap().len(), 1);
        s.write_text(&id, "index.html", "агент").unwrap();
        assert!(
            s.save_edited(&id, &draft.path, &draft.base, &draft.text)
                .is_err()
        );
        assert_eq!(s.read_text(&id, "index.html").unwrap(), "агент");
        s.create_file(&id, "local.html", draft.text.as_bytes())
            .unwrap();
        s.discard_draft(&id).unwrap();
        assert_eq!(s.draft(&id).unwrap(), None);
    }
    #[test]
    fn file_ops_are_guarded_and_recoverable() {
        let s = store();
        let id = s.create("Файлы", Html).unwrap().id;
        let old = s.read_text(&id, "index.html").unwrap();
        for name in [
            "./a",
            "a/./b",
            "a//b",
            "a/b/",
            "C:/a",
            "a/../a",
            ".apkforge-name",
            ".snapshots/x",
            ".git/config",
            "a\tb",
            "a/1/2/3/4/5/6/7/8/9/file",
        ] {
            assert!(s.create_file(&id, name, b"x").is_err(), "{name}");
        }
        assert!(
            s.change_file(&id, "", FileChange::New("index.html"))
                .is_err()
        );
        s.change_file(&id, "", FileChange::New("test.js")).unwrap();
        assert!(
            s.change_file(&id, "index.html", FileChange::Rename("test.js"))
                .is_err()
        );
        s.change_file(&id, "index.html", FileChange::Duplicate("pages/2.html"))
            .unwrap();
        s.change_file(&id, "pages/2.html", FileChange::Rename("pages/3.html"))
            .unwrap();
        s.change_file(&id, "pages/3.html", FileChange::Delete)
            .unwrap();
        let snaps = s.native_snapshots(&id).unwrap();
        assert_eq!(snaps.len(), 2);
        let p = s
            .restore_native_snapshot_as_copy(&id, &snaps[1].id)
            .unwrap();
        assert_eq!(s.read_text(&p.id, "pages/3.html").unwrap(), old);
        assert_eq!(s.read_text(&id, "index.html").unwrap(), old);
        assert!(s.read_text(&id, ".apkforge-kind").is_err());
    }
    #[test]
    fn private_files_stay_local() {
        let s = store();
        let id = s.create("Ключи", Html).unwrap().id;
        for name in [
            "app/.env",
            "signing/MyKey.JKS",
            "app/.env.production",
            "auth.json",
            "private.pem",
            "id_rsa",
            "keystore.properties",
            "local.properties",
        ] {
            s.write_text(&id, name, "private").unwrap();
        }
        assert_eq!(s.project_files(&id).unwrap().len(), 9);
        assert_eq!(s.shareable_files(&id).unwrap().len(), 1);
        let zip = s.root.join("safe.zip");
        assert_eq!(
            crate::zip_project::export_project_zip(&s, &id, &zip).unwrap(),
            1
        );
    }
    #[cfg(unix)]
    #[test]
    fn metadata_links_denied_and_temp_collision_safe() {
        let s = store();
        let id = s.create("Проект", Html).unwrap().id;
        let path = s.root.join("projects").join(&id);
        let temp = path.join(format!("index.apkforge-{}.tmp", std::process::id()));
        fs::write(&temp, "retain").unwrap();
        s.write_text(&id, "index.html", "ok").unwrap();
        assert_eq!(fs::read_to_string(temp).unwrap(), "retain");
        fs::remove_file(path.join(".apkforge-name")).unwrap();
        std::os::unix::fs::symlink(path.join("index.html"), path.join(".apkforge-name")).unwrap();
        assert!(s.get(&id).is_err());
    }
}
