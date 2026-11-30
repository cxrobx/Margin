//! Links in notes: what a pasted link is (`shared/app-links.mjs`), which app
//! opens it (`app/document-links.mjs`), and what its reading-view chip shows
//! (`app/link-previews.mjs`). Only opening actions are accepted: a pasted URI
//! can't create or overwrite an Obsidian note, run a CXTasks command, or launch
//! an arbitrary local file.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use crate::Locked;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct Link {
    pub kind: &'static str,
    pub href: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

fn controls(s: &str) -> bool {
    s.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

fn clean(value: &str) -> Result<String, String> {
    if value.encode_utf16().count() > 8192 || controls(value) {
        return Err("Invalid link.".into());
    }
    let t = crate::model::js_trim(value);
    for q in ['"', '\''] {
        if t.len() >= 2 && t.starts_with(q) && t.ends_with(q) {
            return Ok(t[1..t.len() - 1].to_string());
        }
    }
    Ok(t.to_string())
}

fn document_path(value: &str) -> Result<String, String> {
    let lower = value.to_lowercase();
    let doc = [".md", ".markdown", ".html", ".htm", ".txt", ".pdf"].iter().any(|e| lower.ends_with(e));
    let rooted = (value.starts_with('/') && !value.starts_with("//")) || value.starts_with("~/");
    if !rooted || !doc || controls(value) {
        return Err("Use a local Markdown, text, HTML, or PDF document path.".into());
    }
    Ok(value.to_string())
}

fn encode_component(s: &str) -> String {
    const SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');
    percent_encoding::utf8_percent_encode(s, SET).to_string()
}

pub fn file_link(path: &str) -> String {
    if path.starts_with("~/") {
        path.to_string()
    } else {
        format!("file://{}", path.split('/').map(encode_component).collect::<Vec<_>>().join("/"))
    }
}

fn is_uuid(s: &str) -> bool {
    crate::model::is_uuid(s)
}

fn task_reference(text: &str) -> Option<String> {
    let digits = text.strip_prefix('T')?;
    (!digits.is_empty() && digits.len() <= 15 && !digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit())).then(|| format!("T{digits}"))
}

fn board_id(id: &str) -> bool {
    id.strip_prefix("b_").is_some_and(|h| !h.is_empty() && h.len() <= 32 && h.bytes().all(|b| matches!(b, b'a'..=b'f' | b'0'..=b'9')))
}

fn board(id: &str) -> Link {
    Link { kind: "board", href: format!("cxboards://b/{id}"), id: Some(id.into()), ..Default::default() }
}

fn document(path: String) -> Link {
    Link { kind: "document", href: file_link(&path), path: Some(path), ..Default::default() }
}

fn decode(s: &str) -> Result<String, String> {
    percent_encoding::percent_decode_str(s).decode_utf8().map(|c| c.into_owned()).map_err(|_| "URI malformed".into())
}

pub fn parse_app_link(value: &str) -> Result<Link, String> {
    let text = clean(value)?;
    if text.starts_with('/') || text.starts_with("~/") {
        return Ok(document(document_path(&text)?));
    }
    if let Some(reference) = task_reference(&text) {
        return Ok(Link { kind: "task", href: format!("cxtasks://task/{reference}"), reference: Some(reference), ..Default::default() });
    }
    let url = url::Url::parse(&text).map_err(|_| "Use a web link, document path, or task reference such as T42.".to_string())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Links containing credentials are not supported.".into());
    }
    let host = url.host_str().unwrap_or("");
    let tail = || url.path().strip_prefix('/').unwrap_or(url.path()).trim_end_matches('/').to_string();
    match url.scheme() {
        "margin" => {
            let id = note_id_from_link(&text)?;
            Ok(Link { kind: "note", href: text.clone(), id: Some(id), ..Default::default() })
        }
        "file" => {
            if (!host.is_empty() && host != "localhost") || url.query().is_some() || url.fragment().is_some() {
                return Err("Use a local file link.".into());
            }
            Ok(document(document_path(&decode(url.path())?)?))
        }
        "cxtasks" => {
            let reference = tail();
            let t = reference.strip_prefix(['T', 't']).is_some_and(|d| !d.is_empty() && d.len() <= 15 && !d.starts_with('0') && d.bytes().all(|b| b.is_ascii_digit()));
            if host != "task" || url.port().is_some() || !(t || is_uuid(&reference)) {
                return Err("Invalid CXTasks task link.".into());
            }
            let normalized = if reference.starts_with(['t', 'T']) { format!("T{}", &reference[1..]) } else { reference };
            Ok(Link { kind: "task", href: format!("cxtasks://task/{normalized}"), reference: Some(normalized), ..Default::default() })
        }
        "cxboards" => {
            let id = tail();
            if host != "b" || url.port().is_some() || !board_id(&id) {
                return Err("Invalid CXBoards board link.".into());
            }
            Ok(board(&id))
        }
        "txt" => {
            let id = tail();
            if host != "note" || url.port().is_some() || url.query().is_some() || url.fragment().is_some() || !is_uuid(&id) {
                return Err("Invalid txt note link.".into());
            }
            let id = id.to_lowercase();
            Ok(Link { kind: "txt", href: format!("txt://note/{id}"), id: Some(id), ..Default::default() })
        }
        "obsidian" => {
            let keys_ok = url.query_pairs().all(|(k, _)| ["path", "vault", "file"].contains(&k.as_ref()));
            if host != "open" || !["", "/"].contains(&url.path()) || url.port().is_some() || url.fragment().is_some() || !keys_ok {
                return Err("Only Obsidian open links are supported.".into());
            }
            let param = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
            let path = param("path").filter(|p| !p.is_empty());
            if let Some(p) = &path {
                document_path(p)?;
            } else {
                let (file, vault) = (param("file").unwrap_or_default(), param("vault").unwrap_or_default());
                if file.is_empty() || vault.is_empty() || controls(&(file + &vault)) {
                    return Err("Use an Obsidian link with a document path or vault and file.".into());
                }
            }
            Ok(Link { kind: "obsidian", href: url.to_string(), path, ..Default::default() })
        }
        "http" | "https" => {
            let local = ["127.0.0.1", "localhost", "[::1]"].contains(&host);
            if local && url.path() == "/view" {
                if let Some(src) = url.query_pairs().find(|(k, _)| k == "src").map(|(_, v)| v.into_owned()) {
                    return Ok(document(document_path(&src)?));
                }
            }
            if ["127.0.0.1", "localhost"].contains(&host) && url.port() == Some(4870) {
                if let Some(id) = url.path().strip_prefix("/b/").map(|p| p.trim_end_matches('/')) {
                    if !id.contains('/') && board_id(id) && url.path().matches('/').count() <= 3 {
                        return Ok(board(id));
                    }
                }
            }
            Ok(Link { kind: "web", href: text, ..Default::default() })
        }
        "mailto" => Ok(Link { kind: "web", href: text, ..Default::default() }),
        _ => Err("This link type is not supported.".into()),
    }
}

pub fn note_link(id: &str) -> Result<String, String> {
    if !is_uuid(id) {
        return Err("Invalid note link.".into());
    }
    Ok(format!("margin://note/{id}"))
}

pub fn note_id_from_link(value: &str) -> Result<String, String> {
    let bad = || "Invalid Margin note link.".to_string();
    let url = url::Url::parse(value).map_err(|_| bad())?;
    let id = url.path().strip_prefix('/').unwrap_or("");
    if url.scheme() != "margin" || url.host_str() != Some("note") || url.query().is_some() || url.fragment().is_some() || !is_uuid(id) {
        return Err(bad());
    }
    Ok(id.to_string())
}

// ---------- installed apps ----------

pub const APPS: [(&str, &str, &str); 5] = [("onyx", "Onyx", "com.cx.onyx"), ("obsidian", "Obsidian", "md.obsidian"), ("cxtasks", "CXTasks", "com.cxtasks.app"), ("cxboards", "CXBoards", "com.cx.cxboards"), ("txt", "txt", "com.cx.txt")];

fn app_name(id: &str) -> &'static str {
    APPS.iter().find(|a| a.0 == id).map(|a| a.1).unwrap_or("")
}

static INSTALLED: Mutex<Option<(Instant, HashMap<String, PathBuf>)>> = Mutex::new(None);

/// Run a helper with a deadline, as Electron's exec timeouts did (mdfind 3 s,
/// `open` 10 s, txt-mcp 5 s): a hung Spotlight or txt must not hang a link.
pub fn output_within(command: &mut Command, limit: Duration) -> std::io::Result<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut v = vec![];
        let _ = stdout.read_to_end(&mut v);
        v
    });
    let err = std::thread::spawn(move || {
        let mut v = vec![];
        let _ = stderr.read_to_end(&mut v);
        v
    });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(std::process::Output { status, stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default() })
}

fn bundle_id(app: &Path) -> Option<String> {
    let plist = plist::Value::from_file(app.join("Contents/Info.plist")).ok()?;
    plist.as_dictionary()?.get("CFBundleIdentifier")?.as_string().map(Into::into)
}

/// Apps Margin links to, found by bundle identifier. Cached for 30 s.
pub fn installed_apps(refresh: bool) -> HashMap<String, PathBuf> {
    if let Some((at, apps)) = INSTALLED.locked().as_ref() {
        if !refresh && at.elapsed() < Duration::from_secs(30) {
            return apps.clone();
        }
    }
    if let Some(apps) = smoke_apps() {
        return apps;
    }
    let home = dirs::home_dir().unwrap_or_default();
    let found: HashMap<String, PathBuf> = std::thread::scope(|s| {
        let jobs: Vec<_> = APPS
            .iter()
            .map(|(id, name, bundle)| {
                let home = home.clone();
                s.spawn(move || {
                    let mut candidates = vec![PathBuf::from(format!("/Applications/{name}.app")), home.join(format!("Applications/{name}.app"))];
                    if let Ok(out) = output_within(Command::new("/usr/bin/mdfind").arg(format!("kMDItemCFBundleIdentifier == \"{bundle}\"")), Duration::from_secs(3)) {
                        candidates.extend(String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.is_empty()).map(PathBuf::from));
                    }
                    let mut seen = std::collections::HashSet::new();
                    candidates.into_iter().filter(|c| seen.insert(c.clone())).find(|c| c.is_absolute() && c.extension().is_some_and(|e| e == "app") && bundle_id(c).as_deref() == Some(bundle)).map(|c| (id.to_string(), c))
                })
            })
            .collect();
        jobs.into_iter().filter_map(|j| j.join().ok().flatten()).collect()
    });
    *INSTALLED.locked() = Some((Instant::now(), found.clone()));
    found
}

/// `MARGIN_LINK_APPS=onyx=/path,txt=/path` stands in for installed apps in tests.
fn smoke_apps() -> Option<HashMap<String, PathBuf>> {
    let v = std::env::var("MARGIN_LINK_APPS").ok()?;
    Some(v.split(',').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), PathBuf::from(v))).collect())
}

pub fn document_file(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => PathBuf::from(path),
    }
}

pub fn launch(app: &Path, value: &str) -> Result<(), String> {
    if let Ok(log) = std::env::var("MARGIN_LINK_LOG") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(log).map_err(|e| e.to_string())?;
        return writeln!(f, "{}\t{value}", app.display()).map_err(|e| e.to_string());
    }
    let out = output_within(Command::new("/usr/bin/open").arg("-a").arg(app).arg(value), Duration::from_secs(10)).map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn open_external(href: &str) -> Result<(), String> {
    if let Ok(log) = std::env::var("MARGIN_LINK_LOG") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(log).map_err(|e| e.to_string())?;
        return writeln!(f, "external\t{href}").map_err(|e| e.to_string());
    }
    output_within(Command::new("/usr/bin/open").arg(href), Duration::from_secs(10)).map_err(|e| e.to_string()).and_then(|o| if o.status.success() { Ok(()) } else { Err("Could not open this link.".into()) })
}

pub fn describe(value: &str) -> Result<Value, String> {
    let link = parse_app_link(value)?;
    if link.kind != "document" {
        return Ok(json!({ "kind": link.kind, "choices": [] }));
    }
    let apps = installed_apps(false);
    let choices: Vec<Value> = ["onyx", "obsidian"].iter().filter(|id| apps.contains_key(**id)).map(|id| json!({ "id": id, "name": app_name(id) })).collect();
    let default = if apps.contains_key("onyx") { json!("onyx") } else if apps.contains_key("obsidian") { json!("obsidian") } else { Value::Null };
    let path = document_file(link.path.as_deref().unwrap());
    Ok(json!({ "kind": "document", "path": path, "choices": choices, "defaultApp": default }))
}

/// Open any link except a Margin note link, which the notebook handles itself.
pub fn open(value: &str, preferred: Option<&str>) -> Result<(), String> {
    let link = parse_app_link(value)?;
    if link.kind == "web" {
        return open_external(&link.href);
    }
    if link.kind == "note" {
        return Err("Margin note links are handled by the notebook.".into());
    }
    let apps = installed_apps(false);
    let target = match link.kind {
        "task" => Some("cxtasks"),
        "board" => Some("cxboards"),
        "txt" => Some("txt"),
        "obsidian" => Some("obsidian"),
        _ => None,
    };
    if let Some(id) = target {
        let app = apps.get(id).ok_or_else(|| format!("Install {} to open this link.", app_name(id)))?;
        return launch(app, &link.href);
    }
    if preferred.is_some_and(|p| p != "onyx" && p != "obsidian") {
        return Err("Invalid document app.".into());
    }
    let id = preferred.or(if apps.contains_key("onyx") { Some("onyx") } else if apps.contains_key("obsidian") { Some("obsidian") } else { None }).ok_or("Install Onyx or Obsidian to open this document.")?;
    let app = apps.get(id).ok_or_else(|| format!("{} is not installed.", app_name(id)))?;
    let file = document_file(link.path.as_deref().unwrap());
    let meta = std::fs::metadata(&file).map_err(|_| "This document has moved or is no longer available.".to_string())?;
    if !meta.is_file() {
        return Err("This link must point to a document file.".into());
    }
    let destination = if id == "obsidian" { format!("obsidian://open?path={}", encode_component(&file.to_string_lossy())) } else { file.to_string_lossy().into_owned() };
    launch(app, &destination)
}

// ---------- previews ----------

fn decode_entities(text: &str) -> String {
    let re = regex::Regex::new(r"(?i)&(?:#(\d+)|#x([\da-f]+)|([a-z]+));").unwrap();
    re.replace_all(text, |c: &regex::Captures| {
        let code = c.get(1).and_then(|d| d.as_str().parse::<u32>().ok()).or_else(|| c.get(2).and_then(|h| u32::from_str_radix(h.as_str(), 16).ok()));
        if c.get(1).is_some() || c.get(2).is_some() {
            return code.filter(|c| *c > 0).and_then(char::from_u32).map(String::from).unwrap_or_else(|| c[0].to_string());
        }
        match c[3].to_lowercase().as_str() {
            "amp" => "&".into(),
            "lt" => "<".into(),
            "gt" => ">".into(),
            "quot" => "\"".into(),
            "apos" => "'".into(),
            "nbsp" => " ".into(),
            _ => c[0].to_string(),
        }
    })
    .into_owned()
}

fn tidy(value: &str) -> String {
    let d = decode_entities(value);
    crate::model::slice16(d.split_whitespace().collect::<Vec<_>>().join(" ").as_str(), 200)
}

/// A document's own name: its HTML `<title>`, Markdown front-matter title or
/// first top-level heading, and otherwise its filename.
pub fn document_title(file: &Path, head: &str) -> String {
    let name = file.to_string_lossy().to_lowercase();
    let mut title = String::new();
    if name.ends_with(".html") || name.ends_with(".htm") {
        title = regex::Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap().captures(head).map(|c| c[1].to_string()).unwrap_or_default();
    } else if name.ends_with(".md") || name.ends_with(".markdown") {
        let front = regex::Regex::new(r"^---\r?\n([\s\S]*?)\r?\n(?:---|\.\.\.)(?:\r?\n|$)").unwrap().captures(head);
        let named = front.as_ref().and_then(|f| regex::Regex::new(r"(?m)^title:[ \t]*(.+?)[ \t]*$").unwrap().captures(&f[1]).map(|c| {
            let t = c[1].to_string();
            for q in ['"', '\''] {
                if t.len() >= 2 && t.starts_with(q) && t.ends_with(q) {
                    return t[1..t.len() - 1].to_string();
                }
            }
            t
        }));
        let rest = front.as_ref().map(|f| &head[f[0].len()..]).unwrap_or(head);
        let heading = regex::Regex::new(r"(?m)^#[ \t]+(.+?)(?:[ \t]+#+)?[ \t]*$").unwrap().captures(rest).map(|c| c[1].to_string());
        title = named.filter(|n| !n.is_empty()).unwrap_or_else(|| {
            let h = heading.unwrap_or_default();
            let h = regex::Regex::new(r"\[([^\]]*)\]\([^)]*\)").unwrap().replace_all(&h, "$1").into_owned();
            h.replace("**", "").replace("__", "").replace('`', "")
        });
    }
    let t = tidy(&title);
    if !t.is_empty() {
        return t;
    }
    let base = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match base.rfind('.') {
        Some(i) if i > 0 => base[..i].to_string(),
        _ => base,
    }
}

fn read_head(file: &Path) -> String {
    use std::io::Read;
    let mut buf = vec![0u8; 65_536];
    let Ok(mut f) = std::fs::File::open(file) else { return String::new() };
    let n = f.read(&mut buf).unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

pub fn task_database() -> PathBuf {
    std::env::var_os("CXTASKS_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Library/Application Support/com.cxtasks.app")).join("cxtasks.db")
}
pub fn board_database() -> PathBuf {
    std::env::var_os("CXBOARDS_HOME").map(PathBuf::from).unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Library/Application Support/CXBoards")).join("cxboards.db")
}

fn open_readonly(db: &Path) -> rusqlite::Result<rusqlite::Connection> {
    let c = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    c.busy_timeout(Duration::from_secs(1))?;
    Ok(c)
}

/// Read-only, like CXTasks' own Alfred search: Margin never writes to CXTasks.
pub fn read_task(reference: &str, db: &Path) -> Result<Option<Value>, String> {
    let c = open_readonly(db).map_err(|e| e.to_string())?;
    let sql = "SELECT short_id, title, status, deleted_at, archived_at FROM tasks WHERE";
    let row = |r: &rusqlite::Row| -> rusqlite::Result<(Option<i64>, Option<String>, Option<String>, Option<String>, Option<String>)> { Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)) };
    let found = match task_reference(reference) {
        Some(r) => c.query_row(&format!("{sql} short_id = ?"), [r[1..].parse::<i64>().unwrap_or(0)], row),
        None => c.query_row(&format!("{sql} id = ?"), [reference], row),
    };
    match found {
        Ok((short, title, status, deleted, archived)) => {
            let status = if deleted.is_some() { Some("trashed".to_string()) } else if archived.is_some() { Some("archived".into()) } else { status };
            let title = tidy(&title.unwrap_or_default());
            Ok(Some(json!({ "reference": short.map(|s| format!("T{s}")).unwrap_or_else(|| reference.into()), "title": if title.is_empty() { Value::Null } else { json!(title) }, "status": status })))
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Read-only too. A deleted board leaves `boards` for CXBoards' trash.
pub fn read_board(id: &str, db: &Path) -> Result<Option<Value>, String> {
    let c = open_readonly(db).map_err(|e| e.to_string())?;
    let title = |t: Option<String>| {
        let t = tidy(&t.unwrap_or_default());
        if t.is_empty() {
            Value::Null
        } else {
            json!(t)
        }
    };
    match c.query_row("SELECT title, is_folder FROM boards WHERE id = ?", [id], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?))) {
        Ok((t, folder)) => return Ok(Some(json!({ "title": title(t), "status": if folder.unwrap_or(0) != 0 { "folder" } else { "board" } }))),
        Err(rusqlite::Error::QueryReturnedNoRows) => {}
        Err(e) => return Err(e.to_string()),
    }
    let trashed = c.query_row("SELECT json_extract(b.value, '$.title') AS title FROM trash, json_each(trash.payload, '$.boards') AS b WHERE trash.kind = 'board' AND json_extract(b.value, '$.id') = ?", [id], |r| r.get::<_, Option<String>>(0));
    match trashed {
        Ok(t) => Ok(Some(json!({ "title": title(t), "status": "trashed" }))),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// txt keeps its own rules for ids and titles, so Margin asks txt: the bundled
/// `txt-mcp resolve <id>` prints the note's title, or exits 2 for no such note.
pub fn read_txt_note(id: &str, app: &Path) -> Result<Option<Value>, String> {
    let out = output_within(Command::new(app.join("Contents/MacOS/txt-mcp")).arg("resolve").arg(id), Duration::from_secs(5)).map_err(|e| e.to_string())?;
    if out.status.code() == Some(2) {
        return Ok(None);
    }
    if !out.status.success() {
        return Err("txt could not be asked.".into());
    }
    let note: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let t = tidy(note["title"].as_str().unwrap_or(""));
    Ok(Some(json!({ "title": if t.is_empty() { Value::Null } else { json!(t) } })))
}

#[derive(Default)]
pub struct Previews {
    icons: Mutex<HashMap<PathBuf, Option<String>>>,
    titles: Mutex<HashMap<PathBuf, (String, String)>>,
}

impl Previews {
    fn icon(&self, app: &Path) -> Value {
        let mut icons = self.icons.locked();
        let icon = icons.entry(app.to_path_buf()).or_insert_with(|| crate::native::app_icon_data_url(app, 32)).clone();
        icon.map(Value::String).unwrap_or(Value::Null)
    }

    /// What a reading-view chip shows for a link: the app that opens it, its
    /// icon, and the target's own title. Nothing here opens or changes the target.
    pub fn preview(&self, value: &str, tasks: bool) -> Result<Value, String> {
        let link = parse_app_link(value)?;
        let apps = installed_apps(false);
        match link.kind {
            "document" if apps.contains_key("onyx") => {
                let file = document_file(link.path.as_deref().unwrap());
                let icon = self.icon(&apps["onyx"]);
                let meta = std::fs::metadata(&file).ok().filter(|m| m.is_file());
                let Some(meta) = meta else { return Ok(json!({ "kind": "document", "app": "onyx", "icon": icon, "title": document_title(&file, ""), "missing": true })) };
                let key = format!("{:?}:{}", meta.modified().ok(), meta.len());
                let mut titles = self.titles.locked();
                if titles.get(&file).is_none_or(|(k, _)| *k != key) {
                    let pdf = file.to_string_lossy().to_lowercase().ends_with(".pdf");
                    let title = document_title(&file, &if pdf { String::new() } else { read_head(&file) });
                    titles.insert(file.clone(), (key, title));
                }
                Ok(json!({ "kind": "document", "app": "onyx", "icon": icon, "title": titles[&file].1, "missing": false }))
            }
            "task" if tasks && apps.contains_key("cxtasks") => {
                let reference = link.reference.clone().unwrap();
                let (found, known) = match read_task(&reference, &task_database()) {
                    Ok(f) => (f, true),
                    Err(_) => (None, false),
                };
                let f = found.clone().unwrap_or(Value::Null);
                Ok(json!({ "kind": "task", "app": "cxtasks", "icon": self.icon(&apps["cxtasks"]), "reference": f["reference"].as_str().unwrap_or(&reference), "title": f["title"], "status": f["status"], "missing": known && found.is_none() }))
            }
            "board" if apps.contains_key("cxboards") => {
                let (found, known) = match read_board(link.id.as_deref().unwrap(), &board_database()) {
                    Ok(f) => (f, true),
                    Err(_) => (None, false),
                };
                let f = found.clone().unwrap_or(Value::Null);
                Ok(json!({ "kind": "board", "app": "cxboards", "icon": self.icon(&apps["cxboards"]), "title": f["title"], "status": f["status"], "missing": known && found.is_none() }))
            }
            "txt" if apps.contains_key("txt") => {
                let (found, known) = match read_txt_note(link.id.as_deref().unwrap(), &apps["txt"]) {
                    Ok(f) => (f, true),
                    Err(_) => (None, false),
                };
                let f = found.clone().unwrap_or(Value::Null);
                Ok(json!({ "kind": "txt", "app": "txt", "icon": self.icon(&apps["txt"]), "title": f["title"], "missing": known && found.is_none() }))
            }
            _ => Ok(Value::Null),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn helpers_are_stopped_at_their_deadline() {
        let start = std::time::Instant::now();
        let r = super::output_within(std::process::Command::new("/bin/sleep").arg("5"), std::time::Duration::from_millis(200));
        assert_eq!(r.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        let ok = super::output_within(std::process::Command::new("/bin/echo").arg("hi"), std::time::Duration::from_secs(2)).unwrap();
        assert_eq!(String::from_utf8_lossy(&ok.stdout), "hi\n");
    }

    use super::*;

    const FILE: &str = "/Users/me/Notes/Design & café #2.md";

    #[test]
    fn documents_keep_spaces_unicode_and_home_paths() {
        let href = file_link(FILE);
        assert_eq!(href, "file:///Users/me/Notes/Design%20%26%20caf%C3%A9%20%232.md");
        for v in [FILE.to_string(), format!("\"{FILE}\""), href.clone(), href.replace("file:///", "file://localhost/")] {
            let l = parse_app_link(&v).unwrap();
            assert_eq!((l.kind, l.path.as_deref(), l.href.as_str()), ("document", Some(FILE), href.as_str()), "{v}");
        }
        assert_eq!(parse_app_link("~/Notes/Plan.md").unwrap().path.as_deref(), Some("~/Notes/Plan.md"));
        let onyx = format!("http://127.0.0.1:8765/view?src={}&folder=notes", encode_component(FILE));
        assert_eq!(parse_app_link(&onyx).unwrap().path.as_deref(), Some(FILE));
    }

    #[test]
    fn tasks_boards_and_txt() {
        assert_eq!(parse_app_link("T42").unwrap().href, "cxtasks://task/T42");
        for v in ["42", "t42", "task 42", "#42"] {
            assert!(parse_app_link(v).is_err(), "{v}");
        }
        assert_eq!(parse_app_link("cxtasks://task/t42/").unwrap().href, "cxtasks://task/T42");
        for v in ["cxboards://b/b_7060324397", "http://127.0.0.1:4870/b/b_7060324397", "http://localhost:4870/b/b_7060324397/"] {
            assert_eq!(parse_app_link(v).unwrap().href, "cxboards://b/b_7060324397", "{v}");
        }
        for v in ["http://127.0.0.1:4871/b/b_7060324397", "http://127.0.0.1:4870/api/boards/b_7060324397", "http://example.com:4870/b/b_7060324397"] {
            assert_eq!(parse_app_link(v).unwrap().kind, "web", "{v}");
        }
        for v in ["cxboards://b/", "cxboards://board/b_1", "cxboards://b/b_70603/delete", "cxboards://b:1/b_70", "cxboards://b/c_70"] {
            assert!(parse_app_link(v).is_err(), "{v}");
        }
        let id = "12345678-1234-4234-9234-ABCDEF012345";
        assert_eq!(parse_app_link(&format!("txt://note/{id}")).unwrap().id.unwrap(), id.to_lowercase());
    }

    #[test]
    fn dangerous_links_are_refused() {
        for v in ["file://server/Note.md", "file:///tmp/app.command", "/tmp/app.sh", "file:///tmp/note.md?run=true", "javascript:alert(1)", "data:text/html,test", "obsidian://new?vault=N&file=o", "obsidian://open?path=/tmp/note.md&append=true", "cxtasks://run/T42", "cxtasks://task/T42/delete", "https://user:password@example.com", "/tmp/evil\u{0}.md"] {
            assert!(parse_app_link(v).is_err(), "{v}");
        }
        assert_eq!(parse_app_link("obsidian://open?vault=Notes&file=Plan%23Heading").unwrap().kind, "obsidian");
    }

    #[test]
    fn note_links_round_trip() {
        let id = "12345678-1234-4234-9234-123456789012";
        assert_eq!(note_id_from_link(&note_link(id).unwrap()).unwrap(), id);
        assert!(note_id_from_link("margin://note/x").is_err());
        assert!(note_id_from_link(&format!("margin://note/{id}?x=1")).is_err());
    }

    #[test]
    fn titles_come_from_the_document() {
        assert_eq!(document_title(Path::new("/a/x.html"), "<title> A &amp; B </title>"), "A & B");
        assert_eq!(document_title(Path::new("/a/x.md"), "---\ntitle: \"Named\"\n---\n# Heading"), "Named");
        assert_eq!(document_title(Path::new("/a/x.md"), "# The **plan** #"), "The plan");
        assert_eq!(document_title(Path::new("/a/notes.pdf"), ""), "notes");
    }

    #[test]
    fn tasks_and_boards_are_read_only_lookups() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = dir.path().join("cxtasks.db");
        let c = rusqlite::Connection::open(&tasks).unwrap();
        c.execute_batch("CREATE TABLE tasks (id TEXT PRIMARY KEY, short_id INTEGER, title TEXT, status TEXT, deleted_at TEXT, archived_at TEXT);
            INSERT INTO tasks VALUES ('7d3c1a52-0000-4000-8000-000000000042', 42, '  Ship   the chips ', 'in_progress', NULL, NULL);
            INSERT INTO tasks VALUES ('7d3c1a52-0000-4000-8000-000000000007', 7, 'Finished', 'done', NULL, NULL);
            INSERT INTO tasks VALUES ('7d3c1a52-0000-4000-8000-000000000009', 9, 'Removed', 'inbox', '2026-10-01', NULL);
            INSERT INTO tasks VALUES ('7d3c1a52-0000-4000-8000-000000000011', 11, 'Shelved', 'todo', NULL, '2026-10-01');").unwrap();
        drop(c);
        let before = std::fs::read(&tasks).unwrap();
        assert_eq!(read_task("T42", &tasks).unwrap().unwrap(), json!({ "reference": "T42", "title": "Ship the chips", "status": "in_progress" }));
        assert_eq!(read_task("7d3c1a52-0000-4000-8000-000000000007", &tasks).unwrap().unwrap()["reference"], "T7");
        assert_eq!(read_task("T9", &tasks).unwrap().unwrap()["status"], "trashed");
        assert_eq!(read_task("T11", &tasks).unwrap().unwrap()["status"], "archived");
        assert!(read_task("T404", &tasks).unwrap().is_none());
        assert!(read_task("T42", &dir.path().join("missing.db")).is_err());
        assert_eq!(std::fs::read(&tasks).unwrap(), before, "a lookup never writes to CXTasks");

        let boards = dir.path().join("cxboards.db");
        let c = rusqlite::Connection::open(&boards).unwrap();
        c.execute_batch(r#"CREATE TABLE boards (id TEXT PRIMARY KEY, title TEXT NOT NULL, is_folder INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE trash (id TEXT PRIMARY KEY, board_id TEXT, kind TEXT NOT NULL, title TEXT NOT NULL, payload TEXT NOT NULL);
            INSERT INTO boards VALUES ('b_0000000001', '  Session   plan ', 0), ('b_0000000002', 'Kendrick', 1);
            INSERT INTO trash VALUES ('t_1', NULL, 'board', 'Old', '{"boards":[{"id":"b_0000000003","title":"Old folder"},{"id":"b_0000000004","title":"Nested idea"}]}');
            INSERT INTO trash VALUES ('t_2', 'b_0000000001', 'card', 'A card', '{"cards":[{"id":"b_0000000005"}]}');"#).unwrap();
        drop(c);
        assert_eq!(read_board("b_0000000001", &boards).unwrap().unwrap(), json!({ "title": "Session plan", "status": "board" }));
        assert_eq!(read_board("b_0000000002", &boards).unwrap().unwrap()["status"], "folder");
        assert_eq!(read_board("b_0000000004", &boards).unwrap().unwrap(), json!({ "title": "Nested idea", "status": "trashed" }));
        assert!(read_board("b_0000000005", &boards).unwrap().is_none(), "only trashed boards count");
        assert!(read_board("b_0000000001", &dir.path().join("missing.db")).is_err());
    }

    #[test]
    fn txt_titles_come_from_txt_mcp_resolve() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("txt.app");
        let bin = app.join("Contents/MacOS");
        std::fs::create_dir_all(&bin).unwrap();
        let script = bin.join("txt-mcp");
        std::fs::write(&script, "#!/bin/sh\n[ \"$1\" = resolve ] || exit 9\n[ \"$2\" = known ] && echo '{\"id\":\"known\",\"title\":\"  Grocery   run \",\"path\":\"/x\"}' && exit 0\nexit 2\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(read_txt_note("known", &app).unwrap().unwrap(), json!({ "title": "Grocery run" }));
        assert!(read_txt_note("gone", &app).unwrap().is_none());
    }

    #[test]
    fn opening_routes_to_the_right_app() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("launches");
        let doc = dir.path().join("Plan.md");
        std::fs::write(&doc, "# Plan").unwrap();
        std::env::set_var("MARGIN_LINK_LOG", &log);
        std::env::set_var("MARGIN_LINK_APPS", "onyx=/A/Onyx.app,obsidian=/A/Obsidian.app,cxtasks=/A/CXTasks.app,cxboards=/A/CXBoards.app,txt=/A/txt.app");
        let path = doc.to_string_lossy().to_string();
        open(&path, None).unwrap();
        open(&path, Some("obsidian")).unwrap();
        open("T42", None).unwrap();
        open("cxboards://b/b_7060324397", None).unwrap();
        open("https://example.com", None).unwrap();
        assert!(open("margin://note/12345678-1234-4234-9234-123456789012", None).is_err());
        assert!(open(&path, Some("finder")).is_err());
        assert!(open(&format!("{}/missing.md", dir.path().display()), None).unwrap_err().contains("moved"));
        let lines: Vec<String> = std::fs::read_to_string(&log).unwrap().lines().map(Into::into).collect();
        assert_eq!(lines[0], format!("/A/Onyx.app\t{path}"));
        assert_eq!(lines[1], format!("/A/Obsidian.app\tobsidian://open?path={}", encode_component(&path)));
        assert_eq!(lines[2], "/A/CXTasks.app\tcxtasks://task/T42");
        assert_eq!(lines[3], "/A/CXBoards.app\tcxboards://b/b_7060324397");
        assert_eq!(lines[4], "external\thttps://example.com");
        std::env::remove_var("MARGIN_LINK_LOG");
        std::env::remove_var("MARGIN_LINK_APPS");
    }
}
