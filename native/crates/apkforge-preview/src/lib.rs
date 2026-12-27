//! Ephemeral local HTML preview served by pure Rust to the device browser.
//!
//! The IDE has no WebView/Java source. A user clicks Preview and Android
//! opens the system browser to an unguessable, loopback-only URL.
//! Project files are capped and enumerated; private metadata is never served.
use apkforge_core::{ProjectKind, ProjectStore};
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_HEADER: usize = 8192;
const MAX_ASSET: u64 = 512 * 1024;
const MAX_LIFETIME: Duration = Duration::from_secs(15 * 60);

pub struct PreviewHandle {
    pub url: String,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for PreviewHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Do not block Android's UI thread while outstanding browser requests
        // complete. A stopped listener retires automatically.
        self.worker.take();
    }
}

/// Launch a read-only, loopback-scoped HTTP server for one HTML project.
/// Every request requires a CSPRNG-generated 128-bit capability token.
pub fn start(store: ProjectStore, id: &str) -> io::Result<PreviewHandle> {
    if store.get(id)?.kind != ProjectKind::Html {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "project isn't HTML",
        ));
    }
    let files = store.shareable_files(id)?;
    if !files.iter().any(|f| f.path == "index.html") {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "index.html is missing",
        ));
    }
    if files.len() > 150 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many preview files",
        ));
    }
    let available: HashSet<String> = files.into_iter().map(|f| f.path).collect();
    let mut token = [0u8; 16];
    getrandom::fill(&mut token).map_err(io::Error::other)?;
    let token = token.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    let url = format!("http://127.0.0.1:{}/t/{token}/", addr.port());
    let prefix = format!("/t/{token}/");
    let stop = Arc::new(AtomicBool::new(false));
    let should_stop = Arc::clone(&stop);
    let id = id.to_owned();
    let worker = thread::spawn(move || {
        let started = Instant::now();
        while !should_stop.load(Ordering::Acquire) && started.elapsed() < MAX_LIFETIME {
            match listener.accept() {
                Ok((stream, peer)) => {
                    if !peer.ip().is_loopback() {
                        continue;
                    }
                    let _ = serve(stream, &store, &id, &available, &prefix);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(80));
                }
                Err(_) => break,
            }
        }
    });
    Ok(PreviewHandle {
        url,
        stop,
        worker: Some(worker),
    })
}

fn respond(mut client: impl Write, code: &str, ctype: &str, body: &[u8]) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    client.write_all(header.as_bytes())?;
    client.write_all(body)
}
fn mime(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
fn serve(
    mut client: TcpStream,
    store: &ProjectStore,
    id: &str,
    available: &HashSet<String>,
    prefix: &str,
) -> io::Result<()> {
    client.set_read_timeout(Some(Duration::from_secs(3)))?;
    client.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut data = [0u8; MAX_HEADER];
    let mut used = 0usize;
    loop {
        if used == MAX_HEADER {
            return respond(
                client,
                "413 Payload Too Large",
                "text/plain",
                b"request too large",
            );
        }
        let count = client.read(&mut data[used..])?;
        if count == 0 {
            return Ok(());
        }
        used += count;
        if data[..used].windows(4).any(|part| part == b"\r\n\r\n") {
            break;
        }
    }
    let line = data[..used].split(|b| *b == b'\n').next().unwrap_or(&[]);
    let line = std::str::from_utf8(line).map_err(io::Error::other)?;
    let Some((method, rest)) = line.trim().split_once(' ') else {
        return respond(client, "400 Bad Request", "text/plain", b"bad request");
    };
    if method != "GET" {
        return respond(
            client,
            "405 Method Not Allowed",
            "text/plain",
            b"GET required",
        );
    }
    let Some((path, _)) = rest.split_once(' ') else {
        return respond(client, "400 Bad Request", "text/plain", b"bad path");
    };
    let Some(path) = path
        .split('?')
        .next()
        .unwrap_or_default()
        .strip_prefix(prefix)
    else {
        return respond(client, "404 Not Found", "text/plain", b"not found");
    };
    let rel = if path.is_empty() {
        "index.html".to_owned()
    } else {
        let decoded = percent_encoding::percent_decode_str(path)
            .decode_utf8()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad percent encoding"))?;
        decoded.to_string()
    };
    // Set membership rejects all traversal, alternate encoding, metadata,
    // broken filenames and symlink paths, not just '..' strings.
    if !available.contains(&rel) {
        return respond(client, "404 Not Found", "text/plain", b"not found");
    }
    match store.read_binary_bounded(id, &rel, MAX_ASSET) {
        Ok(content) => respond(client, "200 OK", mime(&rel), &content),
        Err(_) => respond(client, "404 Not Found", "text/plain", b"not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use apkforge_core::ProjectKind;
    fn fetch(url: &str) -> String {
        let rest = url.strip_prefix("http://").unwrap();
        let (addr, path) = rest.split_once('/').unwrap();
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        write!(
            s,
            "GET /{path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        s.read_to_string(&mut response).unwrap();
        response
    }
    #[test]
    fn tokenized_loopback_preview_serves_only_project_files() {
        let dir = std::env::temp_dir().join(format!("apkforge-preview-{}", std::process::id()));
        let store = ProjectStore::open(dir.join("private")).unwrap();
        let p = store.create("Пример", ProjectKind::Html).unwrap();
        store
            .write_text(&p.id, "index.html", "<h1>Привет</h1>")
            .unwrap();
        store
            .write_text(&p.id, "js/app.js", "console.log(1)")
            .unwrap();
        let handle = start(store.clone(), &p.id).unwrap();
        let content = fetch(&handle.url);
        assert!(content.starts_with("HTTP/1.1 200 OK"));
        assert!(content.contains("<h1>Привет</h1>"));
        assert!(fetch(&(handle.url.clone() + "js/app.js")).contains("console.log(1)"));
        assert!(fetch(&(handle.url.clone() + "../../etc/passwd")).contains("404 Not Found"));
        assert!(fetch(&(handle.url.clone() + ".apkforge-name")).contains("404 Not Found"));
        let guess = handle.url.replace("/t/", "/t/0000");
        assert!(fetch(&guess).contains("404 Not Found"));
        drop(handle);
        fs_cleanup(dir);
    }
    fn fs_cleanup(path: std::path::PathBuf) {
        let _ = std::fs::remove_dir_all(path);
    }
}
