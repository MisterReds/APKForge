//! Bounded subprocess I/O. Do not display or persist CLI diagnostics, which
//! may contain model input, account identifiers or authentication details.
use super::{MAX_ANSWER, Provider, Value};
use std::{
    fs,
    io::{self, Read, Seek, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SCHEMA: &str = r#"{"type":"object","properties":{"summary":{"type":"string"},"files":{"type":"array","items":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false}}},"required":["summary","files"],"additionalProperties":false}"#;
const QWEN_DISABLED: &str = "skill tool_call tool_search agent enter_worktree exit_worktree get_goal list_agents prune_tool_result record_artifact report_findings send_message task_stop update_goal cron_list cron_delete read_mcp_resource grep_search glob read_file search_memory zoom_image web_fetch notebook_edit edit write_file cron_create loop_wakeup manage_memory run_shell_command";
const STOP: &str = "Запрос остановлен.";
const IO: &str = "Не удалось подготовить файлы запроса. Проверь свободное место.";
const INVALID: &str = "Нет корректного ответа от агента. Проект не изменён.";

fn collect(mut reader: impl Read + Send + 'static, limit: usize) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut data = Vec::new();
        let _ = reader.by_ref().take(limit as u64).read_to_end(&mut data);
        let _ = tx.send(data);
        // Drain excess logs, never letting a full pipe stall the CLI.
        let _ = io::copy(&mut reader, &mut io::sink());
    });
    rx
}
fn diagnostic(provider: Provider, bytes: &[u8]) -> String {
    let lower = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    let mentions = |parts: &[&str]| parts.iter().any(|key| lower.contains(key));
    if mentions(&[
        "not logged in",
        "unauthorized",
        "sign in",
        "login",
        "401",
        "authentication",
        "api key",
        "api_key",
        "auth type",
    ]) {
        if provider == Provider::Codex {
            return "Сначала войди в Codex через ChatGPT и проверь вход на вкладке «Агенты»."
                .into();
        }
        return "Открой Qwen Code, настрой провайдера и повтори запрос.".into();
    }
    if mentions(&["429", "quota", "rate limit", "usage limit"]) {
        return "Провайдер сообщил об ограничении запросов. Проверь лимит аккаунта.".into();
    }
    if mentions(&[
        "network",
        "timed out",
        "certificate",
        "connect",
        "socket",
        "dns",
        "fetch failed",
    ]) {
        return "Не удалось подключиться к провайдеру. Проверь сеть и повтори запрос.".into();
    }
    if mentions(&["max-tool-calls", "tool call budget", "tool call limit"]) {
        return "Агенту нужны дополнительные инструменты. Приложи нужные файлы или открой терминал агента.".into();
    }
    format!(
        "{} не завершил запрос. Проверь вход и доступ к модели.",
        provider.name()
    )
}
fn parse(provider: Provider, bytes: &[u8]) -> Result<Value, String> {
    if bytes.is_empty() || bytes.len() > 4 * MAX_ANSWER {
        return Err(INVALID.into());
    }
    let mut output: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if provider == Provider::Qwen {
        let result = output
            .as_array_mut()
            .and_then(|list| list.last_mut())
            .ok_or(INVALID)?;
        if result["type"] != "result"
            || result["subtype"] != "success"
            || result["is_error"] != false
        {
            return Err(diagnostic(provider, bytes));
        }
        return Ok(result["structured_result"].take());
    }
    Ok(output)
}

pub(super) fn execute(
    provider: Provider,
    command: Command,
    root: &Path,
    prompt: &str,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(STOP.into());
    }
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| IO)?
        .as_nanos();
    let dir = root.join(format!(".ask-{}-{unique}", std::process::id()));
    fs::create_dir(&dir).map_err(|_| IO)?;
    let result = invoke(provider, command, &dir, prompt, cancel);
    let _ = fs::remove_dir_all(&dir);
    result
}
fn invoke(
    provider: Provider,
    mut command: Command,
    dir: &Path,
    prompt: &str,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    // An unlinked file on stdin avoids both argv exposure and a pipe deadlock
    // for prompts longer than a kernel pipe buffer.
    let input = dir.join("stdin");
    let mut stdin = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&input)
        .map_err(|_| IO)?;
    fs::remove_file(input).map_err(|_| IO)?;
    stdin
        .write_all(prompt.as_bytes())
        .and_then(|_| stdin.rewind())
        .map_err(|_| IO)?;
    command.current_dir(dir).stdin(stdin).stderr(Stdio::piped());
    if provider == Provider::Codex {
        fs::write(dir.join("schema.json"), SCHEMA).map_err(|_| IO)?;
        command
            .args([
                "exec",
                "--sandbox",
                "read-only",
                "--no-read-memories",
                "--no-subagents",
                "--web-search",
                "disabled",
                "--ephemeral",
                "--ignore-user-config",
                "--ignore-rules",
                "--skip-git-repo-check",
                "--disable",
                "shell_tool",
                "--disable",
                "unified_exec",
                "--disable",
                "shell_snapshot",
                "--output-schema",
                "schema.json",
                "--output-last-message",
                "answer.json",
                "--color",
                "never",
                "-",
            ])
            .stdout(Stdio::null());
    } else {
        // structured_output is a data return value, exempt from the CLI's
        // zero tool-call budget. The project is never mounted here.
        command
            .args([
                "--max-tool-calls",
                "0",
                "--max-wall-time",
                "260",
                "--no-telemetry",
                "--approval-mode",
                "plan",
                "--output-format",
                "json",
                "--json-schema",
                SCHEMA,
                "--core-tools",
                "structured_output",
                "--exclude-tools",
            ])
            .args(QWEN_DISABLED.split_ascii_whitespace())
            .args(["-p", "Use the project request on stdin."])
            .stdout(Stdio::piped());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    if cancel.load(Ordering::Acquire) {
        return Err(STOP.into());
    }
    let mut child = command
        .spawn()
        .map_err(|_| format!("Не удалось запустить {}.", provider.name()))?;
    let stdout = child.stdout.take().map(|s| collect(s, 4 * MAX_ANSWER + 1));
    let stderr = collect(child.stderr.take().unwrap(), 32 * 1024);
    let started = Instant::now();
    let status = loop {
        let result = child.try_wait();
        if let Ok(Some(s)) = result {
            break s;
        }
        if cancel.load(Ordering::Acquire)
            || result.is_err()
            || started.elapsed() > Duration::from_secs(280)
        {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(if cancel.load(Ordering::Acquire) {
                STOP
            } else if result.is_err() {
                INVALID
            } else {
                "Время ожидания агента истекло. Попробуй сократить задачу."
            }
            .into());
        }
        thread::sleep(Duration::from_millis(100));
    };
    if cancel.load(Ordering::Acquire) {
        return Err(STOP.into());
    }
    let mut log = stderr
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_default();
    let output = if let Some(rx) = stdout {
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| INVALID)?
    } else {
        Vec::new()
    };
    if !status.success() {
        log.extend_from_slice(&output[..output.len().min(32768)]);
        return Err(diagnostic(provider, &log));
    }
    if provider == Provider::Codex {
        let path = dir.join("answer.json");
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_ANSWER as u64) {
            return Err(INVALID.into());
        }
        let mut answer = Vec::new();
        fs::File::open(path)
            .and_then(|f| f.take(MAX_ANSWER as u64 + 1).read_to_end(&mut answer))
            .map_err(|_| INVALID)?;
        if answer.len() > MAX_ANSWER {
            return Err(INVALID.into());
        }
        return parse(provider, &answer);
    }
    parse(provider, &output)
}
