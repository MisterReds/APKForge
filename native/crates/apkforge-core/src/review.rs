//! Validate an entire proposed edit before exposing it for review. The same
//! bytes are used for the diff, the full preview and the eventual commit.
use crate::{FileDiff, NativeSnapshot, ProjectStore, check_public_path, invalid, private_path};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, ErrorKind, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub struct Review {
    project: String,
    base: String,
    changes: Vec<(FileDiff, Vec<u8>)>,
}

fn conflict() -> io::Error {
    invalid("С момента запроса проект изменился. Отправь задачу ещё раз с актуальными файлами.")
}
fn source_path(name: &str) -> io::Result<()> {
    check_public_path(name)?;
    if private_path(name)
        || name.split('/').any(|p| {
            p.starts_with('.')
                || matches!(
                    p,
                    "private" | "secrets" | "node_modules" | "target" | "apkforge-target"
                )
        })
    {
        return Err(invalid(
            "Агент пытается изменить скрытый или приватный файл.",
        ));
    }
    Ok(())
}
impl Review {
    pub fn project(&self) -> &str {
        &self.project
    }
    pub fn changes(&self) -> &[(FileDiff, Vec<u8>)] {
        &self.changes
    }
    pub fn prepare(
        store: &ProjectStore,
        id: &str,
        base: &str,
        files: Vec<(String, Vec<u8>)>,
    ) -> io::Result<Self> {
        if store.get(id)?.legacy || files.len() > 150 {
            return Err(invalid(
                "Проект доступен только для чтения или слишком много файлов.",
            ));
        }
        if store.source_hash(id)? != base {
            return Err(conflict());
        }
        let mut sizes: BTreeMap<String, u64> = store
            .project_files(id)?
            .into_iter()
            .map(|f| (f.path, f.bytes))
            .collect();
        let mut seen = BTreeSet::new();
        let mut changes = Vec::new();
        for (path, bytes) in files {
            source_path(&path)?;
            if bytes.len() > 512 * 1024 || !seen.insert(path.clone()) {
                return Err(invalid(
                    "Повторяющееся имя или слишком большой файл в ответе агента.",
                ));
            }
            let before = match store.read_binary_bounded(id, &path, 512 * 1024) {
                Ok(data) => Some(data),
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            if let Some(diff) = FileDiff::compare(&path, before.as_deref(), Some(&bytes)) {
                sizes.insert(path, bytes.len() as u64);
                changes.push((diff, bytes));
            }
        }
        if sizes.len() > 150 || sizes.values().sum::<u64>() > 6 * 1024 * 1024 {
            return Err(invalid(
                "Изменения превысят лимит проекта в 150 файлов или 6 МБ.",
            ));
        }
        for path in sizes.keys() {
            if Path::new(path)
                .ancestors()
                .skip(1)
                .any(|p| p.to_str().is_some_and(|s| sizes.contains_key(s)))
            {
                return Err(invalid("Файл не может одновременно быть папкой."));
            }
        }
        if store.source_hash(id)? != base {
            return Err(conflict());
        }
        Ok(Self {
            project: id.into(),
            base: base.into(),
            changes,
        })
    }
    /// A caller must only invoke this after explicit confirmation of these
    /// changes. Refuse stale responses even if the user switched projects.
    pub fn apply(
        &self,
        store: &ProjectStore,
        current_project: &str,
        label: &str,
    ) -> io::Result<Option<NativeSnapshot>> {
        if self.project != current_project || store.source_hash(current_project)? != self.base {
            return Err(conflict());
        }
        if self.changes.is_empty() {
            return Ok(None);
        }
        let snapshot = store.checkpoint(current_project, label)?;
        if snapshot.sha256.as_deref() != Some(&self.base) {
            return Err(conflict());
        }
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let staging = store
            .workspace_root()
            .join(format!(".review-{}-{unique}", std::process::id()));
        fs::create_dir(&staging)?;
        let result = self.commit(store, &staging);
        let _ = fs::remove_dir_all(&staging);
        result?;
        Ok(Some(snapshot))
    }

    fn commit(&self, store: &ProjectStore, staging: &Path) -> io::Result<()> {
        let id = &self.project;
        let mut destinations = Vec::new();
        // Prepare every file and a rollback copy before replacing any target.
        for (n, (diff, bytes)) in self.changes.iter().enumerate() {
            let path = store.checked_path(id, &diff.path)?;
            let parent = path
                .parent()
                .ok_or_else(|| invalid("Нет родительской папки"))?;
            fs::create_dir_all(parent)?;
            let path = store.checked_path(id, &diff.path)?;
            let old = if diff.kind == crate::ChangeKind::Added {
                if fs::symlink_metadata(&path).is_ok() {
                    return Err(conflict());
                }
                None
            } else {
                let backup = staging.join(format!("{n}.old"));
                fs::copy(&path, &backup)?;
                fs::File::open(&backup)?.sync_all()?;
                Some(backup)
            };
            let new = staging.join(format!("{n}.new"));
            let mut f = fs::File::create_new(&new)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            destinations.push((path, old, new));
        }
        if store.source_hash(id)? != self.base {
            return Err(conflict());
        }
        for (n, (path, old, new)) in destinations.iter().enumerate() {
            let write = if old.is_some() {
                fs::rename(new, path)
            } else {
                crate::move_new(new, path)
            };
            if let Err(error) = write {
                let mut restored = true;
                for (path, old, _) in destinations[..n].iter().rev() {
                    let result = if let Some(old) = old {
                        fs::rename(old, path)
                    } else {
                        fs::remove_file(path)
                    };
                    restored &= result.is_ok();
                }
                if !restored {
                    return Err(io::Error::other(
                        "Не удалось отменить все изменения. Восстанови снимок из истории.",
                    ));
                }
                return Err(error);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProjectKind;
    #[test]
    fn proposed_edit_is_exact_and_reversible() {
        let root = std::env::temp_dir().join(format!("review-{}", std::process::id()));
        let store = ProjectStore::open(&root).unwrap();
        let id = store.create("Sample", ProjectKind::Html).unwrap().id;
        let base = store.source_hash(&id).unwrap();
        for path in [
            "../outside",
            ".env",
            "id_rsa",
            "secrets/a",
            "nested/.config",
            "private.key",
            "/.apkforge-settings",
        ] {
            assert!(
                Review::prepare(
                    &store,
                    &id,
                    &base,
                    vec![("index.html".into(), vec![]), (path.into(), vec![])]
                )
                .is_err()
            );
        }
        for path in ["a", "a/b"] {
            assert!(
                Review::prepare(
                    &store,
                    &id,
                    &base,
                    vec![("a".into(), vec![]), (path.into(), vec![])]
                )
                .is_err()
            );
        }
        assert_eq!(store.source_hash(&id).unwrap(), base);
        let review = Review::prepare(
            &store,
            &id,
            &base,
            vec![
                ("index.html".into(), b"new".to_vec()),
                ("css/theme.css".into(), b"body{}".to_vec()),
            ],
        )
        .unwrap();
        assert_eq!(review.changes().len(), 2);
        assert_eq!(store.source_hash(&id).unwrap(), base);
        assert!(review.apply(&store, "other", "Before").is_err());
        let snapshot = review.apply(&store, &id, "Before").unwrap().unwrap();
        assert_eq!(store.read_text(&id, "index.html").unwrap(), "new");
        assert_eq!(store.read_text(&id, "css/theme.css").unwrap(), "body{}");
        assert!(review.apply(&store, &id, "Before").is_err());
        assert_eq!(snapshot.sha256.as_deref(), Some(base.as_str()));
        assert!(store.snapshot_sources(&id, &snapshot.id).is_ok());
        fs::remove_dir_all(root).unwrap();
    }
}
