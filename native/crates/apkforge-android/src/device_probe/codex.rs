//! Local-only smoke test of the APK's Codex binary and review pipeline.
//! This module is only included in an isolated device-probe APK.
use super::{ForgeApp, releases};
use apkforge_agent::tasks::{Provider, Request};
use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

const FILE: &str = "index.html";
const HTML: &str = "<button>APKForgeQA</button>";
const SSE: &str = r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_local","object":"response","status":"in_progress","output":[]}}

event: response.output_item.done
data: {"type":"response.output_item.done","output_index":0,"item":{"id":"msg_local","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"{\"summary\":\"Local QA\",\"files\":[{\"path\":\"index.html\",\"content\":\"<button>APKForgeQA</button>\"}]}","annotations":[]}]}}

event: response.completed
data: {"type":"response.completed","response":{"id":"resp_local","object":"response","status":"completed","usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}

"#;

// Accept only a small, unauthenticated loopback request. Never log the body.
fn respond(mut connection: TcpStream) -> io::Result<()> {
    let timeout = Some(Duration::from_secs(10));
    connection.set_read_timeout(timeout)?;
    connection.set_write_timeout(timeout)?;
    let bad = || io::Error::other("unexpected local provider request");
    let mut body = Vec::new();
    let mut buf = [0u8; 4096];
    let start = loop {
        let n = connection.read(&mut buf)?;
        if n == 0 || body.len() + n > 32768 {
            return Err(bad());
        }
        body.extend_from_slice(&buf[..n]);
        if let Some(i) = body.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let header = String::from_utf8_lossy(&body[..start]).to_ascii_lowercase();
    if !header.starts_with("post /v1/responses http/1.1\r\n") || header.contains("authorization:") {
        return Err(bad());
    }
    let len = header
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|n| n.trim().parse::<usize>().ok())
        .filter(|n| (1..=512 * 1024).contains(n))
        .ok_or_else(bad)?;
    let received = body.len();
    if received > start + len {
        return Err(bad());
    }
    body.resize(start + len, 0);
    connection.read_exact(&mut body[received..])?;
    let request = String::from_utf8_lossy(&body[start..]);
    if !request.contains("AddButtonQA")
        || !request.contains("VisibleSourceQA")
        || request.contains("UnselectedFileQA")
    {
        return Err(io::Error::other("unexpected source selection"));
    }
    write!(
        connection,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{SSE}",
        SSE.len()
    )?;
    connection.flush()
}

pub(super) fn run(app: &ForgeApp, id: &str, first: &releases::BuildRecord) -> releases::Result<()> {
    let store = app.store.as_ref().ok_or("storage")?;
    store.write_text(id, FILE, "<p>VisibleSourceQA</p>")?;
    store.write_text(id, "other.txt", "UnselectedFileQA")?;
    let original = store.source_hash(id)?;
    let request = Request::prepare(
        store,
        id,
        Provider::Codex,
        "AddButtonQA",
        &[FILE.to_owned()].into(),
        false,
    )?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    let mut command = app.codex_command()?;
    command.args([
        "-c",
        "model_provider='fixture'",
        "-c",
        "model_providers.fixture.name='Local QA'",
        "-c",
        &format!("model_providers.fixture.base_url='http://{addr}/v1'"),
        "-c",
        "model_providers.fixture.wire_api='responses'",
        "-c",
        "model_providers.fixture.request_max_retries=0",
        "-c",
        "model_providers.fixture.stream_max_retries=0",
        "-c",
        "model='apkforge-qa'",
        "-c",
        "analytics.enabled=false",
        "-c",
        "check_for_update_on_startup=false",
    ]);
    let fixture = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            match listener.accept() {
                Ok((connection, _)) => {
                    let response = respond(connection);
                    if let Err(e) = &response {
                        log::error!("AF_PROBE local fixture {e}");
                    } else {
                        log::info!("AF_PROBE selected file only, returned local response");
                    }
                    return response;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e),
            }
        }
    });
    let answer = request.run_cli_observed(store, command, &AtomicBool::new(false), || {
        log::info!("AF_PROBE Codex exec started")
    })?;
    fixture.join().map_err(|_| "local fixture stopped")??;
    if answer.summary != "Local QA"
        || answer.review.changes().len() != 1
        || store.source_hash(id)? != original
    {
        return Err("unexpected review or premature change".into());
    }
    log::info!("AF_PROBE one edit, original untouched before confirmation");
    let snapshot = answer.review.apply(store, id, "QA")?.ok_or("snapshot")?;
    if store.read_text(id, FILE)? != HTML || store.read_text(id, "other.txt")? != "UnselectedFileQA"
    {
        return Err("wrong applied files".into());
    }
    let update = releases::build(
        store,
        id,
        releases::Input::Html(include_bytes!("../../assets/html-runtime.apk")),
        &store.source_hash(id)?,
    )?;
    update.verified_path(store)?;
    if update.certificate != first.certificate || update.code <= first.code {
        return Err("signature or update code changed unexpectedly".into());
    }
    let restored = store.restore_native_snapshot_as_copy(id, &snapshot.id)?;
    if store.read_text(&restored.id, FILE)? != "<p>VisibleSourceQA</p>"
        || store.read_text(id, FILE)? != HTML
    {
        return Err("snapshot did not restore the pre-edit source".into());
    }
    log::info!(
        "AF_PROBE Codex review, apply, signed update {}, restore OK",
        update.code
    );
    Ok(())
}
