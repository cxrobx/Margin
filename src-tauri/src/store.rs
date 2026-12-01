//! The notebook store: `notes.json` in the data folder, its backups, history
//! and attachments. A port of `shared/store.mjs` that the app, `margin-mcp`
//! and the Alfred capture all share.
//!
//! Writers take the same lock as the Electron builds (`proper-lockfile`'s
//! `notes.json.lock` directory, stale after 15 s, its mtime refreshed while
//! held), so a Rust and a Node process never write over each other.

use crate::folders::{self, can_place, children_of, descendant_ids, move_item, order_notes, order_tabs, sort_folders, unique_name, validate_folder_tree, with_dividers};
use crate::model::*;
use serde_json::{json, Map, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

pub const CONFLICT: &str = "This note changed in another app. Reload the latest version before saving. Your draft has been preserved.";

#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub message: String,
    pub conflict: bool,
}
impl Error {
    pub fn conflict() -> Self {
        Error { message: CONFLICT.into(), conflict: true }
    }
}
impl From<String> for Error {
    fn from(message: String) -> Self {
        Error { message, conflict: false }
    }
}
impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Error { message: message.into(), conflict: false }
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error { message: e.to_string(), conflict: false }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
pub type R<T> = Result<T, Error>;

pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MARGIN_DATA_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    let home = dirs::home_dir().expect("home folder");
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Margin Notes")
    } else {
        home.join(".local/share/margin-notes")
    }
}

pub fn mime_for(ext: &str) -> &'static str {
    match ext {
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        ".pdf" => "application/pdf",
        ".txt" => "text/plain",
        ".md" => "text/markdown",
        ".json" => "application/json",
        _ => "application/octet-stream",
    }
}

/// `path.extname(file).toLowerCase()` with anything but `[a-z0-9.]` removed, at most 16 characters.
pub fn safe_ext(name: &str) -> String {
    let base = Path::new(name).file_name().and_then(|n| n.to_str()).unwrap_or("");
    let ext = match base.rfind('.') {
        Some(0) | None => "",
        Some(i) => &base[i..],
    };
    ext.to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '.').take(16).collect()
}

fn fresh_notebook() -> Notebook {
    let folder = |id: &str, name: &str, color: &str| Folder { id: id.into(), name: name.into(), color: color.into(), parent_id: None, icon: None, icon_color: None };
    Notebook {
        notebook_id: new_id(),
        folders: vec![folder("inbox", "Inbox", "paper"), folder("work", "Work", "sage"), folder("personal", "Personal", "rose")],
        dividers: vec![],
        section_appearances: SectionAppearances::default(),
        notes: vec![],
        note_order: vec![],
        tab_order: vec![],
        activity: vec![],
    }
}

fn fresh_state() -> State {
    State {
        notebook: fresh_notebook(),
        version: 1,
        revision: 0,
        settings: serde_json::from_value(json!({ "alwaysOnTop": true, "hotEdge": false, "edge": "right", "theme": "light" })).unwrap(),
        demo: None,
        themes: vec![],
        vault_theme: VaultTheme::default(),
    }
}

/// A note as `createNoteSchema` would make it from `input`, plus its identity.
pub fn new_note(input: &NoteInput) -> Note {
    let at = now();
    Note {
        title: input.title.clone(),
        body: input.body.clone(),
        folder_id: input.folder_id.clone(),
        color: input.color.clone(),
        icon: input.icon.clone(),
        icon_color: input.icon_color.clone(),
        kind: input.kind.clone(),
        pinned: input.pinned,
        body_height: input.body_height,
        source: input.source.clone(),
        id: new_id(),
        collapsed: false,
        revision: 1,
        attachments: vec![],
        created_at: at.clone(),
        updated_at: at,
        deleted_at: None,
    }
}

fn demo_notebook() -> Notebook {
    let mut nb = fresh_notebook();
    let seeds = [
        json!({ "title": "A little room for your thoughts", "body": "Welcome to **Margin**. A quiet place for the things you want to keep close.\n\nCapture a thought, make a list, or let your assistant leave something here. It’s all saved on this Mac.", "pinned": true, "color": "sage" }),
        json!({ "title": "Make yourself at home", "body": "- [ ] Capture your first thought\n- [ ] Create a folder for a project\n- [ ] Connect Codex or Claude\n\nUse **⌘ ⇧ Space** to bring Margin into view from any app.", "kind": "checklist", "color": "sand" }),
        json!({ "title": "Your assistant has a place here", "body": "Open **Connect assistants** below for the MCP setup. Then try:\n\n> Add a note to Margin with the key decisions from this conversation.\n\nYour notes stay local. The assistant can add text, tasks, links, code, and attachments.", "color": "lavender", "folderId": "work" }),
        json!({ "title": "Keep the useful bits", "body": "A link, a snippet, a small idea.\n\nUse the **+** button to capture it. Pin what matters, and fold longer notes when you need a little space.", "color": "paper", "folderId": "personal" }),
        json!({ "title": "A useful snippet", "body": "```js\nconst thought = {\n  title: \"Keep the useful bits\",\n  source: \"Codex\"\n};\n```", "kind": "code", "color": "sky", "folderId": "work" }),
        json!({ "title": "A link worth keeping", "body": "[Model Context Protocol](https://modelcontextprotocol.io)\n\nA place to revisit when connecting your assistant.", "kind": "link", "color": "rose", "folderId": "personal" }),
    ];
    for mut seed in seeds {
        seed["source"] = json!("Demo");
        nb.notes.push(new_note(&NoteInput::parse(&seed).unwrap()));
    }
    nb
}

// ---------- inputs (createNoteSchema / updateNoteSchema) ----------

fn object<'a>(v: &'a Value, allowed: &[&str]) -> R<&'a Map<String, Value>> {
    let o = v.as_object().ok_or("Expected an object.")?;
    if let Some(k) = o.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(format!("Unrecognized key: \"{k}\"").into());
    }
    Ok(o)
}

fn string(v: &Value, name: &str) -> R<String> {
    v.as_str().map(str::to_string).ok_or_else(|| format!("{name} must be text.").into())
}
fn boolean(v: &Value, name: &str) -> R<bool> {
    v.as_bool().ok_or_else(|| format!("{name} must be true or false.").into())
}
fn nullable_string(v: &Value, name: &str) -> R<Option<String>> {
    if v.is_null() {
        Ok(None)
    } else {
        string(v, name).map(Some)
    }
}
pub fn integer(v: &Value, name: &str) -> R<i64> {
    v.as_i64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9e15).map(|f| f as i64)).ok_or_else(|| format!("{name} must be a whole number.").into())
}
fn nullable_height(v: &Value) -> R<Option<i64>> {
    if v.is_null() {
        return Ok(None);
    }
    let h = integer(v, "bodyHeight")?;
    valid_body_height(Some(h))?;
    Ok(Some(h))
}
fn source_of(v: &Value) -> R<String> {
    let s = js_trim(&string(v, "source")?).to_string();
    valid_source(&s)?;
    Ok(s)
}

#[derive(Debug, Clone)]
pub struct NoteInput {
    pub title: String,
    pub body: String,
    pub folder_id: String,
    pub color: String,
    pub icon: Option<String>,
    pub icon_color: Option<String>,
    pub kind: String,
    pub pinned: bool,
    pub body_height: Option<i64>,
    pub source: String,
}

pub const CREATE_KEYS: [&str; 10] = ["title", "body", "folderId", "color", "icon", "iconColor", "kind", "pinned", "bodyHeight", "source"];

impl NoteInput {
    pub fn parse(v: &Value) -> R<NoteInput> {
        let o = object(v, &CREATE_KEYS)?;
        let get = |k: &str| o.get(k).filter(|v| !v.is_null() || ["icon", "iconColor", "bodyHeight"].contains(&k));
        let mut n = NoteInput { title: String::new(), body: String::new(), folder_id: "inbox".into(), color: "paper".into(), icon: None, icon_color: None, kind: "note".into(), pinned: false, body_height: None, source: "You".into() };
        if let Some(v) = get("title") {
            n.title = js_trim(&string(v, "title")?).to_string();
            valid_title(&n.title)?;
        }
        if let Some(v) = get("body") {
            n.body = string(v, "body")?;
            valid_body(&n.body)?;
        }
        if let Some(v) = get("folderId") {
            n.folder_id = string(v, "folderId")?;
        }
        if let Some(v) = get("color") {
            n.color = string(v, "color")?;
            valid_color(&n.color)?;
        }
        if let Some(v) = get("icon") {
            n.icon = nullable_string(v, "icon")?;
            valid_icon(&n.icon)?;
        }
        if let Some(v) = get("iconColor") {
            n.icon_color = nullable_string(v, "iconColor")?;
            valid_icon_color(&n.icon_color)?;
        }
        if let Some(v) = get("kind") {
            n.kind = string(v, "kind")?;
            valid_kind(&n.kind)?;
        }
        if let Some(v) = get("pinned") {
            n.pinned = boolean(v, "pinned")?;
        }
        if let Some(v) = get("bodyHeight") {
            n.body_height = nullable_height(v)?;
        }
        if let Some(v) = get("source") {
            n.source = source_of(v)?;
        }
        Ok(n)
    }
}

/// The supplied fields of an update, already validated. `expectedRevision`
/// is taken out separately, as the store does.
#[derive(Debug, Clone, Default)]
pub struct NotePatch {
    pub fields: Map<String, Value>,
    pub expected_revision: Option<u64>,
}

pub const UPDATE_KEYS: [&str; 12] = ["title", "body", "folderId", "color", "kind", "pinned", "icon", "iconColor", "bodyHeight", "collapsed", "expectedRevision", "source"];

impl NotePatch {
    pub fn parse(v: &Value) -> R<NotePatch> {
        let o = object(v, &UPDATE_KEYS)?;
        let mut p = NotePatch::default();
        for (k, v) in o {
            // zod's .optional() accepts an explicit undefined, which JSON sends as nothing; null is only valid where nullable.
            let value = match k.as_str() {
                "title" => {
                    let t = js_trim(&string(v, k)?).to_string();
                    valid_title(&t)?;
                    json!(t)
                }
                "body" => {
                    let b = string(v, k)?;
                    valid_body(&b)?;
                    json!(b)
                }
                "folderId" => json!(string(v, k)?),
                "color" => {
                    let c = string(v, k)?;
                    valid_color(&c)?;
                    json!(c)
                }
                "kind" => {
                    let c = string(v, k)?;
                    valid_kind(&c)?;
                    json!(c)
                }
                "pinned" | "collapsed" => json!(boolean(v, k)?),
                "icon" => {
                    let i = nullable_string(v, k)?;
                    valid_icon(&i)?;
                    json!(i)
                }
                "iconColor" => {
                    let i = nullable_string(v, k)?;
                    valid_icon_color(&i)?;
                    json!(i)
                }
                "bodyHeight" => json!(nullable_height(v)?),
                "source" => json!(source_of(v)?),
                "expectedRevision" => {
                    let r = integer(v, k)?;
                    if r < 1 {
                        return Err("expectedRevision must be positive.".into());
                    }
                    p.expected_revision = Some(r as u64);
                    continue;
                }
                _ => unreachable!(),
            };
            p.fields.insert(k.clone(), value);
        }
        Ok(p)
    }
}

fn note_field(note: &Note, key: &str) -> Value {
    match key {
        "title" => json!(note.title),
        "body" => json!(note.body),
        "folderId" => json!(note.folder_id),
        "color" => json!(note.color),
        "kind" => json!(note.kind),
        "pinned" => json!(note.pinned),
        "icon" => json!(note.icon),
        "iconColor" => json!(note.icon_color),
        "bodyHeight" => json!(note.body_height),
        "collapsed" => json!(note.collapsed),
        "source" => json!(note.source),
        "attachments" => serde_json::to_value(&note.attachments).unwrap(),
        _ => Value::Null,
    }
}

fn set_field(note: &mut Note, key: &str, v: &Value) {
    let s = || v.as_str().unwrap_or_default().to_string();
    match key {
        "title" => note.title = s(),
        "body" => note.body = s(),
        "folderId" => note.folder_id = s(),
        "color" => note.color = s(),
        "kind" => note.kind = s(),
        "pinned" => note.pinned = v.as_bool().unwrap_or(false),
        "collapsed" => note.collapsed = v.as_bool().unwrap_or(false),
        "icon" => note.icon = v.as_str().map(Into::into),
        "iconColor" => note.icon_color = v.as_str().map(Into::into),
        "bodyHeight" => note.body_height = v.as_i64(),
        "source" => note.source = s(),
        _ => {}
    }
}

#[derive(Debug, Clone, Default)]
pub struct ListOptions {
    pub query: String,
    pub folder_id: Option<String>,
    pub include_subfolders: bool,
    pub pinned: Option<bool>,
    pub deleted: bool,
    pub limit: usize,
    pub offset: usize,
}
impl ListOptions {
    pub fn new() -> Self {
        ListOptions { include_subfolders: true, limit: 100, ..Default::default() }
    }
}

pub struct Listed {
    pub notes: Vec<Note>,
    pub total: usize,
    pub demo_mode: bool,
}

// ---------- the lock ----------

struct Lock {
    dir: PathBuf,
    /// The lock directory this holder created. Another process's lock at the
    /// same path has another inode, and is never refreshed or removed here.
    ino: u64,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Rename `from` to `to` only if nothing is at `to` (no silent replace).
#[cfg(target_os = "macos")]
fn restore_exclusive(from: &Path, to: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let (Ok(f), Ok(t)) = (std::ffi::CString::new(from.as_os_str().as_bytes()), std::ffi::CString::new(to.as_os_str().as_bytes())) else { return false };
    unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) == 0 }
}
#[cfg(not(target_os = "macos"))]
fn restore_exclusive(from: &Path, to: &Path) -> bool {
    !to.exists() && fs::rename(from, to).is_ok()
}

fn dir_ino(dir: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(dir).ok().map(|m| m.ino())
}

impl Lock {
    const STALE: Duration = Duration::from_secs(15);

    /// Take a stale lock out of the way atomically: rename it aside, so of
    /// two waiters that both judged it stale only one moves it, and the other
    /// finds nothing (or the winner's fresh lock, which it puts back).
    fn evict(dir: &Path, judged: u64) {
        let aside = PathBuf::from(format!("{}.stale-{}", dir.display(), new_id()));
        if fs::rename(dir, &aside).is_err() {
            return;
        }
        if dir_ino(&aside) == Some(judged) {
            let _ = fs::remove_dir(&aside);
        } else if !restore_exclusive(&aside, dir) {
            // We moved a lock taken after our check, and the path was claimed again
            // before we could put it back. Nothing to restore it to.
            let _ = fs::remove_dir(&aside);
        }
    }

    fn acquire(file: &Path) -> R<Lock> {
        let dir = PathBuf::from(format!("{}.lock", file.display()));
        let mut attempt = 0u32;
        let ino = loop {
            match fs::create_dir(&dir) {
                Ok(()) => break dir_ino(&dir).ok_or("The notebook lock vanished.")?,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    use std::os::unix::fs::MetadataExt;
                    let seen = fs::metadata(&dir).ok().and_then(|m| Some((m.ino(), m.modified().ok()?)));
                    if let Some((judged, modified)) = seen {
                        if SystemTime::now().duration_since(modified).unwrap_or_default() > Self::STALE {
                            Self::evict(&dir, judged);
                            continue;
                        }
                    }
                    attempt += 1;
                    if attempt > 40 {
                        return Err("The notebook is busy. Try again in a moment.".into());
                    }
                    let base = (25.0 * 1.6f64.powi(attempt as i32 - 1)).min(250.0);
                    let jitter = 1.0 + (uuid::Uuid::new_v4().as_bytes()[0] as f64 / 255.0);
                    std::thread::sleep(Duration::from_millis((base * jitter).min(250.0) as u64));
                }
                Err(e) => return Err(e.into()),
            }
        };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (flag, path) = (stop.clone(), dir.clone());
        // Keep the lock fresh while it is held, as proper-lockfile does, so a long
        // write (a big import) is never taken for a crashed holder.
        std::thread::spawn(move || {
            let mut waited = Duration::ZERO;
            while !flag.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(100));
                waited += Duration::from_millis(100);
                if waited >= Duration::from_secs(3) {
                    waited = Duration::ZERO;
                    if dir_ino(&path) == Some(ino) {
                        let _ = filetime::set_file_mtime(&path, filetime::FileTime::now());
                    }
                }
            }
        });
        Ok(Lock { dir, ino, stop })
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        // Only our own lock: if we stalled past STALE and someone evicted us,
        // the directory there now is theirs.
        if dir_ino(&self.dir) == Some(self.ino) {
            let _ = fs::remove_dir(&self.dir);
        }
    }
}

// ---------- the store ----------

pub struct Store {
    pub dir: PathBuf,
    pub file: PathBuf,
    /// Writers in this process queue for the turn; the file lock then
    /// serializes processes, so many MCP sessions never race for it.
    queue: Mutex<()>,
}

fn private_dir(p: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(p)
}

/// Write `bytes` to a new file that must not exist yet, readable only by the user.
pub fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Replace `path` atomically through a temporary file beside it.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = PathBuf::from(format!("{}.{}.tmp", path.display(), new_id()));
    let result = write_new(&temp, bytes).and_then(|_| fs::rename(&temp, path));
    let _ = fs::remove_file(&temp);
    result
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Store {
        let dir: PathBuf = dir.into();
        let dir = if dir.is_absolute() { dir } else { std::env::current_dir().unwrap().join(dir) };
        Store { file: dir.join("notes.json"), dir, queue: Mutex::new(()) }
    }

    pub fn open(dir: impl Into<PathBuf>) -> R<Store> {
        let store = Store::new(dir);
        store.init()?;
        Ok(store)
    }

    pub fn init(&self) -> R<()> {
        private_dir(&self.dir)?;
        private_dir(&self.dir.join("attachments"))?;
        private_dir(&self.dir.join("backups"))?;
        // A notebook that has saved before has backups; only that one can be
        // mid-sync. A first launch creates its notebook without waiting.
        let waits = if fs::read_dir(self.dir.join("backups"))?.next().is_some() { 40 } else { 0 };
        self.with_lock(|| match self.read_waiting(waits) {
            Ok(_) => Ok(()),
            Err(_) if !self.file.exists() => self.write(&fresh_state(), false),
            Err(e) => Err(e),
        })
    }

    pub fn with_lock<T>(&self, f: impl FnOnce() -> R<T>) -> R<T> {
        let _turn = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let _lock = Lock::acquire(&self.file)?;
        f()
    }

    pub fn read(&self) -> R<State> {
        self.read_waiting(40)
    }

    fn read_waiting(&self, waits: u32) -> R<State> {
        // Syncthing, which keeps this folder in step across Macs, moves the
        // old notes.json into its version archive a moment before renaming
        // the new one in. Wait out that gap rather than report it, or start
        // a fresh notebook in its place.
        let mut tries = 0;
        let text = loop {
            match fs::read_to_string(&self.file) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && tries < waits => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                other => break other?,
            }
        };
        parse_state(&text).map_err(|e| format!("Cannot read notes.json. Your data has not been replaced. Check backups in {}. {e}", self.dir.join("backups").display()).into())
    }

    pub fn write(&self, state: &State, backup: bool) -> R<()> {
        validate_state(state)?;
        validate_folder_tree(&state.folders)?;
        if backup {
            let backups = self.dir.join("backups");
            let name = format!("{}-{}-{}.json", chrono::Utc::now().timestamp_millis(), state.revision, &new_id()[..6]);
            fs::copy(&self.file, backups.join(name))?;
            let mut names: Vec<String> = fs::read_dir(&backups)?.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.ends_with(".json")).collect();
            names.sort();
            let keep = names.len().saturating_sub(40);
            for name in &names[..keep] {
                let _ = fs::remove_file(backups.join(name));
            }
        }
        let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
        atomic_write(&self.file, text.as_bytes())?;
        Ok(())
    }

    /// Read, change and save under the lock, recording note history and
    /// bumping the notebook revision. `f` sees the store, for file work.
    pub fn mutate<T>(&self, f: impl FnOnce(&Store, &mut State) -> R<T>) -> R<T> {
        self.with_lock(|| {
            let mut state = self.read()?;
            let previous = state.clone();
            let result = f(self, &mut state)?;
            crate::features::record_note_history(self, &previous, &state)?;
            state.revision += 1;
            self.write(&state, true)?;
            Ok(result)
        })
    }

    pub fn event(state: &mut State, action: &str, title: String, source: &str) {
        state.activity.insert(0, Activity { id: new_id(), action: action.into(), title, source: source.into(), at: now() });
        state.activity.truncate(50);
    }

    fn note_event(state: &mut State, action: &str, note: &Note, source: &str) {
        let title = note_label(&note.title, &note.body);
        Self::event(state, action, title, source);
    }

    pub fn find<'a>(state: &'a State, id: &str, allow_deleted: bool) -> R<&'a Note> {
        state.notes.iter().find(|n| n.id == id && (allow_deleted || n.deleted_at.is_none())).ok_or_else(|| "Note not found. Use list_notes to get a current note ID.".into())
    }
    pub fn find_mut<'a>(state: &'a mut State, id: &str, allow_deleted: bool) -> R<&'a mut Note> {
        state.notebook.notes.iter_mut().find(|n| n.id == id && (allow_deleted || n.deleted_at.is_none())).ok_or_else(|| "Note not found. Use list_notes to get a current note ID.".into())
    }
    pub fn folder(state: &State, id: &str) -> R<()> {
        if state.folders.iter().any(|f| f.id == id) {
            Ok(())
        } else {
            Err("Folder not found. Use list_folders to get a current folder ID.".into())
        }
    }
    /// Notes and section dividers share noteOrder so a divider keeps its place among the notes.
    fn item_order(state: &State) -> Vec<String> {
        let notes: Vec<String> = order_notes(&state.notes, &state.note_order).iter().map(|n| n.id.clone()).collect();
        with_dividers(&notes, &state.dividers, &state.note_order)
    }
    pub fn check_revision(note: &Note, expected: Option<u64>) -> R<()> {
        match expected {
            Some(r) if r != note.revision => Err(Error::conflict()),
            _ => Ok(()),
        }
    }
    pub fn touch(note: &mut Note) {
        note.updated_at = now();
        note.revision += 1;
    }

    pub fn set_demo_mode(&self, enabled: bool) -> R<Value> {
        self.mutate(|_, state| {
            if enabled && state.demo.is_none() {
                let normal = state.notebook.clone();
                state.notebook = demo_notebook();
                state.demo = Some(Demo { started_at: now(), normal });
            } else if !enabled {
                if let Some(demo) = state.demo.take() {
                    state.notebook = demo.normal;
                }
            }
            Ok(json!({ "demoMode": state.demo.is_some(), "notebookId": state.notebook_id }))
        })
    }

    pub fn reset_notebook(&self, expected_revision: Option<u64>) -> R<Value> {
        self.mutate(|_, state| {
            if state.demo.is_some() {
                return Err("Leave demo mode before resetting your regular notebook.".into());
            }
            if Some(state.revision) != expected_revision {
                return Err("Your notebook changed. Review it before resetting.".into());
            }
            let removed = state.notes.len();
            // write() backs up the entire previous notebook before replacing it.
            state.notebook = fresh_notebook();
            Ok(json!({ "removedNotes": removed, "notebookId": state.notebook_id }))
        })
    }

    pub fn list(&self, o: &ListOptions) -> R<Listed> {
        let state = self.read()?;
        let q = js_trim(&o.query).to_lowercase();
        let folders = o.folder_id.as_ref().map(|id| if o.include_subfolders { descendant_ids(&state.folders, id) } else { std::collections::HashSet::from([id.clone()]) });
        let matching: Vec<&Note> = state
            .notes
            .iter()
            .filter(|n| n.deleted_at.is_some() == o.deleted)
            .filter(|n| folders.as_ref().is_none_or(|f| f.contains(&n.folder_id)))
            .filter(|n| o.pinned.is_none_or(|p| n.pinned == p))
            .filter(|n| q.is_empty() || format!("{}\n{}\n{}", n.title, n.body, n.attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(" ")).to_lowercase().contains(&q))
            .collect();
        let total = matching.len();
        let notes = order_notes(matching, &state.note_order).into_iter().skip(o.offset).take(o.limit).cloned().collect();
        Ok(Listed { notes, total, demo_mode: state.demo.is_some() })
    }

    pub fn get(&self, id: &str) -> R<Note> {
        Self::find(&self.read()?, id, false).cloned()
    }

    pub fn create(&self, input: &Value) -> R<Note> {
        let data = NoteInput::parse(input)?;
        self.create_input(data)
    }

    pub fn create_input(&self, data: NoteInput) -> R<Note> {
        self.mutate(|_, state| {
            Self::folder(state, &data.folder_id)?;
            let note = new_note(&data);
            state.notes.push(note.clone());
            if !state.note_order.is_empty() {
                state.note_order.insert(0, note.id.clone());
            }
            Self::note_event(state, "created", &note, &data.source);
            Ok(note)
        })
    }

    pub fn update(&self, id: &str, input: &Value) -> R<Note> {
        let patch = NotePatch::parse(input)?;
        self.mutate(|_, state| {
            let note = Self::find(state, id, false)?;
            Self::check_revision(note, patch.expected_revision)?;
            // Size changes keep the note's place in date order and its authorship.
            // Autosave can send unchanged content alongside the new display height.
            let height_only = patch.fields.contains_key("bodyHeight") && patch.fields.iter().all(|(k, v)| k == "bodyHeight" || k == "source" || &note_field(note, k) == v);
            if height_only {
                let note = Self::find_mut(state, id, false)?;
                note.body_height = patch.fields["bodyHeight"].as_i64();
                note.revision += 1;
                return Ok(note.clone());
            }
            if let Some(f) = patch.fields.get("folderId").and_then(Value::as_str) {
                Self::folder(state, f)?;
            }
            if patch.fields.get("pinned") == Some(&json!(true)) && !note.pinned && !state.note_order.is_empty() {
                let mut order = vec![id.to_string()];
                order.extend(state.note_order.iter().filter(|v| *v != id).cloned());
                state.note_order = order;
            }
            let note = Self::find_mut(state, id, false)?;
            for (k, v) in &patch.fields {
                set_field(note, k, v);
            }
            Self::touch(note);
            let note = note.clone();
            let source = patch.fields.get("source").and_then(Value::as_str).unwrap_or("You").to_string();
            Self::note_event(state, "updated", &note, &source);
            Ok(note)
        })
    }

    pub fn append(&self, id: &str, text: &str, source: &str) -> R<Note> {
        if js_trim(text).is_empty() {
            return Err("Input text cannot be empty.".into());
        }
        self.mutate(|_, state| {
            let note = Self::find_mut(state, id, false)?;
            note.source = source.into();
            if !note.body.is_empty() {
                note.body.push_str("\n\n");
            }
            note.body.push_str(text);
            Self::touch(note);
            let note = note.clone();
            Self::note_event(state, "added to", &note, source);
            Ok(note)
        })
    }

    pub fn toggle_task(&self, id: &str, line: i64, completed: bool, expected: Option<u64>, source: &str) -> R<Note> {
        self.mutate(|_, state| {
            let note = Self::find_mut(state, id, false)?;
            Self::check_revision(note, expected)?;
            let mut lines: Vec<String> = note.body.split('\n').map(Into::into).collect();
            let task = regex::Regex::new(r"^\s*[-*+] \[[ xX]\] ").unwrap();
            let at = usize::try_from(line).ok().filter(|l| lines.get(*l).is_some_and(|t| task.is_match(t)));
            let Some(at) = at else { return Err("Task not found at this line. Read the note again.".into()) };
            lines[at] = regex::Regex::new(r"\[[ xX]\]").unwrap().replace(&lines[at], if completed { "[x]" } else { "[ ]" }).into_owned();
            note.source = source.into();
            note.body = lines.join("\n");
            Self::touch(note);
            let note = note.clone();
            Self::note_event(state, "checked a task in", &note, source);
            Ok(note)
        })
    }

    pub fn trash(&self, id: &str, source: &str) -> R<Note> {
        self.mutate(|_, state| {
            let note = Self::find_mut(state, id, false)?;
            note.deleted_at = Some(now());
            Self::touch(note);
            let note = note.clone();
            Self::note_event(state, "moved to trash", &note, source);
            Ok(note)
        })
    }

    pub fn restore(&self, id: &str, source: &str) -> R<Note> {
        self.mutate(|_, state| {
            let note = Self::find_mut(state, id, true)?;
            note.deleted_at = None;
            Self::touch(note);
            let note = note.clone();
            Self::note_event(state, "restored", &note, source);
            Ok(note)
        })
    }

    pub fn reorder_note(&self, id: &str, target: &str, placement: &str) -> R<Vec<String>> {
        self.mutate(|_, state| {
            for v in [id, target] {
                if !state.dividers.iter().any(|d| d.id == v) {
                    Self::find(state, v, false)?;
                }
            }
            state.note_order = move_item(&Self::item_order(state), id, target, placement)?;
            Ok(state.note_order.clone())
        })
    }

    pub fn create_divider(&self, view: &str, label: &str, target: Option<&str>, placement: &str) -> R<Divider> {
        let clean = js_trim(label).to_string();
        if len16(&clean) > 80 {
            return Err("Section names may be up to 80 characters.".into());
        }
        self.mutate(|_, state| {
            if view != "all" {
                Self::folder(state, view)?;
            }
            let divider = Divider { id: new_id(), view: view.into(), label: clean.clone() };
            let mut ids = Self::item_order(state);
            if let Some(t) = target {
                if !ids.iter().any(|v| v == t) {
                    return Err("The note was removed. Try again.".into());
                }
            }
            state.dividers.push(divider.clone());
            ids.push(divider.id.clone());
            state.note_order = match target {
                None => ids,
                Some(t) => move_item(&ids, &divider.id, t, placement)?,
            };
            Ok(divider)
        })
    }

    pub fn rename_divider(&self, id: &str, label: &str) -> R<Divider> {
        let clean = js_trim(label).to_string();
        if len16(&clean) > 80 {
            return Err("Section names may be up to 80 characters.".into());
        }
        self.mutate(|_, state| {
            let d = state.notebook.dividers.iter_mut().find(|d| d.id == id).ok_or("This section was removed.")?;
            d.label = clean.clone();
            Ok(d.clone())
        })
    }

    pub fn delete_divider(&self, id: &str) -> R<Value> {
        self.mutate(|_, state| {
            if !state.dividers.iter().any(|d| d.id == id) {
                return Err("This section was removed.".into());
            }
            state.dividers.retain(|d| d.id != id);
            state.note_order.retain(|v| v != id);
            Ok(json!({ "id": id }))
        })
    }

    pub fn reorder_tab(&self, id: &str, target: &str, placement: &str) -> R<Vec<String>> {
        self.mutate(|_, state| {
            let parent = |x: &str| state.folders.iter().find(|f| f.id == x).and_then(|f| f.parent_id.clone());
            if parent(id) != parent(target) {
                return Err("Tabs can be reordered within their own row. Drag a folder onto another tab to move it.".into());
            }
            state.tab_order = move_item(&order_tabs(&state.folders, &state.tab_order), id, target, placement)?;
            let order = state.tab_order.clone();
            sort_folders(&mut state.notebook.folders, &order);
            Ok(order)
        })
    }

    pub fn create_folder(&self, name: &str, color: &str, parent: Option<&str>) -> R<Folder> {
        let clean = js_trim(name).to_string();
        if clean.is_empty() || len16(&clean) > 200 {
            return Err("Folder names must be between 1 and 200 characters.".into());
        }
        valid_color(color)?;
        self.mutate(|_, state| {
            if let Some(p) = parent {
                Self::folder(state, p)?;
                if !can_place(&state.folders, None, Some(p)) {
                    return Err("Folders nest up to three levels deep.".into());
                }
            }
            if children_of(&state.folders, parent).iter().any(|f| f.name.to_lowercase() == clean.to_lowercase()) {
                return Err("A folder with that name already exists here.".into());
            }
            let folder = Folder { id: new_id(), name: clean.clone(), color: color.into(), parent_id: parent.map(Into::into), icon: None, icon_color: None };
            state.folders.push(folder.clone());
            Ok(folder)
        })
    }

    pub fn set_section_appearance(&self, id: &str, input: &Value) -> R<Value> {
        let o = object(input, &["icon", "iconColor"])?;
        let appearance = Appearance {
            icon: o.get("icon").map(|v| nullable_string(v, "icon")).transpose()?.flatten(),
            icon_color: o.get("iconColor").map(|v| nullable_string(v, "iconColor")).transpose()?.flatten(),
        };
        valid_icon(&appearance.icon)?;
        valid_icon_color(&appearance.icon_color)?;
        self.mutate(|_, state| {
            let sections = &mut state.notebook.section_appearances;
            let slot = match id {
                "all" => Some(&mut sections.all),
                "pinned" => Some(&mut sections.pinned),
                "trash" => Some(&mut sections.trash),
                _ => None,
            };
            if let Some(slot) = slot {
                *slot = Some(appearance.clone());
                return Ok(serde_json::to_value(&appearance).unwrap());
            }
            Self::folder(state, id)?;
            let f = state.notebook.folders.iter_mut().find(|f| f.id == id).unwrap();
            f.icon = appearance.icon.clone();
            f.icon_color = appearance.icon_color.clone();
            Ok(serde_json::to_value(&*f).unwrap())
        })
    }

    /// Rename a folder and choose where it sits: `Some(None)` is the top level,
    /// and `None` leaves it where it is.
    pub fn update_folder(&self, id: &str, name: Option<&str>, parent: Option<Option<&str>>) -> R<Folder> {
        self.mutate(|_, state| Self::change_folder(state, id, name, parent))
    }

    fn change_folder(state: &mut State, id: &str, name: Option<&str>, parent: Option<Option<&str>>) -> R<Folder> {
        let folder = state.folders.iter().find(|f| f.id == id).filter(|_| id != "inbox").ok_or("The Inbox cannot be renamed or moved.")?;
        let current_parent = folder.parent_id.clone();
        let parent: Option<String> = match parent {
            None => current_parent.clone(),
            Some(p) => p.map(Into::into),
        };
        let clean = name.map(js_trim).unwrap_or("").to_string();
        if clean.is_empty() || len16(&clean) > 200 {
            return Err("Enter a valid folder name.".into());
        }
        if parent != current_parent {
            if let Some(p) = &parent {
                Self::folder(state, p)?;
            }
            if !can_place(&state.folders, Some(id), parent.as_deref()) {
                return Err("A folder cannot go inside itself, and folders nest up to three levels deep.".into());
            }
        }
        if children_of(&state.folders, parent.as_deref()).iter().any(|f| f.id != id && f.name.to_lowercase() == clean.to_lowercase()) {
            return Err("A folder with that name already exists here.".into());
        }
        let f = state.notebook.folders.iter_mut().find(|f| f.id == id).unwrap();
        f.name = clean;
        f.parent_id = parent;
        Ok(f.clone())
    }

    /// Reparent and place beside a destination sibling in one locked write.
    pub fn move_folder(&self, id: &str, parent: Option<&str>, target: Option<&str>, placement: &str) -> R<Folder> {
        self.mutate(|_, state| {
            let name = state.folders.iter().find(|f| f.id == id).map(|f| f.name.clone());
            let folder = Self::change_folder(state, id, name.as_deref(), Some(parent))?;
            if let Some(t) = target {
                let target_folder = state.folders.iter().find(|f| f.id == t);
                let fits = (t == "all" && parent.is_none()) || target_folder.is_some_and(|f| f.parent_id.as_deref() == parent);
                if t == id || !fits {
                    return Err("Choose a tab in the destination row.".into());
                }
                state.tab_order = move_item(&order_tabs(&state.folders, &state.tab_order), id, t, placement)?;
                let order = state.tab_order.clone();
                sort_folders(&mut state.notebook.folders, &order);
            }
            Ok(folder)
        })
    }

    /// A subfolder's notes, dividers and children move up into its parent. A
    /// top-level folder's notes move to the Inbox and its children become top-level.
    pub fn delete_folder(&self, id: &str) -> R<Value> {
        self.mutate(|_, state| {
            if id == "inbox" {
                return Err("The Inbox cannot be deleted.".into());
            }
            Self::folder(state, id)?;
            let folder = state.folders.iter().find(|f| f.id == id).unwrap().clone();
            let destination = folder.parent_id.clone().unwrap_or_else(|| "inbox".into());
            for note in state.notebook.notes.iter_mut().filter(|n| n.folder_id == id) {
                note.folder_id = destination.clone();
                Self::touch(note);
            }
            let removed: std::collections::HashSet<String> = if folder.parent_id.is_some() { Default::default() } else { state.dividers.iter().filter(|d| d.view == id).map(|d| d.id.clone()).collect() };
            state.dividers.retain(|d| !removed.contains(&d.id));
            for d in state.notebook.dividers.iter_mut().filter(|d| d.view == id) {
                // Only a subfolder's sections remain here; they move up with its notes.
                d.view = folder.parent_id.clone().unwrap_or_default();
            }
            state.note_order.retain(|v| !removed.contains(v));
            let child_ids: Vec<String> = children_of(&state.folders, Some(id)).iter().map(|f| f.id.clone()).collect();
            for child in child_ids {
                let siblings: Vec<Folder> = children_of(&state.folders, folder.parent_id.as_deref()).into_iter().filter(|f| f.id != folder.id).cloned().collect();
                let refs: Vec<&Folder> = siblings.iter().collect();
                let c = state.notebook.folders.iter_mut().find(|f| f.id == child).unwrap();
                c.name = unique_name(&refs, &c.name, &format!("from {}", folder.name));
                c.parent_id = folder.parent_id.clone();
            }
            state.folders.retain(|f| f.id != id);
            state.tab_order.retain(|v| v != id);
            Ok(json!({ "movedTo": destination }))
        })
    }

    pub fn set_settings(&self, patch: &Value) -> R<Settings> {
        let patch = patch.as_object().ok_or("Expected settings.")?.clone();
        self.mutate(|_, state| {
            let mut merged = serde_json::to_value(&state.settings).unwrap();
            for (k, v) in patch {
                merged[k] = v;
            }
            if let Some(o) = merged.as_object_mut() {
                o.remove("themeSaturation");
            }
            let settings: Settings = serde_json::from_value(merged).map_err(|e| e.to_string())?;
            validate_settings(&settings)?;
            if !BUILT_IN_THEMES.contains(&settings.theme_id.as_str()) && !state.themes.iter().any(|t| t.id == settings.theme_id) {
                return Err("Theme not found.".into());
            }
            if settings.vault_address != state.settings.vault_address {
                state.vault_theme = VaultTheme::default();
            }
            state.settings = settings.clone();
            Ok(settings)
        })
    }

    pub fn cache_vault_theme(&self, mut palette: Palette, address: &str) -> R<VaultTheme> {
        validate_palette(&palette)?;
        // Only palette changes need a write or backup, not every poll.
        self.with_lock(|| {
            let mut state = self.read()?;
            if state.settings.vault_address != address {
                return Ok(state.vault_theme);
            }
            let previous = state.vault_theme.palette.clone();
            // Keep captured colours during a partial Onyx outage. Never carry colours
            // from an older base palette or a different light/dark mode into this one.
            if let Some(prev) = &previous {
                if prev.mode == palette.mode && prev.revision == palette.revision {
                    if let Some(old) = &prev.decoration {
                        let new = palette.decoration.take().unwrap_or_default();
                        palette.decoration = Some(Decoration {
                            headings: new.headings.or(old.headings.clone()),
                            link: new.link.or(old.link),
                            folders: new.folders.or(old.folders.clone()),
                        });
                    }
                }
            }
            if previous.as_ref() == Some(&palette) {
                return Ok(state.vault_theme);
            }
            if palette.mode == "light" {
                state.vault_theme.variants.light = Some(palette.clone());
            } else {
                state.vault_theme.variants.dark = Some(palette.clone());
            }
            state.vault_theme.palette = Some(palette);
            state.revision += 1;
            self.write(&state, true)?;
            Ok(state.vault_theme)
        })
    }

    pub fn save_vault_theme(&self, name: &str, id: Option<&str>) -> R<SavedTheme> {
        self.mutate(|_, state| {
            let vault = state.vault_theme.clone();
            let Some(current) = vault.palette.clone() else { return Err("Connect to your vault before saving a theme.".into()) };
            let previous = match id {
                Some(id) => Some(state.themes.iter().find(|t| t.id == id).cloned().ok_or("Theme not found.")?),
                None => None,
            };
            let theme = SavedTheme {
                id: id.map(Into::into).unwrap_or_else(new_id),
                name: js_trim(name).to_string(),
                palettes: Variants {
                    light: vault.variants.light.clone().or_else(|| previous.as_ref().and_then(|p| p.palettes.light.clone())),
                    dark: vault.variants.dark.clone().or_else(|| previous.as_ref().and_then(|p| p.palettes.dark.clone())),
                },
                created_at: previous.as_ref().map(|p| p.created_at.clone()).unwrap_or_else(now),
            };
            let n = len16(&theme.name);
            if n == 0 || n > 80 {
                return Err("Theme names must be between 1 and 80 characters.".into());
            }
            if state.themes.iter().any(|t| t.id != theme.id && t.name.to_lowercase() == theme.name.to_lowercase()) || theme.name.to_lowercase() == "default" {
                return Err("Choose a different theme name.".into());
            }
            if previous.is_some() {
                for t in state.themes.iter_mut().filter(|t| t.id == theme.id) {
                    *t = theme.clone();
                }
            } else {
                state.themes.push(theme.clone());
            }
            state.settings.theme_id = theme.id.clone();
            state.settings.theme = current.mode.clone();
            Ok(theme)
        })
    }

    pub fn delete_theme(&self, id: &str) -> R<String> {
        self.mutate(|_, state| {
            if !state.themes.iter().any(|t| t.id == id) {
                return Err("Only a saved vault copy can be removed.".into());
            }
            state.themes.retain(|t| t.id != id);
            if state.settings.theme_id == id {
                state.settings.theme_id = "default".into();
            }
            Ok(id.to_string())
        })
    }

    pub fn attach(&self, id: &str, file: &str, source: &str) -> R<Note> {
        let path = Path::new(file);
        if !path.is_absolute() {
            return Err("Attachment paths must be absolute.".into());
        }
        let meta = fs::metadata(path)?;
        if !meta.is_file() {
            return Err("Only regular files can be attached.".into());
        }
        if meta.len() > MAX_ATTACHMENT_BYTES {
            return Err("Attachments are limited to 25 MB.".into());
        }
        let attachment_id = new_id();
        let ext = safe_ext(file);
        let attachment = Attachment {
            id: attachment_id.clone(),
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            filename: format!("{attachment_id}{ext}"),
            size: meta.len(),
            mime: mime_for(&ext).into(),
            inline: None,
        };
        let target = self.dir.join("attachments").join(&attachment.filename);
        fs::copy(path, &target)?;
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        let result = self.mutate(|_, state| {
            let note = Self::find_mut(state, id, false)?;
            note.attachments.push(attachment.clone());
            Self::touch(note);
            let note = note.clone();
            Self::note_event(state, "attached a file to", &note, source);
            Ok(note)
        });
        if result.is_err() {
            let _ = fs::remove_file(&target);
        }
        result
    }

    pub fn attachment_path(&self, id: &str) -> R<(PathBuf, String)> {
        let state = self.read()?;
        let a = state.notes.iter().flat_map(|n| &n.attachments).find(|a| a.id == id);
        match a {
            Some(a) if Path::new(&a.filename).file_name().and_then(|n| n.to_str()) == Some(a.filename.as_str()) => Ok((self.dir.join("attachments").join(&a.filename), a.mime.clone())),
            _ => Err("Attachment not found.".into()),
        }
    }

    pub fn attach_image(&self, id: &str, png: &[u8], name: Option<&str>, expected: Option<u64>) -> R<(Note, Attachment)> {
        if png.is_empty() || png.len() as u64 > MAX_ATTACHMENT_BYTES {
            return Err("Images are limited to 25 MB.".into());
        }
        if png.len() < 8 || png[..8] != [137, 80, 78, 71, 13, 10, 26, 10] {
            return Err("Couldn’t read the pasted image.".into());
        }
        let attachment_id = new_id();
        let label = name
            .map(|n| {
                let cleaned: String = n.chars().filter(|c| (*c as u32) > 0x1f).collect();
                let base = cleaned.rsplit('/').next().unwrap_or("").to_string();
                // path.parse(base).name: drop the last extension, unless the name starts with it.
                let stem = match base.rfind('.') {
                    Some(i) if i > 0 => base[..i].to_string(),
                    _ => base,
                };
                js_trim(&slice16(&stem, 180)).to_string()
            })
            .unwrap_or_default();
        let attachment = Attachment {
            id: attachment_id.clone(),
            name: format!("{}.png", if label.is_empty() { "Pasted image" } else { &label }),
            filename: format!("{attachment_id}.png"),
            size: png.len() as u64,
            mime: "image/png".into(),
            inline: Some(true),
        };
        let target = self.dir.join("attachments").join(&attachment.filename);
        write_new(&target, png)?;
        let result = self.mutate(|_, state| {
            let note = Self::find_mut(state, id, false)?;
            if Some(note.revision) != expected {
                return Err(Error::conflict());
            }
            note.attachments.push(attachment.clone());
            Self::touch(note);
            let note = note.clone();
            Self::note_event(state, "pasted an image into", &note, "You");
            Ok(note)
        });
        match result {
            Ok(note) => Ok((note, attachment)),
            Err(e) => {
                let _ = fs::remove_file(&target);
                Err(e)
            }
        }
    }
}

/// The folder list as `list_folders` reports it, with demo mode.
pub fn folders_value(state: &State) -> Value {
    json!({ "folders": state.folders, "demoMode": state.demo.is_some() })
}

pub use folders::folder_tree;

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.set_demo_mode(true).unwrap();
        (dir, store)
    }

    #[test]
    fn a_notebook_briefly_moved_aside_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let aside = dir.path().join("aside.json");
        fs::rename(&store.file, &aside).unwrap();
        let (file, back) = (store.file.clone(), aside.clone());
        let mover = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            fs::rename(back, file).unwrap();
        });
        assert!(store.read().is_ok());
        mover.join().unwrap();
    }

    #[test]
    fn editing_tasks_folders_search_and_trash_preserve_content() {
        let (_d, store) = fixture();
        let folder = store.create_folder("Project Atlas", "sky", None).unwrap();
        let note = store.create(&json!({ "title": "Launch plan", "folderId": folder.id, "body": "- [ ] Ship the beta\n\nReference: atlas", "source": "Codex" })).unwrap();
        let mut o = ListOptions::new();
        o.query = "atlas".into();
        o.folder_id = Some(folder.id.clone());
        assert_eq!(store.list(&o).unwrap().total, 1);
        let done = store.toggle_task(&note.id, 0, true, Some(note.revision), "You").unwrap();
        assert!(done.body.starts_with("- [x] Ship"));
        let stale = store.update(&note.id, &json!({ "body": "stale", "expectedRevision": note.revision })).unwrap_err();
        assert!(stale.conflict);
        assert_eq!(store.get(&note.id).unwrap().body, done.body);
        store.trash(&note.id, "You").unwrap();
        let mut q = ListOptions::new();
        q.query = "launch".into();
        assert_eq!(store.list(&q).unwrap().total, 0);
        q.deleted = true;
        assert_eq!(store.list(&q).unwrap().total, 1);
        store.restore(&note.id, "You").unwrap();
        store.delete_folder(&folder.id).unwrap();
        assert_eq!(store.get(&note.id).unwrap().folder_id, "inbox");
        assert!(store.delete_folder("inbox").unwrap_err().message.contains("cannot be deleted"));
    }

    #[test]
    fn concurrent_appends_from_threads_and_processes_lose_nothing() {
        let (dir, store) = fixture();
        let note = store.create(&json!({ "title": "Concurrent log" })).unwrap();
        let path = dir.path().to_path_buf();
        let workers: Vec<_> = (0..4)
            .map(|w| {
                let (path, id) = (path.clone(), note.id.clone());
                // Separate Store values stand in for separate processes: only the file lock orders them.
                std::thread::spawn(move || {
                    let s = Store::open(&path).unwrap();
                    for i in 0..8 {
                        s.append(&id, &format!("worker-{w}-{i}"), "Claude").unwrap();
                    }
                })
            })
            .collect();
        for w in workers {
            w.join().unwrap();
        }
        let saved = store.get(&note.id).unwrap();
        let entries: std::collections::HashSet<&str> = saved.body.split("\n\n").collect();
        assert_eq!(entries.len(), 32);
        assert_eq!(saved.revision, 33);
    }

    #[test]
    fn stale_locks_are_evicted_and_a_lock_is_only_released_by_its_owner() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.json");
        let lock = PathBuf::from(format!("{}.lock", file.display()));
        // A crashed holder's lock, 20 s old, is taken over.
        fs::create_dir(&lock).unwrap();
        filetime::set_file_mtime(&lock, filetime::FileTime::from_unix_time(chrono::Utc::now().timestamp() - 20, 0)).unwrap();
        let mine = Lock::acquire(&file).unwrap();
        assert!(lock.exists());
        // Someone evicts us (we stalled) and takes the lock; our release leaves theirs alone.
        fs::remove_dir(&lock).unwrap();
        fs::create_dir(&lock).unwrap();
        drop(mine);
        assert!(lock.exists(), "another holder's lock survives our drop");
        fs::remove_dir(&lock).unwrap();
        // A fresh lock is never evicted: the waiter gives up instead.
        let held = Lock::acquire(&file).unwrap();
        let ino = dir_ino(&lock);
        Lock::evict(&lock, 0);
        assert_eq!(dir_ino(&lock), ino, "a live lock moved aside by mistake is put back");
        drop(held);
        assert!(!lock.exists());
        assert!(fs::read_dir(dir.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().contains(".stale-")));
    }

    #[test]
    fn a_corrupt_file_is_never_overwritten() {
        let (dir, store) = fixture();
        let note = store.create(&json!({ "title": "Persistent", "body": "Keep this" })).unwrap();
        store.append(&note.id, "And this", "Assistant").unwrap();
        assert_eq!(Store::open(dir.path()).unwrap().get(&note.id).unwrap().body, "Keep this\n\nAnd this");
        fs::write(&store.file, "BROKEN DATA").unwrap();
        assert!(Store::open(dir.path()).err().unwrap().message.contains("has not been replaced"));
        assert_eq!(fs::read_to_string(&store.file).unwrap(), "BROKEN DATA");
    }

    #[test]
    fn attachments_are_local_copies() {
        let (dir, store) = fixture();
        let file = dir.path().join("original.txt");
        fs::write(&file, "a useful input").unwrap();
        let note = store.create(&json!({ "title": "Files" })).unwrap();
        let saved = store.attach(&note.id, file.to_str().unwrap(), "Codex").unwrap();
        fs::remove_file(&file).unwrap();
        let (path, mime) = store.attachment_path(&saved.attachments[0].id).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "a useful input");
        assert_eq!(mime, "text/plain");
        assert!(store.attachment_path("../../notes.json").is_err());
        assert!(store.attach(&note.id, "relative.txt", "You").unwrap_err().message.contains("absolute"));
    }

    #[test]
    fn height_only_updates_keep_dates_and_authorship() {
        let (_d, store) = fixture();
        let note = store.create(&json!({ "title": "Tall", "body": "x", "source": "Codex" })).unwrap();
        let resized = store.update(&note.id, &json!({ "bodyHeight": 300, "title": "Tall", "source": "You" })).unwrap();
        assert_eq!(resized.body_height, Some(300));
        assert_eq!(resized.updated_at, note.updated_at);
        assert_eq!(resized.source, "Codex");
        assert!(store.update(&note.id, &json!({ "bodyHeight": 10 })).is_err());
        assert!(store.update(&note.id, &json!({ "nope": 1 })).unwrap_err().message.contains("Unrecognized"));
    }

    #[test]
    fn demo_mode_keeps_the_regular_notebook_apart() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mine = store.create(&json!({ "title": "Mine" })).unwrap();
        store.set_demo_mode(true).unwrap();
        assert_eq!(store.list(&ListOptions::new()).unwrap().total, 6);
        store.set_demo_mode(false).unwrap();
        let listed = store.list(&ListOptions::new()).unwrap();
        assert_eq!(listed.total, 1);
        assert_eq!(listed.notes[0].id, mine.id);
        let rev = store.read().unwrap().revision;
        assert!(store.reset_notebook(Some(rev - 1)).is_err());
        assert_eq!(store.reset_notebook(Some(rev)).unwrap()["removedNotes"], 1);
    }

    #[test]
    fn folders_nest_and_move_with_their_contents() {
        let (_d, store) = fixture();
        let a = store.create_folder("A", "paper", None).unwrap();
        let b = store.create_folder("B", "paper", Some(&a.id)).unwrap();
        let c = store.create_folder("C", "paper", Some(&b.id)).unwrap();
        assert!(store.create_folder("D", "paper", Some(&c.id)).is_err());
        assert!(store.create_folder("b", "paper", Some(&a.id)).is_err(), "names are unique among siblings");
        assert!(store.move_folder(&a.id, Some(&c.id), None, "after").is_err());
        let moved = store.move_folder(&b.id, None, Some("all"), "after").unwrap();
        assert_eq!(moved.parent_id, None);
        let note = store.create(&json!({ "title": "in C", "folderId": c.id })).unwrap();
        store.delete_folder(&b.id).unwrap();
        let state = store.read().unwrap();
        assert_eq!(state.folders.iter().find(|f| f.id == c.id).unwrap().parent_id, None);
        assert_eq!(store.get(&note.id).unwrap().folder_id, c.id);
    }

    #[test]
    fn manual_order_and_dividers() {
        let (_d, store) = fixture();
        let notes = store.list(&ListOptions::new()).unwrap().notes;
        let (first, last) = (notes[0].clone(), notes.last().unwrap().clone());
        store.reorder_note(&last.id, &first.id, "before").unwrap();
        assert_eq!(store.list(&ListOptions::new()).unwrap().notes[0].id, last.id);
        assert_eq!(store.get(&last.id).unwrap(), last, "reordering changes no note");
        let d = store.create_divider("all", " Later ", Some(&first.id), "after").unwrap();
        assert_eq!(d.label, "Later");
        let order = store.read().unwrap().note_order.clone();
        assert_eq!(order.iter().position(|v| *v == d.id), order.iter().position(|v| *v == first.id).map(|i| i + 1));
        store.delete_divider(&d.id).unwrap();
        assert!(!store.read().unwrap().note_order.contains(&d.id));
    }

    #[test]
    fn pasted_images_are_inline_png_attachments() {
        let (_d, store) = fixture();
        let note = store.create(&json!({ "title": "Pics" })).unwrap();
        let png = [137u8, 80, 78, 71, 13, 10, 26, 10, 0, 0];
        assert!(store.attach_image(&note.id, &png, Some("shot.png"), Some(note.revision + 1)).unwrap_err().conflict);
        let (saved, a) = store.attach_image(&note.id, &png, Some("/tmp/screen shot.tiff"), Some(note.revision)).unwrap();
        assert_eq!(a.name, "screen shot.png");
        assert_eq!(a.inline, Some(true));
        assert_eq!(saved.attachments.len(), 1);
        assert!(store.attach_image(&note.id, b"GIF89a..", None, Some(saved.revision)).is_err());
    }

    #[test]
    fn settings_merge_and_validate() {
        let (_d, store) = fixture();
        let s = store.set_settings(&json!({ "edge": "left", "hotEdge": true })).unwrap();
        assert_eq!(s.edge, "left");
        assert!(store.set_settings(&json!({ "edge": "top" })).is_err());
        assert!(store.set_settings(&json!({ "themeId": new_id() })).unwrap_err().message.contains("Theme not found"));
        assert!(store.set_settings(&json!({ "vaultAddress": "http://example.com" })).is_err());
        assert!(store.set_settings(&json!({ "bogus": 1 })).is_err());
    }
}
