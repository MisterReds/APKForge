//! Native Rust Qwen Bridge client using the original APKForge bridge protocol.
//!
//! Runs OFFICIAL Qwen Code CLI on the user's authorized Linux host through a
//! dedicated HTTPS reverse proxy; no API key or OAuth token copying. The
//! bridge itself is remote and NOT a security sandbox. User approves every
//! execution, and output is bounded, validated and snapshotted before import.
use apkforge_core::{ProjectKind, ProjectStore};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde_json::{Value, json};
use std::{collections::HashSet, error::Error, io, time::Duration};
use zeroize::Zeroizing;

const MAX_FILE: u64 = 512 * 1024;
const MAX_PROJECT: u64 = 6 * 1024 * 1024;
const MAX_ENTRIES: usize = 150;
const MAX_HTTP: u64 = 10 * 1024 * 1024;

fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Public endpoint must be HTTPS root. No fragment, query, credentials or
/// non-root path; URL parsing handles IPv6/IDNA and embedded delimiters.
pub fn validate_bridge_url(input: &str) -> Result<String, Box<dyn Error>> {
    let text = input.trim();
    let parsed = url::Url::parse(text)?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.path() != "/"
        || text.len() > 512
    {
        return Err(
            bad("Qwen Bridge requires an HTTPS root URL without credentials/query/path").into(),
        );
    }
    Ok(format!(
        "https://{}{}",
        parsed.host_str().unwrap(),
        parsed.port().map(|p| format!(":{p}")).unwrap_or_default()
    ))
}

fn safe_output_path(path: &str) -> Result<(), Box<dyn Error>> {
    if path.is_empty()
        || path.len() > 240
        || path.contains('\\')
        || path.contains(':')
        || path.starts_with('/')
        || path.contains('\0')
    {
        return Err(bad("unsafe Qwen filename").into());
    }
    let components: Vec<_> = path.split('/').collect();
    if components.len() > 9
        || components.iter().any(|p| {
            p.is_empty()
                || *p == "."
                || *p == ".."
                || p.starts_with('.')
                || matches!(*p, "private" | "secrets" | "node_modules")
        })
    {
        return Err(bad("Qwen changed unsafe file path").into());
    }
    Ok(())
}
#[derive(Clone, Debug)]
pub struct ChatSummary {
    pub role: String,
    pub content: String,
}
pub struct QwenBridge {
    base: String,
    bearer: Zeroizing<String>,
}
impl QwenBridge {
    pub fn new(url: &str, token: &str) -> Result<Self, Box<dyn Error>> {
        let base = validate_bridge_url(url)?;
        if !(16..=256).contains(&token.trim().len()) || token.chars().any(|c| c.is_control()) {
            return Err(bad("Qwen Bridge token must have 16–256 printable bytes").into());
        }
        Ok(Self {
            base,
            bearer: Zeroizing::new(token.trim().to_owned()),
        })
    }

    fn agent(&self) -> ureq::Agent {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(245)))
            .timeout_connect(Some(Duration::from_secs(12)))
            .max_redirects(0)
            .build()
            .into()
    }
    fn request(&self, path: &str, payload: Option<&Value>) -> Result<Value, Box<dyn Error>> {
        let agent = self.agent();
        let uri = format!("{}{}", self.base, path);
        let mut response = if let Some(value) = payload {
            agent
                .post(&uri)
                .header("Authorization", &format!("Bearer {}", self.bearer.as_str()))
                .header("Accept", "application/json")
                .send_json(value)?
        } else {
            agent
                .get(&uri)
                .header("Authorization", &format!("Bearer {}", self.bearer.as_str()))
                .header("Accept", "application/json")
                .call()?
        };
        // .with_config().limit is a hard read cap before JSON parsing.
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_HTTP)
            .read_to_vec()?;
        Ok(serde_json::from_slice(&body)?)
    }

    pub fn health(&self) -> Result<Value, Box<dyn Error>> {
        self.request("/health", None)
    }

    pub fn request_data(
        &self,
        store: &ProjectStore,
        project_id: &str,
        task: &str,
        recent: &[ChatSummary],
    ) -> Result<Value, Box<dyn Error>> {
        if task.trim().chars().count() < 3 || task.chars().count() > 10_000 {
            return Err(bad("Qwen task must be between 3 and 10,000 characters").into());
        }
        if store.get(project_id)?.legacy {
            return Err(bad("legacy project must be imported before running an agent").into());
        }
        if store.get(project_id)?.kind != ProjectKind::Html {
            return Err(bad("Qwen Bridge supports HTML projects only").into());
        }
        let files = store.shareable_files(project_id)?;
        if files.len() > MAX_ENTRIES {
            return Err(bad("too many project files").into());
        }
        let mut encoded = Vec::new();
        let mut total = 0u64;
        for file in files {
            safe_output_path(&file.path)?;
            if file.bytes > MAX_FILE {
                return Err(bad("file exceeds Qwen limit").into());
            }
            total = total
                .checked_add(file.bytes)
                .ok_or_else(|| bad("file sizes overflow"))?;
            if total > MAX_PROJECT {
                return Err(bad("workspace exceeds Qwen limit").into());
            }
            let data = store.read_binary_bounded(project_id, &file.path, MAX_FILE)?;
            encoded.push(json!({"path":file.path,"contentBase64":BASE64.encode(&data)}));
        }
        let mut chat = Vec::new();
        for item in recent.iter().rev().take(9).rev() {
            if !matches!(item.role.as_str(), "user" | "assistant") {
                continue;
            }
            chat.push(json!({"role":item.role,
                "content":item.content.chars().take(2500).collect::<String>()}));
        }
        Ok(json!({"task":task,"files":encoded,"recentChat":chat}))
    }

    /// User must explicitly approve calling Qwen on their remote bridge.
    /// Snapshot project files *before* importing any returned changes.
    pub fn run_approved(
        &self,
        store: &ProjectStore,
        id: &str,
        task: &str,
        recent: &[ChatSummary],
        approved: bool,
    ) -> Result<RunReport, Box<dyn Error>> {
        if !approved {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Qwen task needs explicit approval",
            )
            .into());
        }
        let payload = self.request_data(store, id, task, recent)?;
        let response = self.request("/run", Some(&payload))?;
        apply_response(store, id, &response)
    }
}

#[derive(Debug, Clone)]
pub struct RunReport {
    pub summary: String,
    pub file_count: usize,
    pub snapshot_id: Option<String>,
}

/// Process untrusted Qwen Bridge output through the same limits as the old
/// AgentWorkspace. Do *not* change project files before all returned paths
/// and sizes have been validated. Immutable revision is created for rollback.
pub fn apply_response(
    store: &ProjectStore,
    id: &str,
    response: &Value,
) -> Result<RunReport, Box<dyn Error>> {
    if store.get(id)?.legacy {
        return Err(bad("historical projects are read-only").into());
    }
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(bad("Qwen returned a failed result").into());
    }
    let files = response
        .get("changed")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("Qwen response has no changed array"))?;
    if files.len() > MAX_ENTRIES {
        return Err(bad("too many changed files").into());
    }
    let mut validated = Vec::new();
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for file in files {
        let path = file
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("Qwen path missing"))?;
        safe_output_path(path)?;
        if !seen.insert(path.to_owned()) {
            return Err(bad("Qwen response has duplicate path").into());
        }
        let base64 = file
            .get("contentBase64")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("Qwen file data missing"))?;
        if base64.len() > MAX_FILE as usize * 2 {
            return Err(bad("Qwen encoded file too large").into());
        }
        let bytes = BASE64.decode(base64)?;
        if bytes.len() as u64 > MAX_FILE {
            return Err(bad("Qwen changed file too large").into());
        }
        total = total
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| bad("size overflow"))?;
        if total > MAX_PROJECT {
            return Err(bad("Qwen output exceeds project limit").into());
        }
        validated.push((path.to_owned(), bytes));
    }
    let mut new_files = store
        .project_files(id)?
        .into_iter()
        .map(|f| (f.path, f.bytes))
        .collect::<std::collections::HashMap<_, _>>();
    for (path, bytes) in &validated {
        new_files.insert(path.to_owned(), bytes.len() as u64);
    }
    if new_files.len() > MAX_ENTRIES || new_files.values().copied().sum::<u64>() > MAX_PROJECT {
        return Err(bad("applying Qwen changes would exceed project quota").into());
    }
    let snap = if validated.is_empty() {
        None
    } else {
        Some(store.snapshot_native(id, "Перед изменениями Qwen Code")?.id)
    };
    for (path, bytes) in validated {
        // Each file is saved atomically. If an unexpected I/O error occurs
        // after the snapshot, the safe snapshot survives for restore-as-copy.
        store.write_binary_bounded(id, &path, &bytes)?;
    }
    let summary = response
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("Qwen Code завершил задачу");
    Ok(RunReport {
        summary: summary.chars().take(2500).collect(),
        file_count: files.len(),
        snapshot_id: snap,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn store() -> ProjectStore {
        ProjectStore::open(std::env::temp_dir().join(format!(
            "apkforge-qwen-tests-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        )))
        .unwrap()
    }
    #[test]
    fn requires_https_and_rejects_url_credentials_and_redirect_hosts() {
        assert_eq!(
            validate_bridge_url("https://bridge.example.com/").unwrap(),
            "https://bridge.example.com"
        );
        for uri in [
            "http://bridge.example.com",
            "https://a:b@bridge.example.com",
            "https://bridge.example.com/admin",
            "https://bridge.example.com/?a=b",
            "https://bridge.example.com/#frag",
        ] {
            assert!(validate_bridge_url(uri).is_err(), "{uri}");
        }
    }
    #[test]
    fn request_preserves_binary_files_and_bounds_chat() {
        let s = store();
        let project = s.create("Мой", ProjectKind::Html).unwrap();
        s.write_binary_bounded(&project.id, "assets/logo.png", &[0, 3, 255])
            .unwrap();
        let bridge = QwenBridge::new("https://bridge.example.org", "0123456789abcdef").unwrap();
        let request = bridge
            .request_data(
                &s,
                &project.id,
                "Поменяй заголовок",
                &[ChatSummary {
                    role: "user".into(),
                    content: "Предыдущая задача".into(),
                }],
            )
            .unwrap();
        assert_eq!(request["task"], "Поменяй заголовок");
        assert_eq!(request["recentChat"][0]["role"], "user");
        assert!(
            request["files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["path"] == "assets/logo.png" && row["contentBase64"] == "AAP/")
        );
    }
    #[test]
    fn qwen_changes_snapshot_and_fail_closed_on_bad_paths() {
        let s = store();
        let project = s.create("Test", ProjectKind::Html).unwrap();
        let before = s.read_text(&project.id, "index.html").unwrap();
        let wrong = json!({"ok":true,"changed":[
            {"path":"../danger","contentBase64":"Zm9v"}],"summary":"oops"});
        assert!(apply_response(&s, &project.id, &wrong).is_err());
        assert_eq!(s.read_text(&project.id, "index.html").unwrap(), before);
        let valid = json!({"ok":true,"changed":[
            {"path":"index.html","contentBase64":BASE64.encode(b"<h1>Changed</h1>")}],
            "summary":"Done"});
        let report = apply_response(&s, &project.id, &valid).unwrap();
        assert_eq!(report.file_count, 1);
        assert!(report.snapshot_id.is_some());
        assert_eq!(
            s.read_text(&project.id, "index.html").unwrap(),
            "<h1>Changed</h1>"
        );
        let copy = s
            .restore_native_snapshot_as_copy(&project.id, report.snapshot_id.as_ref().unwrap())
            .unwrap();
        assert_eq!(s.read_text(&copy.id, "index.html").unwrap(), before);
    }
}
pub mod github;
