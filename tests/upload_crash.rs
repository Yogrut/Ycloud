//! Real-process crash test for uploads (Linux only).
//!
//! Starts the compiled server in a temporary directory, uploads over a raw TCP
//! connection, kills the process with SIGKILL, restarts on the same data
//! directory, and checks the recovered upload state and the storage tree.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

/// The two scenarios start real servers; serialize them inside this test crate.
static SERIAL: Mutex<()> = Mutex::new(());

const START_TIMEOUT: Duration = Duration::from_secs(20);
const RECOVERY_TIMEOUT: Duration = Duration::from_secs(15);

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn session_cookie(&self) -> String {
        self.headers
            .iter()
            .filter(|(name, _)| name == "set-cookie")
            .map(|(_, value)| value)
            .find(|value| value.starts_with("session="))
            .expect("login must set a session cookie")
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }
}

fn parse_response(raw: &[u8]) -> Response {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("HTTP response has a header terminator");
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .expect("HTTP response has a status code");
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let mut body = raw[split + 4..].to_vec();
    let chunked = headers.iter().any(|(name, value)| {
        name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
    });
    if chunked {
        body = decode_chunked(&body);
    }
    Response {
        status,
        headers,
        body,
    }
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(line_end) = data.windows(2).position(|window| window == b"\r\n") {
        let size_text = String::from_utf8_lossy(&data[..line_end]);
        let size = usize::from_str_radix(size_text.trim(), 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        let start = line_end + 2;
        out.extend_from_slice(&data[start..start + size]);
        data = &data[start + size + 2..];
    }
    out
}

fn http(port: u16, method: &str, path: &str, headers: &[(&str, String)], body: &[u8]) -> Response {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to ycloud");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut head =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    parse_response(&raw)
}

fn origin(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

fn json_headers(cookie: &str, port: u16) -> Vec<(&'static str, String)> {
    vec![
        ("Content-Type", "application/json".to_string()),
        ("Origin", origin(port)),
        ("Cookie", cookie.to_string()),
    ]
}

/// Minimal owned temporary directory (avoids a platform-specific dev dependency).
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "ycloud-upload-crash-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct Harness {
    dir: TempDir,
    port: u16,
    child: Option<Child>,
    log: PathBuf,
}

impl Harness {
    fn new(label: &str) -> Self {
        let dir = TempDir::new(label);
        fs::create_dir_all(dir.path().join("storage")).unwrap();
        let log = dir.path().join("server.log");
        Self {
            dir,
            port: free_port(),
            child: None,
            log,
        }
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("config.json")
    }

    fn storage(&self) -> PathBuf {
        self.dir.path().join("storage")
    }

    fn tail_log(&self) -> String {
        let text = fs::read_to_string(&self.log).unwrap_or_default();
        let start = text.len().saturating_sub(3000);
        text[start..].to_string()
    }

    fn start(&mut self) {
        // A fresh port avoids TIME_WAIT on the immediate restart after SIGKILL.
        self.port = free_port();
        let log = fs::File::create(&self.log).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_ycloud"))
            .current_dir(self.dir.path())
            .env("BIND_ADDRESS", "127.0.0.1")
            .env("PORT", self.port.to_string())
            .env("CONFIG_PATH", self.config())
            .env("STORAGE_PATH", self.storage())
            .env("RUST_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .expect("spawn ycloud");
        self.child = Some(child);
        self.wait_ready();
    }

    fn wait_ready(&mut self) {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                panic!(
                    "ycloud exited before becoming ready: {status:?}\n{}",
                    self.tail_log()
                );
            }
            if let Ok(response) =
                std::panic::catch_unwind(|| http(self.port, "GET", "/api/health", &[], &[]))
            {
                if response.status == 200 {
                    return;
                }
            }
            if Instant::now() > deadline {
                panic!("ycloud was not ready within 20s\n{}", self.tail_log());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// SIGKILL: `Child::kill` sends SIGKILL on Unix.
    fn kill9(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn credentials(&self) -> (String, String) {
        let raw = fs::read_to_string(self.dir.path().join("initial-credentials.json"))
            .expect("initial credentials exist in the temporary directory");
        let value: Value = serde_json::from_str(&raw).unwrap();
        (
            value["admin_username"].as_str().unwrap().to_string(),
            value["admin_password"].as_str().unwrap().to_string(),
        )
    }

    fn login(&self) -> String {
        let (username, password) = self.credentials();
        let body = serde_json::json!({"username": username, "password": password}).to_string();
        let response = http(
            self.port,
            "POST",
            "/api/login",
            &[
                ("Content-Type", "application/json".to_string()),
                ("Origin", origin(self.port)),
            ],
            body.as_bytes(),
        );
        assert_eq!(
            response.status,
            200,
            "admin login status\n{}",
            self.tail_log()
        );
        assert_eq!(response.json()["success"], true, "admin login failed");
        response.session_cookie()
    }

    fn add_storage(&self, cookie: &str) -> String {
        let body = serde_json::json!({
            "path": self.storage().to_string_lossy(),
            "name": "Crash test",
            "enabled": true,
        })
        .to_string();
        let response = http(
            self.port,
            "POST",
            "/api/admin/storage/local",
            &json_headers(cookie, self.port),
            body.as_bytes(),
        );
        assert_eq!(
            response.status,
            201,
            "add storage failed: {}",
            String::from_utf8_lossy(&response.body)
        );
        response.json()["storage_id"].as_str().unwrap().to_string()
    }

    fn prepare(&self, cookie: &str, storage: &str, path: &str, size: u64) -> (String, String) {
        let body = serde_json::json!({"items": [{"path": path, "size": size}]}).to_string();
        let response = http(
            self.port,
            "POST",
            &format!("/api/upload/prepare?storage_id={storage}"),
            &json_headers(cookie, self.port),
            body.as_bytes(),
        );
        assert_eq!(
            response.status,
            200,
            "upload prepare failed: {}",
            String::from_utf8_lossy(&response.body)
        );
        let value = response.json();
        (
            value["ticket"].as_str().unwrap().to_string(),
            value["items"][0]["path"].as_str().unwrap().to_string(),
        )
    }

    fn upload_status(&self, cookie: &str, storage: &str, ticket: &str) -> Response {
        http(
            self.port,
            "GET",
            &format!("/api/upload/status?storage_id={storage}&batch={ticket}"),
            &[("Cookie", cookie.to_string())],
            &[],
        )
    }

    /// 15 s ceiling: terminal state name, or "gone" when the ticket is unknown.
    fn wait_terminal_status(&self, cookie: &str, storage: &str, ticket: &str) -> String {
        let deadline = Instant::now() + RECOVERY_TIMEOUT;
        loop {
            let response = self.upload_status(cookie, storage, ticket);
            if response.status == 200 {
                let value = response.json();
                let status = value["items"][0]["status"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                if matches!(status.as_str(), "failed" | "complete" | "cancelled") {
                    return status;
                }
            } else if response.status == 404 || response.status == 410 {
                return format!("gone (HTTP {})", response.status);
            }
            if Instant::now() > deadline {
                panic!(
                    "upload status did not settle within 15s: {}",
                    String::from_utf8_lossy(&response.body)
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.kill9();
    }
}

/// Every entry below the storage root except `.ycloud-system`, sorted.
fn visible_entries(storage: &std::path::Path) -> Vec<String> {
    let mut entries: Vec<String> = fs::read_dir(storage)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .filter(|name| name != ".ycloud-system")
        .collect();
    entries.sort();
    entries
}

fn system_listing(storage: &std::path::Path) -> Vec<String> {
    let mut listing = Vec::new();
    let mut pending = vec![storage.join(".ycloud-system")];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries {
            let entry = entry.unwrap();
            let path = entry.path();
            let relative = path
                .strip_prefix(storage)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if entry.file_type().unwrap().is_dir() {
                listing.push(format!("{relative}/"));
                pending.push(path);
            } else {
                listing.push(relative);
            }
        }
    }
    listing.sort();
    listing
}

fn assert_no_upload_residue(storage: &std::path::Path) {
    for directory in ["uploads", "transactions", "upload-anchors"] {
        let path = storage.join(".ycloud-system").join(directory);
        let entries: Vec<_> = fs::read_dir(&path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            entries.is_empty(),
            ".ycloud-system/{directory} still holds {entries:?}"
        );
    }
}

/// Debug print only: what the storage tree looks like right after the restart,
/// before any status assertion runs.
fn print_after_restart(harness: &Harness, path: &str) {
    println!(
        "[debug] after restart: storage/{path} exists = {}",
        harness.storage().join(path).exists()
    );
    let system = harness.storage().join(".ycloud-system");
    for directory in [
        "uploads",
        "copies",
        "backups",
        "trash",
        "transactions",
        "deletions",
        "upload-receipts",
        "upload-anchors",
    ] {
        let mut names: Vec<String> = fs::read_dir(system.join(directory))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        println!("[debug] .ycloud-system/{directory}: {names:?}");
    }
}

#[test]
fn killed_mid_body_upload_recovers_as_failed_without_residue() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut harness = Harness::new("half");
    harness.start();
    let cookie = harness.login();
    let storage = harness.add_storage(&cookie);
    let size: u64 = 8 * 1024 * 1024;
    let (ticket, path) = harness.prepare(&cookie, &storage, "half.bin", size);

    // Raw TCP: headers plus exactly half of the body, then hold the connection.
    let mut stream = TcpStream::connect(("127.0.0.1", harness.port)).unwrap();
    let head = format!(
        "PUT /api/upload?storage_id={storage}&path={path}&batch={ticket} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {}\r\nCookie: {cookie}\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n",
        harness.port,
        origin(harness.port),
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(&vec![b'H'; (size / 2) as usize]).unwrap();
    stream.flush().unwrap();
    std::thread::sleep(Duration::from_millis(700));

    let uploads = harness.storage().join(".ycloud-system/uploads");
    let partial: Vec<_> = fs::read_dir(&uploads)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        !partial.is_empty(),
        "expected a staged upload file before the kill"
    );

    harness.kill9();
    drop(stream);

    harness.start();
    let cookie = harness.login();
    print_after_restart(&harness, &path);
    let status = harness.wait_terminal_status(&cookie, &storage, &ticket);
    assert!(
        status == "failed" || status == "cancelled" || status.starts_with("gone"),
        "half upload settled as {status}"
    );
    assert!(!harness.storage().join(&path).exists());
    assert_no_upload_residue(&harness.storage());

    println!("half-body scenario: status={status}");
    println!("visible entries: {:?}", visible_entries(&harness.storage()));
    println!("system listing: {:?}", system_listing(&harness.storage()));

    // The item is Failed (terminal), so its name is no longer reserved.
    let (_, again) = harness.prepare(&cookie, &storage, "half.bin", 8);
    assert_eq!(
        again, "half.bin",
        "a failed startup upload must release its name"
    );
    println!("prepare after failure: path={again}");
}

#[test]
fn completed_upload_survives_immediate_sigkill() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut harness = Harness::new("complete");
    harness.start();
    let cookie = harness.login();
    let storage = harness.add_storage(&cookie);
    let payload: Vec<u8> = (0..(4 * 1024 * 1024))
        .map(|index| (index % 251) as u8)
        .collect();
    let size = payload.len() as u64;
    let (ticket, path) = harness.prepare(&cookie, &storage, "complete.bin", size);

    let response = http(
        harness.port,
        "PUT",
        &format!("/api/upload?storage_id={storage}&path={path}&batch={ticket}"),
        &json_headers(&cookie, harness.port),
        &payload,
    );
    assert_eq!(
        response.status,
        200,
        "upload failed: {}",
        String::from_utf8_lossy(&response.body)
    );

    // The response has returned; kill immediately without a graceful shutdown.
    harness.kill9();

    harness.start();
    let cookie = harness.login();
    let status = harness.wait_terminal_status(&cookie, &storage, &ticket);
    assert_eq!(status, "complete");
    assert_eq!(fs::read(harness.storage().join(&path)).unwrap(), payload);
    assert_no_upload_residue(&harness.storage());

    println!("completed scenario: status={status}");
    println!("visible entries: {:?}", visible_entries(&harness.storage()));
    println!("system listing: {:?}", system_listing(&harness.storage()));
}
