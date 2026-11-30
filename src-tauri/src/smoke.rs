//! The smoke-test hook, the Tauri stand-in for Electron's
//! `webContents.executeJavaScript`. Only when `MARGIN_SMOKE_PORT` is set, a
//! loopback HTTP server takes `POST /eval` (a JS function body, awaited in the
//! panel or `?window=<label>`) and `GET /status` (the native panel state), and
//! `POST /command` (show, hide, toggle, quit). Release users never start it.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use crate::Locked;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager};

static NEXT: AtomicU64 = AtomicU64::new(1);
static WAITING: Mutex<Option<HashMap<u64, std::sync::mpsc::Sender<Value>>>> = Mutex::new(None);

pub fn start(app: AppHandle) {
    let Some(port) = std::env::var("MARGIN_SMOKE_PORT").ok().and_then(|p| p.parse::<u16>().ok()) else { return };
    std::thread::spawn(move || {
        let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else { return eprintln!("Smoke: port {port} is taken") };
        eprintln!("Smoke: listening on {port}");
        for stream in listener.incoming().flatten() {
            let app = app.clone();
            std::thread::spawn(move || handle(&app, stream));
        }
    });
}

pub fn result(id: u64, value: Value) {
    if let Some(tx) = WAITING.locked().get_or_insert_with(HashMap::new).remove(&id) {
        let _ = tx.send(value);
    }
}

fn eval(app: &AppHandle, label: &str, code: &str) -> Value {
    let Some(win) = app.get_webview_window(label) else { return json!({ "error": format!("no window {label}") }) };
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = std::sync::mpsc::channel();
    WAITING.locked().get_or_insert_with(HashMap::new).insert(id, tx);
    let script = format!(
        "(async () => {{ const report = v => window.__TAURI_INTERNALS__.invoke('smoke_result', {{ id: {id}, value: v }}); try {{ const value = await (async () => {{ {code} }})(); report({{ value: value === undefined ? null : value }}); }} catch (e) {{ report({{ error: String(e && e.stack || e) }}); }} }})()"
    );
    if let Err(e) = win.eval(script) {
        return json!({ "error": e.to_string() });
    }
    rx.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| json!({ "error": "timed out" }))
}

fn handle(app: &AppHandle, stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let target = line.split_whitespace().nth(1).unwrap_or("/").to_string();
    let mut length = 0;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
            break;
        }
        if let Some(v) = h.to_lowercase().strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let body = String::from_utf8_lossy(&body).into_owned();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let label = query.strip_prefix("window=").unwrap_or("panel").to_string();
    let reply = match path {
        "/eval" => eval(app, &label, &body),
        "/status" => crate::panel_status_value(app),
        "/command" => {
            crate::smoke_action(app, body.trim());
            json!({ "ok": true })
        }
        _ => json!({ "error": "not found" }),
    };
    let text = reply.to_string();
    let mut stream = stream;
    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
}
