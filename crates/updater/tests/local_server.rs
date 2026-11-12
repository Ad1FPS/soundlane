//! Integration tests against a tiny in-process HTTP server.
//!
//! No test contacts GitHub or any other external host.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use mixer_updater::{check_at, download_and_verify, Error, UpdateInfo};

const PAYLOAD: &[u8] = include_bytes!("fixtures/payload.bin");
const SIGNATURE_B64: &str = include_str!("fixtures/payload.bin.sig");
const PUBKEY_B64: &str = include_str!("fixtures/test-pubkey.txt");

#[derive(Clone)]
enum Route {
    Body { status: u16, body: Vec<u8> },
    Redirect { location: String },
}

impl Route {
    fn body(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self::Body {
            status,
            body: body.into(),
        }
    }

    fn redirect(location: impl Into<String>) -> Self {
        Self::Redirect {
            location: location.into(),
        }
    }
}

struct TestServer {
    addr: SocketAddr,
    routes: Arc<Mutex<BTreeMap<String, Route>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TestServer {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let addr = listener.local_addr().expect("test server address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking test server");

        let routes = Arc::new(Mutex::new(BTreeMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_routes = Arc::clone(&routes);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || serve(listener, thread_routes, thread_stop));

        Self {
            addr,
            routes,
            stop,
            handle: Some(handle),
        }
    }

    fn route(&self, path: &str, route: Route) {
        self.routes
            .lock()
            .expect("route lock")
            .insert(path.to_string(), route);
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wake a blocking accept if the loop happens to be in one.
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve(
    listener: TcpListener,
    routes: Arc<Mutex<BTreeMap<String, Route>>>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let routes = Arc::clone(&routes);
                thread::spawn(move || handle_connection(stream, routes));
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
}

fn handle_connection(mut stream: TcpStream, routes: Arc<Mutex<BTreeMap<String, Route>>>) {
    let reader = match stream.try_clone() {
        Ok(stream) => BufReader::new(stream),
        Err(_) => return,
    };
    let mut reader = reader;
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    // Drain request headers.
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
    }

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let path = target.split('?').next().unwrap_or(target);

    let route = if method == "GET" {
        routes.lock().expect("route lock").get(path).cloned()
    } else {
        None
    };

    match route {
        Some(Route::Body { status, body }) => {
            write_response(&mut stream, status, &[], &body);
        }
        Some(Route::Redirect { location }) => {
            write_response(&mut stream, 302, &[("Location", location.as_str())], &[]);
        }
        None => {
            write_response(&mut stream, 404, &[], b"not found");
        }
    }
}

fn write_response(stream: &mut TcpStream, status: u16, headers: &[(&str, &str)], body: &[u8]) {
    let reason = match status {
        200 => "OK",
        302 => "Found",
        404 => "Not Found",
        _ => "Unknown",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");

    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-tmp")
            .join(format!("updater-{}", std::process::id()))
            .join(label);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn manifest_json(version: &str, installer_url: &str) -> String {
    format!(
        r#"{{
            "version": "{version}",
            "notes": "test release",
            "pub_date": "2026-11-09T12:00:00Z",
            "platforms": {{
                "windows-x86_64-msi": {{
                    "signature": "c2lnbmF0dXJl",
                    "url": "{installer_url}"
                }}
            }}
        }}"#
    )
}

fn update_info(server: &TestServer, path: &str) -> UpdateInfo {
    UpdateInfo {
        version: "0.2.0".to_string(),
        notes: Some("test release".to_string()),
        pub_date: None,
        url: server.url(path),
        signature: SIGNATURE_B64.trim().to_string(),
        platform: "windows-x86_64-msi".to_string(),
    }
}

#[test]
fn newer_manifest_returns_update() {
    let server = TestServer::new();
    let installer_url = server.url("/app.msi");
    server.route(
        "/latest.json",
        Route::body(200, manifest_json("0.2.0", &installer_url)),
    );

    let info = check_at(&server.url("/latest.json"), "0.1.0")
        .expect("check succeeds")
        .expect("update available");
    assert_eq!(info.version, "0.2.0");
    assert_eq!(info.notes.as_deref(), Some("test release"));
    assert_eq!(info.pub_date.as_deref(), Some("2026-11-09T12:00:00Z"));
    assert_eq!(info.url, installer_url);
    assert_eq!(info.platform, "windows-x86_64-msi");
}

#[test]
fn same_version_is_up_to_date() {
    let server = TestServer::new();
    let installer_url = server.url("/app.msi");
    server.route(
        "/latest.json",
        Route::body(200, manifest_json("0.2.0", &installer_url)),
    );

    let result = check_at(&server.url("/latest.json"), "0.2.0").expect("check succeeds");
    assert_eq!(result, None);
}

#[test]
fn older_version_is_up_to_date() {
    let server = TestServer::new();
    let installer_url = server.url("/app.msi");
    server.route(
        "/latest.json",
        Route::body(200, manifest_json("0.2.0", &installer_url)),
    );

    let result = check_at(&server.url("/latest.json"), "0.3.0").expect("check succeeds");
    assert_eq!(result, None);
}

#[test]
fn malformed_manifest_is_parse_error() {
    let server = TestServer::new();
    server.route("/latest.json", Route::body(200, "{not json"));

    assert!(matches!(
        check_at(&server.url("/latest.json"), "0.1.0"),
        Err(Error::Parse(_))
    ));
}

#[test]
fn missing_manifest_is_http_error() {
    let server = TestServer::new();
    server.route("/latest.json", Route::body(200, "{}"));

    assert!(matches!(
        check_at(&server.url("/does-not-exist.json"), "0.1.0"),
        Err(Error::Http(404))
    ));
}

#[test]
fn oversized_manifest_is_too_large() {
    let server = TestServer::new();
    let oversized = vec![b' '; 1024 * 1024 + 1];
    server.route("/latest.json", Route::body(200, oversized));

    assert!(matches!(
        check_at(&server.url("/latest.json"), "0.1.0"),
        Err(Error::TooLarge)
    ));
}

#[test]
fn redirect_is_followed() {
    let server = TestServer::new();
    let installer_url = server.url("/app.msi");
    server.route(
        "/latest.json",
        Route::body(200, manifest_json("0.2.0", &installer_url)),
    );
    server.route("/latest", Route::redirect(server.url("/latest.json")));

    let info = check_at(&server.url("/latest"), "0.1.0")
        .expect("check follows redirect")
        .expect("update available");
    assert_eq!(info.version, "0.2.0");
}

#[test]
fn download_verifies_and_reports_progress() {
    let server = TestServer::new();
    server.route("/payload.msi", Route::body(200, PAYLOAD));
    let info = update_info(&server, "/payload.msi");
    let dir = TestDir::new("download-ok");

    let mut progress = Vec::new();
    let path = download_and_verify(&info, dir.path(), PUBKEY_B64.trim(), &mut |done, total| {
        progress.push((done, total));
    })
    .expect("download verifies");

    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("payload.msi")
    );
    assert_eq!(fs::read(&path).expect("read download"), PAYLOAD);
    assert!(!dir.path().join("payload.msi.part").exists());
    assert!(!progress.is_empty(), "progress callback must be called");
    let (done, total) = *progress.last().expect("progress event");
    assert_eq!(done, PAYLOAD.len() as u64);
    assert_eq!(total, Some(PAYLOAD.len() as u64));
}

#[test]
fn tampered_download_fails_and_leaves_no_files() {
    let server = TestServer::new();
    let mut tampered = PAYLOAD.to_vec();
    if let Some(byte) = tampered.first_mut() {
        *byte ^= 0x01;
    }
    server.route("/payload.msi", Route::body(200, tampered));
    let info = update_info(&server, "/payload.msi");
    let dir = TestDir::new("download-tampered");

    let mut progress = |_done, _total| {};
    assert!(matches!(
        download_and_verify(&info, dir.path(), PUBKEY_B64.trim(), &mut progress),
        Err(Error::Signature(_))
    ));
    assert!(!dir.path().join("payload.msi").exists());
    assert!(!dir.path().join("payload.msi.part").exists());
}
