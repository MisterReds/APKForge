//! Codex app-server over private child stdio. The official CLI owns the OAuth
//! callback, session and refresh. APKForge never reads or exports auth.json.
use apkforge_process::Child;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    process::Command,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Browser,
    Device,
    Check,
    Logout,
}

// Deliberately no Debug/Serialize for URLs, one-time codes or raw replies.
pub enum Event {
    Browser(Zeroizing<String>),
    Device(Zeroizing<String>),
    Account(bool),
    Failed(String),
}
pub struct Pending {
    rx: Receiver<Event>,
    stop: Sender<()>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}
impl Pending {
    pub fn start(mut command: Command, action: Action, version: &'static str) -> Self {
        let (tx, rx) = mpsc::channel();
        let (stop, cancel) = mpsc::channel();
        thread::spawn(move || {
            let result = run(&mut command, action, &cancel, &tx, version);
            let _ = tx.send(match result {
                Ok(signed) => Event::Account(signed),
                Err(e) => Event::Failed(e.to_owned()),
            });
        });
        Self { rx, stop }
    }
    pub fn poll(&self) -> Option<Event> {
        match self.rx.try_recv() {
            Ok(event) => Some(event),
            Err(mpsc::TryRecvError::Disconnected) => Some(Event::Failed(
                "Codex завершил работу. Попробуй ещё раз.".into(),
            )),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}

const MAX_FRAME: u64 = 256 * 1024;
const FORMAT: &str = "Codex вернул неожиданный ответ. Повтори вход.";
const CLOSED: &str = "Процесс Codex остановился. Проверь свободную память и повтори попытку.";
const TIMEOUT: &str = "Codex не ответил вовремя. Проверь соединение и повтори попытку.";
const LOGIN: &str =
    "Вход не завершён. Проверь интернет, доступ к ChatGPT и разрешение на вход по коду устройства.";
const REGION: &str = "OpenAI сообщил об ограничении для этого региона. Проверь список поддерживаемых стран в разделе «Помощь со входом».";

// A CLI error can include request details. Only expose known categories.
fn login_error(error: &Value) -> &'static str {
    let region = "unsupported_country_region_territory";
    if [
        Some(error),
        error.get("code"),
        error.get("message"),
        error.pointer("/data/code"),
        error.pointer("/data/error/code"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .any(|s| s.contains(region))
    {
        REGION
    } else {
        LOGIN
    }
}

const CANCEL: &str = "Вход отменён.";
type Reply<T> = Result<T, &'static str>;

/// In particular, do not accept a URL copied from arbitrary CLI output.
pub fn valid_browser_url(text: &str) -> bool {
    if !text.starts_with("https://auth.openai.com/oauth/authorize?")
        || text.len() > 8192
        || !text.is_ascii()
        || text.bytes().any(|b| b <= 32 || b == 127 || b == b'\\')
    {
        return false;
    }
    let Ok(url) = url::Url::parse(text) else {
        return false;
    };
    if url.fragment().is_some() {
        return false;
    }
    let mut callback = 0;
    let mut state = false;
    let mut challenge = false;
    for (name, val) in url.query_pairs() {
        match name.as_ref() {
            "redirect_uri" => {
                let Ok(uri) = url::Url::parse(val.as_ref()) else {
                    return false;
                };
                if uri.scheme() != "http"
                    || !matches!(uri.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
                    || uri.port().is_none()
                    || uri.username() != ""
                    || uri.password().is_some()
                    || uri.path() != "/auth/callback"
                    || uri.query().is_some()
                    || uri.fragment().is_some()
                {
                    return false;
                }
                callback += 1;
            }
            "state" => state = !val.is_empty(),
            "code_challenge" => challenge = !val.is_empty(),
            _ => (),
        }
    }
    callback == 1 && state && challenge
}

fn code(text: &str) -> Reply<Zeroizing<String>> {
    if (6..=24).contains(&text.len())
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        Ok(Zeroizing::new(text.to_owned()))
    } else {
        Err(FORMAT)
    }
}
fn read_message(reader: &mut impl BufRead) -> io::Result<Value> {
    let mut bytes = Zeroizing::new(Vec::new());
    reader.take(MAX_FRAME + 1).read_until(b'\n', &mut bytes)?;
    if bytes.len() as u64 > MAX_FRAME || bytes.last() != Some(&b'\n') {
        return Err(io::Error::other(FORMAT));
    }
    serde_json::from_slice(&bytes).map_err(|_| io::Error::other(FORMAT))
}

struct Server {
    child: Child,
    incoming: Receiver<Value>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.child.stdin.take();
        for _ in 0..10 {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(30));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    fn start(command: &mut Command) -> Reply<Self> {
        command.args(["app-server", "--listen", "stdio://"]);
        let mut child = apkforge_process::spawn(command, apkforge_process::Streams::Server)
            .map_err(|_| "Не удалось запустить встроенный Codex. Проверь установку приложения.")?;
        let stdout = child.stdout.take().ok_or(CLOSED)?;
        let (tx, incoming) = mpsc::sync_channel(12);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Ok(value) = read_message(&mut reader) {
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        Ok(Self { child, incoming })
    }
    fn send(&mut self, request: Value) -> Reply<()> {
        let input = self.child.stdin.as_mut().ok_or(CLOSED)?;
        writeln!(input, "{request}")
            .and_then(|_| input.flush())
            .map_err(|_| CLOSED)
    }
    fn wait(&self, stop: &Receiver<()>, end: Instant) -> Reply<Value> {
        loop {
            if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                return Err(CANCEL);
            }
            if Instant::now() >= end {
                return Err(TIMEOUT);
            }
            match self.incoming.recv_timeout(Duration::from_millis(125)) {
                Ok(value) => return Ok(value),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(CLOSED),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
    }
    fn call(&mut self, id: u32, method: &str, params: Value, stop: &Receiver<()>) -> Reply<Value> {
        self.send(json!({"method":method,"params":params,"id":id}))?;
        let end = Instant::now() + Duration::from_secs(65);
        loop {
            let mut msg = self.wait(stop, end)?;
            if msg.get("method").is_none()
                && msg.get("id").and_then(Value::as_u64) == Some(id as u64)
            {
                if let Some(error) = msg.get("error") {
                    return Err(if method == "account/login/start" {
                        login_error(error)
                    } else {
                        "Codex не смог выполнить запрос. Проверь соединение и повтори попытку."
                    });
                }
                return msg.get_mut("result").map(Value::take).ok_or(FORMAT);
            }
        }
    }
    fn account(&mut self, id: u32, stop: &Receiver<()>) -> Reply<bool> {
        let value = self.call(id, "account/read", json!({"refreshToken":false}), stop)?;
        match value.get("account") {
            Some(Value::Null) => Ok(false),
            Some(Value::Object(account)) if account.get("type").is_some_and(Value::is_string) => {
                Ok(true)
            }
            _ => Err(FORMAT),
        }
    }
}

fn run(
    command: &mut Command,
    action: Action,
    stop: &Receiver<()>,
    tx: &Sender<Event>,
    version: &str,
) -> Reply<bool> {
    let mut server = Server::start(command)?;
    server.call(
        1,
        "initialize",
        json!({
            "clientInfo": {"name":"apkforge", "title":"APKForge", "version":version},
            "capabilities":{}
        }),
        stop,
    )?;
    server.send(json!({"method":"initialized","params":{}}))?;
    if action == Action::Logout {
        server.call(2, "account/logout", json!({}), stop)?;
        return server.account(3, stop);
    }
    let logged_in = server.account(2, stop)?;
    // Starting another OAuth flow can clear the existing session.
    if logged_in || action == Action::Check {
        return Ok(logged_in);
    }
    let flow = if action == Action::Browser {
        "chatgpt"
    } else {
        "chatgptDeviceCode"
    };
    let result = server.call(3, "account/login/start", json!({"type":flow}), stop)?;
    if result["type"] != flow {
        return Err(FORMAT);
    }
    let id = result["loginId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or(FORMAT)?
        .to_owned();
    if action == Action::Browser {
        let url = result["authUrl"]
            .as_str()
            .filter(|s| valid_browser_url(s))
            .ok_or(FORMAT)?;
        tx.send(Event::Browser(Zeroizing::new(url.to_owned())))
            .map_err(|_| CANCEL)?;
    } else {
        if result["verificationUrl"] != "https://auth.openai.com/codex/device" {
            return Err(FORMAT);
        }
        tx.send(Event::Device(code(
            result["userCode"].as_str().ok_or(FORMAT)?,
        )?))
        .map_err(|_| CANCEL)?;
    }
    drop(result);
    let end = Instant::now() + Duration::from_secs(15 * 60);
    loop {
        let msg = match server.wait(stop, end) {
            Ok(msg) => msg,
            Err(e) => {
                let _ = server
                    .send(json!({"id":4,"method":"account/login/cancel","params":{"loginId":id}}));
                return Err(if e == TIMEOUT {
                    "Время для входа истекло. Запроси новый вход."
                } else {
                    e
                });
            }
        };
        if msg["method"] == "account/login/completed" && msg["params"]["loginId"] == id {
            if msg["params"]["success"] != true {
                return Err(login_error(&msg["params"]["error"]));
            }
            return server.account(5, stop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_URL: &str = "https://auth.openai.com/oauth/authorize?client_id=fixture&state=test&code_challenge=sample&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback";
    #[test]
    fn only_official_login_and_single_loopback_redirect() {
        assert!(valid_browser_url(TEST_URL));
        for s in [
            TEST_URL.replace("localhost", "example.org"),
            TEST_URL.replace("auth.openai.com", "auth.openai.com.example.org"),
            TEST_URL.replace("https:", "http:"),
            TEST_URL.replace("localhost", "localhost%40example.org"),
            TEST_URL.replace("state=", "no="),
            TEST_URL.replace("code_challenge=", "none="),
            TEST_URL.replace("callback", "callback%2Fextra"),
            format!("{TEST_URL}#unexpected"),
            format!("{TEST_URL}&redirect_uri=http://localhost:1455/auth/callback"),
        ] {
            assert!(!valid_browser_url(&s));
        }
        assert!(code("SAMPLE-123").is_ok());
        assert!(code("non\ncode").is_err());
    }

    #[test]
    fn malformed_frames_do_not_leak() {
        let mut malicious = &b"not-json token\n"[..];
        let msg = read_message(&mut malicious).unwrap_err().to_string();
        assert_eq!(msg, FORMAT);
        let huge = vec![b' '; MAX_FRAME as usize + 2];
        assert!(read_message(&mut &huge[..]).is_err());
    }

    fn fake(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            &format!(
                r#"
            read init
            case "$init" in *'"version":"test-version"'*) ;; *) exit 2 ;; esac
            echo '{{"id":1,"result":{{}}}}'
            read initialized
            read account
            {script}"#
            ),
        ]);
        cmd
    }

    #[test]
    fn login_errors_only_reveal_the_category() {
        assert_eq!(
            login_error(&json!({"message": "not authorized - private URL"})),
            LOGIN
        );
        assert_eq!(
            login_error(&json!({"data": {"code": "unsupported_country_region_territory"}})),
            REGION
        );
        assert_eq!(
            login_error(&json!("HTTP 403 unsupported_country_region_territory ...")),
            REGION
        );
        assert!(!login_error(&json!("raw details")).contains("raw details"));
    }

    #[test]
    fn denied_device_login_preserves_a_safe_reason() {
        let mut c = fake(
            r#"
            echo '{"id":2,"result":{"account":null}}'
            read login
            echo '{"id":3,"error":{"message":"unsupported_country_region_territory private details"}}'
        "#,
        );
        let (_stop, rx) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        assert_eq!(
            run(&mut c, Action::Device, &rx, &tx, "test-version"),
            Err(REGION)
        );
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn existing_session_is_never_replaced_by_login() {
        let mut c = fake(r#"echo '{"id":2,"result":{"account":{"type":"chatgpt"}}}'"#);
        let (_stop, rx) = mpsc::channel();
        let (tx, _) = mpsc::channel();
        assert_eq!(
            run(&mut c, Action::Browser, &rx, &tx, "test-version"),
            Ok(true)
        );
    }

    #[test]
    fn device_sign_in_waits_for_matching_notification_and_rechecks_account() {
        let mut c = fake(
            r#"
            echo '{"id":2,"result":{"account":null}}'
            read login
            echo '{"id":3,"result":{"type":"chatgptDeviceCode","verificationUrl":"https://auth.openai.com/codex/device","loginId":"expected","userCode":"SAMPLE-123"}}'
            echo '{"method":"account/login/completed","params":{"loginId":"other","success":false}}'
            echo '{"method":"account/login/completed","params":{"loginId":"expected","success":true}}'
            read verify
            echo '{"id":5,"result":{"account":{"type":"chatgpt"}}}'
        "#,
        );
        let (_stop, rx) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        assert_eq!(
            run(&mut c, Action::Device, &rx, &tx, "test-version"),
            Ok(true)
        );
        assert!(matches!(events.recv().unwrap(), Event::Device(_)));
    }

    #[test]
    fn cannot_use_an_untrusted_site_for_the_code() {
        let mut c = fake(
            r#"
            echo '{"id":2,"result":{"account":null}}'
            read login
            echo '{"id":3,"result":{"type":"chatgptDeviceCode","verificationUrl":"https://example.org/codex/device","loginId":"expected","userCode":"SAMPLE-123"}}'
        "#,
        );
        let (_stop, rx) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        assert_eq!(
            run(&mut c, Action::Device, &rx, &tx, "test-version"),
            Err(FORMAT)
        );
        assert!(events.try_recv().is_err());
    }
}
