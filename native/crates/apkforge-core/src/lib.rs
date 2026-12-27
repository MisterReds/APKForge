//! Offline-first project workspace shared by Android and host-side tests.
//!
//! The root should be an app-private directory. This module validates relative
//! paths and refuses symlinks. Old APKForge projects can be opened read-only.
//! This does not claim protection against a hostile
//! concurrent process that can mutate the same directory (TOCTOU).

mod chat;
mod checks;
mod diff;
mod editing;
mod move_file;
mod review;
pub use checks::ProjectReport;
pub use diff::{ChangeKind, FileDiff};
pub use editing::{Draft, FileChange, content_hash, private_path};
pub use move_file::move_new;
pub use review::Review;
mod history;
pub use chat::NativeChatMessage;
mod migrate;
mod rust_plan;
pub use rust_plan::LocalCrate;
pub mod zip_project;
pub use history::NativeSnapshot;
pub use migrate::ProjectFile;

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectKind {
    Html,
    Rust,
}

impl ProjectKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Rust => "rust",
        }
    }

    fn parse(value: &str) -> io::Result<Self> {
        match value.trim() {
            "html" => Ok(Self::Html),
            "rust" => Ok(Self::Rust),
            _ => Err(invalid("unknown project kind")),
        }
    }

    pub const fn starter_file(self) -> &'static str {
        match self {
            Self::Html => "index.html",
            Self::Rust => "src/main.rs",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    pub kind: ProjectKind,
    pub legacy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyRevision {
    pub id: String,
    pub label: String,
    pub timestamp: u64,
    pub files: u64,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyChatMessage {
    pub role: String,
    pub text: String,
    pub when: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyChatView {
    pub messages: Vec<LegacyChatMessage>,
    pub updated: u64,
    pub can_continue: bool,
}

#[derive(Debug, Clone)]
pub struct ProjectStore {
    root: PathBuf,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn check_name(name: &str) -> io::Result<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 80 || trimmed.chars().any(char::is_control) {
        return Err(invalid("project name must be 1-80 printable characters"));
    }
    Ok(trimmed)
}

fn check_id(id: &str) -> io::Result<()> {
    if !id.starts_with("p-")
        || id.len() < 4
        || id.len() > 80
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(invalid("invalid project id"));
    }
    Ok(())
}

fn valid_legacy_id(id: &str) -> bool {
    id.len() >= 3
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn safe_relative(path: &str) -> io::Result<PathBuf> {
    if path.is_empty()
        || path.len() > 512
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path.split('/').count() > 10
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.len() > 255)
    {
        return Err(invalid("invalid relative file path"));
    }
    let result = Path::new(path);
    if result
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(invalid("absolute or traversal path is forbidden"));
    }
    if !matches!(result.components().next(), Some(Component::Normal(_))) {
        return Err(invalid("empty relative path"));
    }
    Ok(result.to_owned())
}

fn check_public_path(path: &str) -> io::Result<()> {
    let rel = safe_relative(path)?;
    if path
        .split('/')
        .any(|part| part == ".git" || part.starts_with(".apkforge-tmp-"))
    {
        return Err(invalid("reserved project path"));
    }
    if let Some(first) = rel.components().next() {
        let first = first.as_os_str().to_string_lossy();
        if first == ".snapshots" || first.starts_with(".apkforge-") || first.starts_with(".legacy-")
        {
            return Err(invalid("editing project internal metadata is forbidden"));
        }
    }
    Ok(())
}

fn check_no_symlinks(project_dir: &Path, relative: &Path) -> io::Result<()> {
    let mut cursor = project_dir.to_path_buf();
    for part in relative.components() {
        cursor.push(part.as_os_str());
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(invalid("symlinks are not allowed"));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    // Allocate the temporary file before installing cleanup: a failed
    // create_new must never unlink someone else's pre-existing file.
    let (tmp, mut file) = loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!(".apkforge-tmp-{}-{id}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    let result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn bounded_file(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(invalid("invalid file type or size"));
    }
    let mut contents = Vec::new();
    File::open(path)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut contents)?;
    if contents.len() as u64 > limit {
        return Err(invalid("file exceeds size limit"));
    }
    Ok(contents)
}

impl ProjectStore {
    /// Legacy app-private catalog: <files>/apkforge-projects/projects.json.
    /// Never modify this catalog or its project workspaces from the new editor.
    fn legacy_projects(&self) -> io::Result<Vec<ProjectInfo>> {
        let Some(parent) = self.root.parent() else {
            return Ok(Vec::new());
        };
        let folder = parent.join("apkforge-projects");
        let index = folder.join("projects.json");
        let metadata = match fs::symlink_metadata(&folder) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(invalid("legacy project folder is invalid"));
        }
        let index_meta = match fs::symlink_metadata(&index) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        if index_meta.file_type().is_symlink()
            || !index_meta.is_file()
            || index_meta.len() > MAX_TEXT_BYTES
        {
            return Err(invalid("legacy project index is invalid or too large"));
        }
        let index: serde_json::Value = serde_json::from_reader(File::open(index)?)?;
        let mut projects = Vec::new();
        let entries = index
            .get("projects")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| invalid("invalid legacy projects.json structure"))?;
        if entries.len() > 1000 {
            return Err(invalid("too many legacy projects"));
        }
        for entry in entries {
            let (Some(id), Some(name)) = (
                entry.get("id").and_then(serde_json::Value::as_str),
                entry.get("name").and_then(serde_json::Value::as_str),
            ) else {
                continue;
            };
            if !valid_legacy_id(id) || check_name(name).is_err() {
                continue;
            }
            projects.push(ProjectInfo {
                id: id.to_owned(),
                name: name.trim().to_owned(),
                kind: ProjectKind::Html,
                legacy: true,
            });
        }
        Ok(projects)
    }

    fn existing_legacy_project_dir(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_legacy_id(id) {
            return Err(invalid("invalid legacy project id"));
        }
        // Prevent reading arbitrary private directories that aren't in projects.json.
        if !self.legacy_projects()?.iter().any(|entry| entry.id == id) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "legacy project not indexed",
            ));
        }
        let dir = self
            .root
            .parent()
            .ok_or_else(|| invalid("invalid root"))?
            .join("apkforge-projects")
            .join(id);
        let meta = fs::symlink_metadata(&dir)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(invalid("legacy project directory is invalid"));
        }
        Ok(dir)
    }

    /// Enumerate previous snapshots without touching any history ZIP or project data.
    /// This is deliberately not a substitute for v1.8.0's restore/diff operations.
    pub fn legacy_versions(&self, id: &str) -> io::Result<Vec<LegacyRevision>> {
        let _ = self.existing_legacy_project_dir(id)?;
        let folder = self
            .root
            .parent()
            .ok_or_else(|| invalid("invalid root"))?
            .join("apkforge-projects");
        let index = folder.join("projects.json");
        let json: serde_json::Value = serde_json::from_reader(File::open(index)?)?;
        let projects = json
            .get("projects")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| invalid("invalid legacy project index"))?;
        let project = projects
            .iter()
            .find(|v| v.get("id").and_then(serde_json::Value::as_str) == Some(id))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "project not found"))?;
        let versions = project
            .get("versions")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| invalid("legacy revision list invalid"))?;
        if versions.len() > 35 {
            return Err(invalid("unexpected number of legacy revisions"));
        }
        let mut results = Vec::new();
        for value in versions {
            let (Some(revision_id), Some(label), Some(sha256)) = (
                value.get("id").and_then(serde_json::Value::as_str),
                value.get("label").and_then(serde_json::Value::as_str),
                value.get("sha256").and_then(serde_json::Value::as_str),
            ) else {
                return Err(invalid("malformed legacy revision"));
            };
            if !revision_id.starts_with('v')
                || !revision_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || revision_id.len() > 80
                || check_name(label).is_err()
                || sha256.len() != 64
                || !sha256.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(invalid("invalid legacy revision metadata"));
            }
            results.push(LegacyRevision {
                id: revision_id.to_owned(),
                label: label.to_owned(),
                timestamp: value
                    .get("timestamp")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or_else(|| invalid("missing revision timestamp"))?,
                files: value
                    .get("files")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or_else(|| invalid("missing revision file count"))?,
                bytes: value
                    .get("bytes")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or_else(|| invalid("missing revision size"))?,
                sha256: sha256.to_owned(),
            });
        }
        Ok(results)
    }

    /// Read historical per-project chat in memory, never sending or rewriting it.
    /// Provider must be one of the fixed names used by legacy AgentChatStore.
    pub fn legacy_chat(&self, id: &str, provider: &str) -> io::Result<Option<LegacyChatView>> {
        if provider != "chatgpt" && provider != "qwen" {
            return Err(invalid("unsupported legacy chat provider"));
        }
        let dir = self.existing_legacy_project_dir(id)?;
        let file = dir.join(format!("chat-{provider}.json"));
        let meta = match fs::symlink_metadata(&file) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        const MAX_CHAT_BYTES: u64 = 700 * 1024;
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_CHAT_BYTES {
            return Err(invalid("invalid legacy chat file"));
        }
        let mut bytes = Vec::new();
        File::open(&file)?
            .take(MAX_CHAT_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_CHAT_BYTES {
            return Err(invalid("oversized legacy chat"));
        }
        let data: serde_json::Value = serde_json::from_slice(&bytes)?;
        let messages = data
            .get("messages")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| invalid("malformed legacy chat messages"))?;
        let history = data
            .get("apiHistory")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| invalid("malformed legacy chat history"))?;
        let mut results = Vec::new();
        for item in messages.iter().skip(messages.len().saturating_sub(85)) {
            let role = item
                .get("role")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| invalid("invalid chat role"))?;
            if !matches!(role, "user" | "assistant" | "tool" | "error" | "system") {
                return Err(invalid("unknown chat role"));
            }
            let text = item
                .get("text")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| invalid("invalid chat body"))?;
            if text.chars().count() > 12000 {
                return Err(invalid("legacy chat message too long"));
            }
            results.push(LegacyChatMessage {
                role: role.to_string(),
                text: text.to_string(),
                when: item
                    .get("when")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
            });
        }
        Ok(Some(LegacyChatView {
            messages: results,
            updated: data
                .get("updated")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            can_continue: !history.is_empty(),
        }))
    }

    /// Private workspace location, used only for deriving a sibling
    /// app-private Debian runtime directory by the Android shell.
    pub fn workspace_root(&self) -> &Path {
        &self.root
    }

    pub fn open(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root)?;
        if !fs::symlink_metadata(&root)?.is_dir() {
            return Err(invalid("invalid workspace root"));
        }
        fs::create_dir_all(root.join("projects"))?;
        if !fs::symlink_metadata(root.join("projects"))?.is_dir() {
            return Err(invalid("invalid projects directory"));
        }
        Ok(Self { root })
    }

    pub fn list(&self) -> io::Result<Vec<ProjectInfo>> {
        let mut projects = Vec::new();
        for item in fs::read_dir(self.root.join("projects"))? {
            let entry = item?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let Some(id) = entry.file_name().into_string().ok() else {
                continue;
            };
            if check_id(&id).is_err() {
                continue;
            }
            if let Ok(info) = self.get(&id) {
                projects.push(info);
            }
        }
        projects.extend(self.legacy_projects()?);
        projects.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        Ok(projects)
    }

    pub fn get(&self, id: &str) -> io::Result<ProjectInfo> {
        if check_id(id).is_err() {
            return self
                .legacy_projects()?
                .into_iter()
                .find(|p| p.id == id)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "legacy project not found")
                });
        }
        let dir = self.root.join("projects").join(id);
        if fs::symlink_metadata(&dir)?.file_type().is_symlink() {
            return Err(invalid("project directory symlink is forbidden"));
        }
        let name = String::from_utf8(bounded_file(&dir.join(".apkforge-name"), 512)?)
            .map_err(|_| invalid("invalid project name"))?;
        let kind = String::from_utf8(bounded_file(&dir.join(".apkforge-kind"), 32)?)
            .map_err(|_| invalid("invalid project kind"))?;
        Ok(ProjectInfo {
            id: id.to_string(),
            name: check_name(&name)?.to_string(),
            kind: ProjectKind::parse(&kind)?,
            legacy: false,
        })
    }

    pub fn create(&self, name: &str, kind: ProjectKind) -> io::Result<ProjectInfo> {
        self.create_project(name, kind, true)
    }

    /// Empty destination for an already validated restore in a staging store.
    pub fn create_empty(&self, name: &str, kind: ProjectKind) -> io::Result<ProjectInfo> {
        self.create_project(name, kind, false)
    }

    fn create_project(
        &self,
        name: &str,
        kind: ProjectKind,
        scaffold: bool,
    ) -> io::Result<ProjectInfo> {
        let name = check_name(name)?.to_owned();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        for attempt in 0..8u8 {
            let id = format!("p-{now:x}-{:x}-{attempt:x}", std::process::id());
            let dir = self.root.join("projects").join(&id);
            match fs::create_dir(&dir) {
                Ok(()) => {
                    let setup = (|| -> io::Result<()> {
                        fs::write(dir.join(".apkforge-name"), &name)?;
                        fs::write(dir.join(".apkforge-kind"), kind.as_str())?;
                        if !scaffold {
                            return Ok(());
                        }
                        match kind {
                            ProjectKind::Html => fs::write(
                                dir.join("index.html"),
                                include_str!("html_starter.html").replace(
                                    "Новый проект",
                                    &name
                                        .replace('&', "&amp;")
                                        .replace('<', "&lt;")
                                        .replace('>', "&gt;"),
                                ),
                            )?,
                            ProjectKind::Rust => {
                                fs::create_dir(dir.join("src"))?;
                                fs::write(
                                    dir.join("src/main.rs"),
                                    include_str!("rust_starter.rs.txt"),
                                )?;
                                fs::write(
                                    dir.join("src/android.rs"),
                                    include_str!("rust_android.rs.txt"),
                                )?;
                                fs::write(
                                    dir.join("Cargo.toml"),
                                    String::from(
                                        "[package]\nname = \"apkforge_project\"\nversion = \"0.1.0\"\nedition = \"2024\"\nautobins = false\n\n[lib]\nname = \"forge_project\"\npath = \"src/main.rs\"\ncrate-type = [\"cdylib\"]\n",
                                    ),
                                )?;
                            }
                        }
                        Ok(())
                    })();
                    if let Err(error) = setup {
                        let _ = fs::remove_dir_all(&dir);
                        return Err(error);
                    }
                    return Ok(ProjectInfo {
                        id,
                        name,
                        kind,
                        legacy: false,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot allocate project id",
        ))
    }

    fn checked_path(&self, project_id: &str, relative: &str) -> io::Result<PathBuf> {
        if check_id(project_id).is_err() {
            if !valid_legacy_id(project_id) {
                return Err(invalid("invalid project id"));
            }
            // The ID must be listed in the immutable legacy index, not just present on disk.
            if self.get(project_id)?.legacy {
                let folder = self
                    .root
                    .parent()
                    .ok_or_else(|| invalid("invalid app root"))?
                    .join("apkforge-projects");
                let project_dir = folder.join(project_id);
                if fs::symlink_metadata(&project_dir)?.file_type().is_symlink() {
                    return Err(invalid("legacy project symlink forbidden"));
                }
                let workspace = project_dir.join("workspace");
                if fs::symlink_metadata(&workspace)?.file_type().is_symlink() {
                    return Err(invalid("legacy workspace symlink forbidden"));
                }
                let rel = safe_relative(relative)?;
                check_no_symlinks(&workspace, &rel)?;
                return Ok(workspace.join(rel));
            }
        }
        check_id(project_id)?;
        let dir = self.root.join("projects").join(project_id);
        if fs::symlink_metadata(&dir)?.file_type().is_symlink() {
            return Err(invalid("project symlink forbidden"));
        }
        let rel = safe_relative(relative)?;
        check_no_symlinks(&dir, &rel)?;
        Ok(dir.join(rel))
    }

    /// Read binary source safely without interpreting PNG/WASM/font data as UTF-8.
    /// The cap is independently enforced against metadata and bytes read.
    pub fn read_binary_bounded(
        &self,
        project_id: &str,
        relative: &str,
        limit: u64,
    ) -> io::Result<Vec<u8>> {
        check_public_path(relative)?;
        let path = self.checked_path(project_id, relative)?;
        bounded_file(&path, limit)
    }

    pub fn read_text(&self, project_id: &str, relative: &str) -> io::Result<String> {
        let data = self.read_binary_bounded(project_id, relative, MAX_TEXT_BYTES)?;
        if data.contains(&0) {
            return Err(invalid("Бинарный файл нельзя открыть как текст"));
        }
        String::from_utf8(data)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Файл не в кодировке UTF-8"))
    }

    /// Match the historical AgentWorkspace quotas, including replacement size.
    /// Refuse an unsafe edit before it can make project enumeration fail.
    fn check_workspace_quota(
        &self,
        project_id: &str,
        relative: &str,
        new_size: u64,
    ) -> io::Result<()> {
        const MAX_PROJECT_FILES: usize = 150;
        const MAX_PROJECT_BYTES: u64 = 6 * 1024 * 1024;
        const MAX_FILE_BYTES: u64 = 512 * 1024;
        if new_size > MAX_FILE_BYTES {
            return Err(invalid("workspace file exceeds 512 KiB"));
        }
        let files = self.project_files(project_id)?;
        let previous = files
            .iter()
            .find(|f| f.path == relative)
            .map_or(0, |f| f.bytes);
        if previous == 0
            && files.len() >= MAX_PROJECT_FILES
            && !files.iter().any(|f| f.path == relative)
        {
            return Err(invalid("workspace has too many files"));
        }
        let current: u64 = files
            .iter()
            .try_fold(0u64, |sum, file| sum.checked_add(file.bytes))
            .ok_or_else(|| invalid("workspace size overflow"))?;
        let next = current
            .checked_sub(previous)
            .and_then(|size| size.checked_add(new_size))
            .ok_or_else(|| invalid("workspace size overflow"))?;
        if next > MAX_PROJECT_BYTES {
            return Err(invalid("workspace exceeds 6 MiB"));
        }
        Ok(())
    }

    /// Store a binary project file (PNG/WASM/font) with the same path safety
    /// guarantees as the editor and a conservative single-file limit.
    pub fn write_binary_bounded(
        &self,
        project_id: &str,
        relative: &str,
        contents: &[u8],
    ) -> io::Result<()> {
        if self.get(project_id)?.legacy {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "historical project is read-only",
            ));
        }
        check_public_path(relative)?;
        self.check_workspace_quota(project_id, relative, contents.len() as u64)?;
        if contents.len() as u64 > 512 * 1024 {
            return Err(invalid("binary file is too large"));
        }
        let path = self.checked_path(project_id, relative)?;
        fs::create_dir_all(path.parent().ok_or_else(|| invalid("parent missing"))?)?;
        // Re-validate after creating nested directories to reject symlinks.
        let checked = self.checked_path(project_id, relative)?;
        atomic_write(&checked, contents)
    }

    pub fn write_text(&self, project_id: &str, relative: &str, content: &str) -> io::Result<()> {
        if check_id(project_id).is_err() && valid_legacy_id(project_id) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Legacy project is read-only until a verified migration is available",
            ));
        }
        self.write_binary_bounded(project_id, relative, content.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    pub(super) fn store() -> ProjectStore {
        let unique = format!(
            "apkforge-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or(Duration::ZERO)
                .as_nanos()
        );
        ProjectStore::open(std::env::temp_dir().join(unique).join("apkforge")).unwrap()
    }

    #[test]
    fn html_title_is_text_even_for_markup_names() {
        let s = store();
        let p = s
            .create("День & <script>7</script>", ProjectKind::Html)
            .unwrap();
        let html = s.read_text(&p.id, "index.html").unwrap();
        let escaped = "День &amp; &lt;script&gt;7&lt;/script&gt;";
        assert!(html.contains(&format!("<title>{escaped}</title>")));
        assert!(html.contains(&format!("<h1>{escaped}</h1>")));
        assert!(!html.contains("<script>7</script>"));
    }

    #[test]
    fn html_project_round_trip() {
        let s = store();
        let p = s.create("Мой проект", ProjectKind::Html).unwrap();
        assert_eq!(s.list().unwrap(), vec![p.clone()]);
        assert!(
            s.read_text(&p.id, "index.html")
                .unwrap()
                .contains("<h1>Мой проект</h1>")
        );
        s.write_text(&p.id, "index.html", "<h1>Saved</h1>").unwrap();
        assert_eq!(s.read_text(&p.id, "index.html").unwrap(), "<h1>Saved</h1>");
    }

    #[test]
    fn rust_template_created() {
        let s = store();
        let p = s.create("Project", ProjectKind::Rust).unwrap();
        assert!(
            s.read_text(&p.id, "src/main.rs")
                .unwrap()
                .contains("ANativeActivity_onCreate")
        );
    }

    #[test]
    fn rejects_malformed_names_and_paths() {
        let s = store();
        assert!(s.create("   ", ProjectKind::Html).is_err());
        assert!(s.create("new\nline", ProjectKind::Html).is_err());
        let p = s.create("safe", ProjectKind::Html).unwrap();
        for relative in ["../other", "/etc/passwd", "./index.html", "a/../b", ""] {
            assert!(
                s.read_text(&p.id, relative).is_err(),
                "unsafe path {relative}"
            );
            assert!(
                s.write_text(&p.id, relative, "x").is_err(),
                "unsafe path {relative}"
            );
        }
        assert!(s.get("../../etc").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape() {
        use std::os::unix::fs::symlink;
        let s = store();
        let p = s.create("safe", ProjectKind::Html).unwrap();
        let dir = s.root.join("projects").join(&p.id);
        symlink("/etc", dir.join("external")).unwrap();
        assert!(s.read_text(&p.id, "external/passwd").is_err());
        assert!(s.write_text(&p.id, "external/a", "x").is_err());
    }

    #[test]
    fn reads_legacy_projects_without_modifying_existing_files() {
        let store = store();
        let app_files = store.root.parent().unwrap();
        let base = app_files.join("apkforge-projects");
        fs::create_dir_all(base.join("a23e987a-040b-49ac-be4a-11fa11223344/workspace")).unwrap();
        let json = r#"{"active":"a23e987a-040b-49ac-be4a-11fa11223344","projects":[{"id":"a23e987a-040b-49ac-be4a-11fa11223344","name":"Мой старый проект","versions":[]}]}"#;
        fs::write(base.join("projects.json"), json).unwrap();
        let file = base.join("a23e987a-040b-49ac-be4a-11fa11223344/workspace/index.html");
        fs::write(&file, "<h1>Existing work</h1>").unwrap();
        let projects = store.list().unwrap();
        let project = projects.into_iter().find(|p| p.legacy).unwrap();
        assert_eq!(project.name, "Мой старый проект");
        assert!(
            store
                .read_text(&project.id, "index.html")
                .unwrap()
                .contains("Existing")
        );
        assert_eq!(
            store
                .write_text(&project.id, "index.html", "not allowed")
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "<h1>Existing work</h1>");
        assert_eq!(
            fs::read_to_string(base.join("projects.json")).unwrap(),
            json
        );
    }

    #[test]
    fn legacy_snapshots_and_chats_read_only() {
        let store = store();
        let base = store.root.parent().unwrap().join("apkforge-projects");
        let id = "ad2e987a-040b-49ac-be4a-11fa11223344";
        let dir = base.join(id);
        fs::create_dir_all(&dir).unwrap();
        let hash = "a".repeat(64);
        let index = format!(
            r#"{{"active":"{id}","projects":[{{"id":"{id}","name":"Old project","versions":[{{"id":"v1-123","label":"Before update","timestamp":123,"files":1,"bytes":54,"sha256":"{hash}"}}]}}]}}"#
        );
        fs::write(base.join("projects.json"), &index).unwrap();
        let chat = r#"{"messages":[{"role":"user","text":"Моя история","when":100},{"role":"assistant","text":"Отвечаю","when":102}],"apiHistory":[{"role":"assistant"}],"updated":104}"#;
        fs::write(dir.join("chat-chatgpt.json"), chat).unwrap();
        let revisions = store.legacy_versions(id).unwrap();
        assert_eq!(revisions.len(), 1);
        assert_eq!(revisions[0].label, "Before update");
        let history = store.legacy_chat(id, "chatgpt").unwrap().unwrap();
        assert!(history.can_continue);
        assert_eq!(history.messages[0].text, "Моя история");
        assert!(store.legacy_chat(id, "qwen").unwrap().is_none());
        assert_eq!(
            fs::read_to_string(dir.join("chat-chatgpt.json")).unwrap(),
            chat
        );
        assert_eq!(
            fs::read_to_string(base.join("projects.json")).unwrap(),
            index
        );
    }

    #[test]
    fn legacy_chat_rejects_symlinks_and_unknown_providers() {
        let store = store();
        let base = store.root.parent().unwrap().join("apkforge-projects");
        let id = "bd2e987a-040b-49ac-be4a-11fa11223344";
        let dir = base.join(id);
        fs::create_dir_all(&dir).unwrap();
        let index = format!(r#"{{"projects":[{{"id":"{id}","name":"Old","versions":[]}}]}}"#);
        fs::write(base.join("projects.json"), index).unwrap();
        assert!(store.legacy_chat(id, "../chatgpt").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("/etc/passwd", dir.join("chat-chatgpt.json")).unwrap();
            assert!(store.legacy_chat(id, "chatgpt").is_err());
        }
    }

    #[test]
    fn blocks_legacy_path_escape() {
        let store = store();
        assert!(store.read_text("../../../etc", "passwd").is_err());
        assert!(store.write_text("../../../etc", "passwd", "x").is_err());
    }

    #[test]
    fn writes_new_nested_file() {
        let s = store();
        let p = s.create("safe", ProjectKind::Html).unwrap();
        s.write_text(&p.id, "data/sub/file.txt", "abc").unwrap();
        assert_eq!(s.read_text(&p.id, "data/sub/file.txt").unwrap(), "abc");
    }
}
