//! App-private, Rust-owned per-project chat history.
//! Never overwrites or converts legacy chat files.
use super::{ProjectStore, atomic_write, check_id, invalid};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_HISTORY_BYTES: u64 = 700 * 1024;
const MAX_MESSAGES: usize = 85;
const MAX_MESSAGE_CHARS: usize = 12_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeChatMessage {
    pub role: String,
    pub text: String,
    pub when: u64,
}
fn validate_provider(provider: &str) -> io::Result<()> {
    if !matches!(provider, "qwen" | "chatgpt") {
        return Err(invalid("unsupported native chat provider"));
    }
    Ok(())
}
fn chat_path(store: &ProjectStore, id: &str, provider: &str) -> io::Result<std::path::PathBuf> {
    validate_provider(provider)?;
    check_id(id)?;
    if store.get(id)?.legacy {
        return Err(invalid("historical chat cannot be modified"));
    }
    Ok(store
        .root
        .join("projects")
        .join(id)
        .join(format!(".apkforge-chat-{provider}.json")))
}

impl ProjectStore {
    pub fn native_chat(&self, id: &str, provider: &str) -> io::Result<Vec<NativeChatMessage>> {
        let path = chat_path(self, id, provider)?;
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_HISTORY_BYTES {
            return Err(invalid("native chat history is invalid or oversized"));
        }
        let content = fs::read(&path)?;
        if content.len() as u64 > MAX_HISTORY_BYTES {
            return Err(invalid("native chat history exceeds limit"));
        }
        let data: Value = serde_json::from_slice(&content)?;
        let records = data
            .get("messages")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("malformed native chat history"))?;
        if records.len() > MAX_MESSAGES {
            return Err(invalid("too many native chat messages"));
        }
        let mut result = Vec::new();
        for item in records {
            let role = item
                .get("role")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("native chat role missing"))?;
            if !matches!(role, "user" | "assistant" | "error") {
                return Err(invalid("invalid native chat role"));
            }
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("native chat text missing"))?;
            if text.chars().count() > MAX_MESSAGE_CHARS {
                return Err(invalid("native chat message too long"));
            }
            let when = item
                .get("when")
                .and_then(Value::as_u64)
                .ok_or_else(|| invalid("native chat timestamp missing"))?;
            result.push(NativeChatMessage {
                role: role.to_owned(),
                text: text.to_owned(),
                when,
            });
        }
        Ok(result)
    }
    pub fn append_native_chat(
        &self,
        id: &str,
        provider: &str,
        role: &str,
        text: &str,
    ) -> io::Result<()> {
        self.append_messages(id, provider, &[(role, text)])
    }
    pub fn append_native_turn(
        &self,
        id: &str,
        provider: &str,
        question: &str,
        answer: &str,
    ) -> io::Result<()> {
        self.append_messages(id, provider, &[("user", question), ("assistant", answer)])
    }
    pub fn clear_native_chat(&self, id: &str, provider: &str) -> io::Result<()> {
        let path = chat_path(self, id, provider)?;
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => fs::remove_file(path),
            Ok(_) => Err(invalid("Invalid chat path")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
    fn append_messages(&self, id: &str, provider: &str, items: &[(&str, &str)]) -> io::Result<()> {
        let path = chat_path(self, id, provider)?;
        let mut messages = self.native_chat(id, provider)?;
        let when = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_millis() as u64;
        for &(role, text) in items {
            if !matches!(role, "user" | "assistant" | "error")
                || text.chars().count() > MAX_MESSAGE_CHARS
            {
                return Err(invalid("invalid chat message"));
            }
            messages.push(NativeChatMessage {
                role: role.into(),
                text: text.into(),
                when,
            });
        }
        // Rotate old records by both byte and count limits. Never discard
        // just the question of a pair when rolling over the local history.
        let entries: Vec<_> = messages
            .into_iter()
            .map(|m| {
                json!({
                    "role":m.role,"text":m.text,"when":m.when
                })
            })
            .collect();
        let mut start = entries.len().saturating_sub(MAX_MESSAGES);
        loop {
            if start > 0
                && entries[start]["role"] == "assistant"
                && entries[start - 1]["role"] == "user"
            {
                start += 1;
            }
            if start >= entries.len() {
                return Err(invalid("chat storage quota exceeded"));
            }
            let bytes = serde_json::to_vec(&json!({"messages":&entries[start..]}))?;
            if bytes.len() as u64 <= MAX_HISTORY_BYTES {
                return atomic_write(Path::new(&path), &bytes);
            }
            start += 1;
            if start >= entries.len() {
                return Err(invalid("chat storage quota exceeded"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ProjectKind;
    use super::*;
    #[test]
    fn native_chat_round_trip_and_legacy_is_not_modified() {
        let root = std::env::temp_dir().join(format!(
            "apkforge-chat-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = ProjectStore::open(root.join("private")).unwrap();
        let p = store.create("Test", ProjectKind::Html).unwrap();
        store
            .append_native_chat(&p.id, "qwen", "user", "Привет")
            .unwrap();
        store
            .append_native_chat(&p.id, "qwen", "assistant", "Файлы изменены")
            .unwrap();
        let history = store.native_chat(&p.id, "qwen").unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].text, "Привет");
        assert_eq!(history[1].role, "assistant");
        assert!(
            store
                .append_native_chat(&p.id, "qwen", "system", "bad")
                .is_err()
        );
        assert!(
            store
                .append_native_chat(&p.id, "other", "user", "bad")
                .is_err()
        );
        assert_eq!(store.native_chat(&p.id, "qwen").unwrap(), history);
        assert!(
            !store
                .project_files(&p.id)
                .unwrap()
                .iter()
                .any(|f| f.path.starts_with(".apkforge-chat"))
        );
        for i in 0..46 {
            store
                .append_native_turn(&p.id, "qwen", &format!("Question {i}"), "OK")
                .unwrap();
        }
        let messages = store.native_chat(&p.id, "qwen").unwrap();
        assert!(messages.len() <= 85);
        assert_eq!(messages.first().unwrap().role, "user");
        assert_eq!(messages.last().unwrap().text, "OK");
        store.clear_native_chat(&p.id, "qwen").unwrap();
        assert!(store.native_chat(&p.id, "qwen").unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
