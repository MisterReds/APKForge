//! Fully native Rust import/export of source project ZIP files.
//! No Java/Kotlin, WebView, Gradle, shell, rootfs or Android SDK required.
use super::{
    ProjectInfo, ProjectKind, ProjectStore, check_name, check_public_path, invalid, safe_relative,
};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const MAX_ZIP_BYTES: u64 = 16 * 1024 * 1024;
const MAX_UNPACKED: u64 = 6 * 1024 * 1024;
const MAX_FILES: usize = 150;
const MAX_FILE: u64 = 512 * 1024;

fn zip_err(e: zip::result::ZipError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

/// Export a native or historical project as a standard ZIP. Projects' hidden
/// metadata and signing identities are never included in the archive.
pub fn export_project_zip(
    store: &ProjectStore,
    project_id: &str,
    output: &Path,
) -> io::Result<usize> {
    let list = store.shareable_files(project_id)?;
    if list.len() > MAX_FILES {
        return Err(invalid("too many files to export"));
    }
    let parent = output
        .parent()
        .ok_or_else(|| invalid("export output has no parent"))?;
    fs::create_dir_all(parent)?;
    let temporary = output.with_extension(format!("apkforge-{}.part", std::process::id()));
    let file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let result = (|| -> io::Result<usize> {
        let mut writer = ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut total = 0u64;
        let mut count = 0usize;
        for project_file in list {
            check_public_path(&project_file.path)?;
            let data = store.read_binary_bounded(project_id, &project_file.path, MAX_FILE)?;
            total = total
                .checked_add(data.len() as u64)
                .ok_or_else(|| invalid("export total overflow"))?;
            if total > MAX_UNPACKED {
                return Err(invalid("project exceeds 6 MiB export cap"));
            }
            writer
                .start_file(&project_file.path, options)
                .map_err(zip_err)?;
            writer.write_all(&data)?;
            count += 1;
        }
        let file = writer.finish().map_err(zip_err)?;
        file.sync_all()?;
        if fs::metadata(&temporary)?.len() > MAX_ZIP_BYTES {
            return Err(invalid("ZIP output too large"));
        }
        fs::rename(&temporary, output)?;
        Ok(count)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Import an HTML ZIP (also used to restore historical HTML snapshots).
pub fn import_html_zip(
    store: &ProjectStore,
    archive: &Path,
    project_name: &str,
) -> io::Result<ProjectInfo> {
    import_zip(store, archive, project_name, true)
}

/// Import a bounded source ZIP into a fresh workspace without running code.
/// Accept either a root project or the single directory added by GitHub.
pub fn import_source_zip(
    store: &ProjectStore,
    archive: &Path,
    project_name: &str,
) -> io::Result<ProjectInfo> {
    import_zip(store, archive, project_name, false)
}

fn import_zip(
    store: &ProjectStore,
    archive: &Path,
    project_name: &str,
    html_only: bool,
) -> io::Result<ProjectInfo> {
    check_name(project_name)?;
    let meta = fs::symlink_metadata(archive)?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_ZIP_BYTES {
        return Err(invalid("ZIP is not a regular bounded file"));
    }
    let mut zip = ZipArchive::new(File::open(archive)?).map_err(zip_err)?;
    if zip.len() > MAX_FILES + 30 {
        return Err(invalid("ZIP contains too many entries"));
    }
    let mut contents = Vec::new();
    let mut paths = HashSet::new();
    let mut total = 0u64;
    for i in 0..zip.len() {
        let mut item = zip.by_index(i).map_err(zip_err)?;
        let name = item.name().map_err(zip_err)?.into_owned();
        if let Some(dir) = name.strip_suffix('/') {
            safe_relative(dir)?;
            if let Some(mode) = item.unix_mode() {
                if !matches!(mode & 0o170000, 0 | 0o040000) {
                    return Err(invalid("ZIP invalid directory"));
                }
            }
            continue;
        }
        let path = safe_relative(&name)?;
        check_public_path(&name)?;
        // Reject Unix symlinks and non-regular special nodes.
        if let Some(mode) = item.unix_mode() {
            let kind = mode & 0o170000;
            if kind != 0 && kind != 0o100000 {
                return Err(invalid("ZIP special node or symlink is forbidden"));
            }
        }
        if !paths.insert(path.clone()) {
            return Err(invalid("duplicate ZIP filename"));
        }
        if paths.len() > MAX_FILES {
            return Err(invalid("too many project source files"));
        }
        if item.size() > MAX_FILE {
            return Err(invalid("ZIP file too large"));
        }
        let mut bytes = Vec::new();
        (&mut item).take(MAX_FILE + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE {
            return Err(invalid("ZIP expansion limit reached"));
        }
        total = total
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| invalid("ZIP expanded size overflow"))?;
        if total > MAX_UNPACKED {
            return Err(invalid("ZIP expanded workspace too large"));
        }
        contents.push((name, bytes));
    }
    if !html_only
        && !paths.contains(Path::new("Cargo.toml"))
        && !paths.contains(Path::new("index.html"))
    {
        if let Some((prefix, _)) = contents.first().and_then(|(path, _)| path.split_once('/')) {
            let folder = format!("{prefix}/");
            if contents.iter().all(|(path, _)| path.starts_with(&folder)) {
                paths.clear();
                for (path, _) in &mut contents {
                    path.drain(..folder.len());
                    check_public_path(path)?;
                    paths.insert(safe_relative(path)?);
                }
            }
        }
    }
    let project_kind = if !html_only && paths.contains(Path::new("Cargo.toml")) {
        ProjectKind::Rust
    } else if paths.contains(Path::new("index.html")) {
        ProjectKind::Html
    } else {
        return Err(invalid(if html_only {
            "HTML project ZIP needs root index.html"
        } else {
            "Нужен Cargo.toml или index.html в корне ZIP или в одной общей папке"
        }));
    };
    let new = store.create_project(project_name, project_kind, false)?;
    let result = (|| -> io::Result<()> {
        for (path, data) in &contents {
            store.write_binary_bounded(&new.id, path, data)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let root = store.root.join("projects").join(&new.id);
        // Remove only the just-created unique directory on failure.
        let _ = fs::remove_dir_all(&root);
        return Err(error);
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    fn setup() -> (ProjectStore, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "apkforge-zip-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        (ProjectStore::open(root.join("apkforge")).unwrap(), root)
    }

    #[test]
    fn github_archive_is_unwrapped_once_and_revalidated() {
        let (s, root) = setup();
        for (i, extra) in [
            "css/test.css",
            ".apkforge-name",
            "../test",
            "js//broken.js",
            "dir/.git/config",
        ]
        .iter()
        .enumerate()
        {
            let zip = root.join(format!("src{i}.zip"));
            let mut w = ZipWriter::new(File::create(&zip).unwrap());
            let opts = SimpleFileOptions::default();
            w.add_directory("my-project-main/", opts).unwrap();
            w.start_file("my-project-main/index.html", opts).unwrap();
            w.write_all(b"ok").unwrap();
            w.start_file(format!("my-project-main/{extra}"), opts)
                .unwrap();
            w.write_all(b"style").unwrap();
            w.finish().unwrap();
            let imported = import_source_zip(&s, &zip, "Import");
            if i == 0 {
                let id = imported.unwrap().id;
                assert_eq!(s.read_text(&id, "index.html").unwrap(), "ok");
                assert_eq!(s.read_text(&id, extra).unwrap(), "style");
            } else {
                assert!(imported.is_err(), "{extra}");
            }
        }
    }

    #[test]
    fn export_import_binary_project_roundtrip() {
        let (store, root) = setup();
        let project = store.create("Исходный", ProjectKind::Html).unwrap();
        store
            .write_text(&project.id, "index.html", "<!doctype html>Русский")
            .unwrap();
        store
            .write_binary_bounded(&project.id, "assets/logo.png", &[0, 1, 255, 0])
            .unwrap();
        let zip = root.join("project.zip");
        assert_eq!(export_project_zip(&store, &project.id, &zip).unwrap(), 2);
        let imported = import_html_zip(&store, &zip, "Импортированный").unwrap();
        assert_ne!(project.id, imported.id);
        assert_eq!(
            store.read_text(&imported.id, "index.html").unwrap(),
            "<!doctype html>Русский"
        );
        assert_eq!(
            store
                .read_binary_bounded(&imported.id, "assets/logo.png", 100)
                .unwrap(),
            [0, 1, 255, 0]
        );
        assert!(
            !store
                .project_files(&imported.id)
                .unwrap()
                .iter()
                .any(|file| file.path.starts_with(".apkforge-"))
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn rust_zip_import_uses_original_sources_without_scaffolding() {
        let (store, root) = setup();
        let zip = root.join("rust.zip");
        let mut w = ZipWriter::new(File::create(&zip).unwrap());
        let opts = SimpleFileOptions::default();
        w.start_file("Cargo.toml", opts).unwrap();
        w.write_all(b"[lib]\npath = \"custom/mod.rs\"").unwrap();
        w.start_file("custom/mod.rs", opts).unwrap();
        w.write_all(b"pub fn fixture() {}").unwrap();
        w.finish().unwrap();
        let project = import_source_zip(&store, &zip, "Rust").unwrap();
        assert_eq!(project.kind, ProjectKind::Rust);
        assert_eq!(
            store.read_text(&project.id, "custom/mod.rs").unwrap(),
            "pub fn fixture() {}"
        );
        assert!(store.read_text(&project.id, "src/main.rs").is_err());
        assert!(import_html_zip(&store, &zip, "not-html").is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn zip_with_path_escape_or_missing_index_is_rejected() {
        let (store, root) = setup();
        let zip = root.join("evil.zip");
        {
            let mut w = ZipWriter::new(File::create(&zip).unwrap());
            w.start_file("../escape", SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"NO").unwrap();
            w.finish().unwrap();
        }
        assert!(import_html_zip(&store, &zip, "bad").is_err());
        assert_eq!(store.list().unwrap().len(), 0);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn importing_zip_does_not_overwrite_legacy_projects() {
        let (store, root) = setup();
        let old = store.create("Original", ProjectKind::Html).unwrap();
        store.write_text(&old.id, "index.html", "old").unwrap();
        let zip = root.join("copy.zip");
        export_project_zip(&store, &old.id, &zip).unwrap();
        let copied = import_html_zip(&store, &zip, "copy").unwrap();
        store
            .write_text(&copied.id, "index.html", "updated")
            .unwrap();
        assert_eq!(store.read_text(&old.id, "index.html").unwrap(), "old");
        fs::remove_dir_all(root).unwrap();
    }
}
