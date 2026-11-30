//! Note history, duplication, backups and Markdown import/export. A port of
//! `shared/notebook-features.mjs`, writing the same files in the same places.

use crate::folders::{descendant_ids, folder_tree, order_notes, validate_folder_tree, with_dividers};
use crate::model::*;
use crate::store::{atomic_write, mime_for, safe_ext, write_new, Store, R};
use base64::Engine;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const LIMIT: u64 = MAX_ATTACHMENT_BYTES;
const CONTENT_KEYS: [&str; 8] = ["title", "body", "folderId", "kind", "color", "icon", "iconColor", "attachments"];

fn backup_name(name: &str) -> bool {
    let parts: Vec<&str> = name.strip_suffix(".json").unwrap_or("").split('-').collect();
    parts.len() == 3 && parts[..2].iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) && !parts[2].is_empty() && parts[2].bytes().all(|b| matches!(b, b'a'..=b'f' | b'0'..=b'9'))
}
pub fn is_backup_name(name: &str) -> bool {
    backup_name(name)
}

pub fn attachment_url(id: &str) -> String {
    format!("margin://attachment/{id}")
}

fn attachment_re() -> regex::Regex {
    regex::Regex::new(r"margin://attachment/([a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12})").unwrap()
}

pub fn replace_attachment_urls(body: &str, replacements: &HashMap<String, String>) -> String {
    attachment_re().replace_all(body, |c: &regex::Captures| replacements.get(&c[1]).cloned().unwrap_or_else(|| c[0].to_string())).into_owned()
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub revision: u64,
    pub saved_at: String,
    pub source: String,
    pub note: Note,
}

fn snapshot(note: &Note) -> Version {
    Version { revision: note.revision, saved_at: note.updated_at.clone(), source: note.source.clone(), note: note.clone() }
}

fn history_file(store: &Store, notebook: &str, id: &str) -> R<PathBuf> {
    let ok_notebook = !notebook.is_empty() && notebook.len() <= 80 && notebook.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !is_uuid(id) || !ok_notebook {
        return Err("Invalid note identity.".into());
    }
    Ok(store.dir.join("history").join(notebook).join(format!("{id}.json")))
}

fn read_history(file: &Path) -> R<Vec<Version>> {
    match fs::read_to_string(file) {
        Ok(text) => {
            let entries: Vec<Version> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            for e in &entries {
                validate_note(&e.note)?;
            }
            Ok(entries)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}

fn atomic_json(file: &Path, data: &impl serde::Serialize) -> R<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(file.parent().unwrap())?;
    atomic_write(file, serde_json::to_string(data).map_err(|e| e.to_string())?.as_bytes())?;
    Ok(())
}

fn content(note: &Note) -> Vec<Value> {
    let v = serde_json::to_value(note).unwrap();
    CONTENT_KEYS.iter().map(|k| v.get(*k).cloned().unwrap_or(Value::Null)).collect()
}

pub fn record_note_history(store: &Store, before: &State, after: &State) -> R<()> {
    if before.notebook_id != after.notebook_id {
        return Ok(());
    }
    let next: HashMap<&str, &Note> = after.notes.iter().map(|n| (n.id.as_str(), n)).collect();
    for note in &before.notes {
        let Some(changed) = next.get(note.id.as_str()) else { continue };
        if content(note) == content(changed) {
            continue;
        }
        let file = history_file(store, &before.notebook_id, &note.id)?;
        let mut entries = read_history(&file)?;
        if !entries.iter().any(|e| e.revision == note.revision) {
            entries.insert(0, snapshot(note));
        }
        entries.truncate(100);
        atomic_json(&file, &entries)?;
    }
    Ok(())
}

fn backup_names(store: &Store) -> R<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(store.dir.join("backups"))?.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| backup_name(n)).collect();
    names.sort();
    names.reverse();
    Ok(names)
}

pub fn note_history(store: &Store, id: &str) -> R<Vec<Version>> {
    let state = store.read()?;
    let current = Store::find(&state, id, true)?.clone();
    let mut entries = read_history(&history_file(store, &state.notebook_id, id)?)?;
    // Bring existing versions into the history viewer from pre-feature backups.
    for name in backup_names(store)? {
        let Ok(text) = fs::read_to_string(store.dir.join("backups").join(&name)) else { continue };
        // A damaged automatic snapshot does not hide valid history.
        let Ok(old) = parse_state(&text) else { continue };
        if old.notebook_id != state.notebook_id {
            continue;
        }
        if let Some(note) = old.notes.iter().find(|n| n.id == id) {
            if note.revision < current.revision && !entries.iter().any(|e| e.revision == note.revision) {
                entries.push(snapshot(note));
            }
        }
    }
    let mut older: Vec<Version> = entries.into_iter().filter(|e| e.revision < current.revision).collect();
    older.sort_by(|a, b| b.revision.cmp(&a.revision));
    let mut out = vec![snapshot(&current)];
    out.extend(older);
    Ok(out)
}

fn local_attachment(store: &Store, a: &Attachment) -> R<PathBuf> {
    let base_ok = Path::new(&a.filename).file_name().and_then(|n| n.to_str()) == Some(a.filename.as_str());
    if !base_ok || a.filename.is_empty() || a.filename.contains('\\') {
        return Err("Invalid attachment filename.".into());
    }
    let file = store.dir.join("attachments").join(&a.filename);
    let meta = fs::symlink_metadata(&file).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > LIMIT {
        return Err("Invalid attachment file.".into());
    }
    Ok(file)
}

pub fn restore_note_version(store: &Store, id: &str, revision: u64, expected: u64) -> R<Note> {
    let notebook = store.read()?.notebook_id.clone();
    let saved = note_history(store, id)?;
    store.mutate(|store, state| {
        if state.notebook_id != notebook {
            return Err("Your notebook changed. Reload note history.".into());
        }
        Store::check_revision(Store::find(state, id, true)?, Some(expected))?;
        let entry = saved.iter().find(|e| e.revision == revision).ok_or("That saved version is unavailable.")?;
        for a in &entry.note.attachments {
            local_attachment(store, a)?;
        }
        let folder_known = state.folders.iter().any(|f| f.id == entry.note.folder_id);
        let current = Store::find_mut(state, id, true)?;
        let e = &entry.note;
        current.title = e.title.clone();
        current.body = e.body.clone();
        current.folder_id = if folder_known { e.folder_id.clone() } else { "inbox".into() };
        current.kind = e.kind.clone();
        current.color = e.color.clone();
        current.icon = e.icon.clone();
        current.icon_color = e.icon_color.clone();
        current.attachments = e.attachments.clone();
        current.source = "You".into();
        current.deleted_at = None;
        Store::touch(current);
        let note = current.clone();
        Store::event(state, "restored a version of", note_label(&note.title, &note.body), "You");
        Ok(note)
    })
}

pub fn duplicate_note(store: &Store, id: &str, source: &str) -> R<Note> {
    store.mutate(|_, state| {
        let original = Store::find(state, id, false)?;
        let mut note = original.clone();
        note.id = new_id();
        note.title = if original.title.is_empty() { String::new() } else { format!("{} (copy)", slice16(&original.title, 193)) };
        note.pinned = false;
        note.revision = 1;
        note.source = source.into();
        note.created_at = now();
        note.updated_at = now();
        state.notes.push(note.clone());
        state.note_order.insert(0, note.id.clone());
        Store::event(state, "duplicated", note_label(&note.title, &note.body), source);
        Ok(note)
    })
}

// ---------- backups ----------

pub fn export_backup(store: &Store) -> R<Value> {
    let state = store.read()?;
    let mut value = serde_json::to_value(&state).unwrap();
    value["demo"] = Value::Null;
    for (i, note) in state.notes.iter().enumerate() {
        for (j, a) in note.attachments.iter().enumerate() {
            let bytes = fs::read(local_attachment(store, a)?)?;
            value["notes"][i]["attachments"][j]["data"] = json!(base64::engine::general_purpose::STANDARD.encode(bytes));
        }
    }
    Ok(value)
}

pub struct BackupPlan {
    pub notebook: State,
    pub embedded: HashMap<String, Vec<u8>>,
    pub name: String,
}

pub fn prepare_backup(store: &Store, file: &Path) -> R<BackupPlan> {
    let meta = fs::metadata(file)?;
    if !meta.is_file() || meta.len() > 100 * 1024 * 1024 {
        return Err("Choose a Margin backup smaller than 100 MB.".into());
    }
    let text = fs::read_to_string(file)?;
    let raw: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let notebook = parse_state(&text)?;
    if notebook.demo.is_some() {
        return Err("This is a demo-mode snapshot. Export the active notebook before importing it.".into());
    }
    if notebook.notes.len() > 5000 || notebook.folders.len() > 500 {
        return Err("This backup contains too many notes or folders.".into());
    }
    let unique_folders = notebook.folders.iter().map(|f| &f.id).collect::<HashSet<_>>().len() == notebook.folders.len();
    let unique_notes = notebook.notes.iter().map(|n| &n.id).collect::<HashSet<_>>().len() == notebook.notes.len();
    if !notebook.folders.iter().any(|f| f.id == "inbox") || !unique_folders || !unique_notes {
        return Err("Invalid notebook identities.".into());
    }
    validate_folder_tree(&notebook.folders)?;
    let unique_dividers = notebook.dividers.iter().map(|d| &d.id).collect::<HashSet<_>>().len() == notebook.dividers.len();
    if !unique_dividers || notebook.dividers.iter().any(|d| d.view != "all" && !notebook.folders.iter().any(|f| f.id == d.view)) {
        return Err("A section refers to a missing folder.".into());
    }
    let mut embedded: HashMap<String, Vec<u8>> = HashMap::new();
    let b64 = regex::Regex::new(r"^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$").unwrap();
    for (i, note) in notebook.notes.iter().enumerate() {
        if !notebook.folders.iter().any(|f| f.id == note.folder_id) {
            return Err("A note refers to a missing folder.".into());
        }
        for (j, a) in note.attachments.iter().enumerate() {
            match raw["notes"][i]["attachments"][j]["data"].as_str() {
                Some(data) => {
                    if data.len() as u64 > LIMIT.div_ceil(3) * 4 || !b64.is_match(data) {
                        return Err("Invalid embedded attachment.".into());
                    }
                    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| "Invalid embedded attachment.")?;
                    if bytes.len() as u64 != a.size || bytes.len() as u64 > LIMIT {
                        return Err("An attachment has an invalid size.".into());
                    }
                    if embedded.get(&a.id).is_some_and(|b| *b != bytes) {
                        return Err("Conflicting attachment identities.".into());
                    }
                    embedded.insert(a.id.clone(), bytes);
                }
                None => {
                    local_attachment(store, a)?;
                }
            }
        }
    }
    Ok(BackupPlan { notebook, embedded, name: file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() })
}

pub fn apply_backup(store: &Store, plan: &BackupPlan, mode: &str, expected: u64) -> R<Value> {
    if mode != "merge" && mode != "replace" {
        return Err("Choose merge or restore.".into());
    }
    let mut written: Vec<PathBuf> = vec![];
    let result = store.mutate(|store, state| {
        if state.revision != expected {
            return Err("Your notebook changed. Preview the backup again before importing.".into());
        }
        if mode == "replace" && state.demo.is_some() {
            return Err("Leave demo mode before restoring a notebook.".into());
        }
        let mut incoming = plan.notebook.notebook.clone();
        let mut map: HashMap<String, Attachment> = HashMap::new();
        for note in &mut incoming.notes {
            for a in &mut note.attachments {
                let Some(bytes) = plan.embedded.get(&a.id) else { continue };
                if !map.contains_key(&a.id) {
                    let id = new_id();
                    let replacement = Attachment { id: id.clone(), filename: format!("{id}{}", safe_ext(&a.name)), ..a.clone() };
                    let target = store.dir.join("attachments").join(&replacement.filename);
                    write_new(&target, bytes)?;
                    written.push(target);
                    map.insert(a.id.clone(), replacement);
                }
                *a = map[&a.id].clone();
            }
        }
        let urls: HashMap<String, String> = map.iter().map(|(old, a)| (old.clone(), attachment_url(&a.id))).collect();
        for note in &mut incoming.notes {
            note.body = replace_attachment_urls(&note.body, &urls);
        }
        if mode == "replace" {
            let nb = &mut state.notebook;
            nb.notes = incoming.notes;
            nb.folders = incoming.folders;
            nb.dividers = incoming.dividers;
            nb.note_order = incoming.note_order;
            nb.tab_order = incoming.tab_order;
            nb.section_appearances = incoming.section_appearances;
            nb.activity = incoming.activity;
            nb.notebook_id = new_id();
        } else {
            // Parents come first, so each folder merges into its mapped parent by name.
            let mut folders: HashMap<String, String> = HashMap::new();
            for folder in folder_tree(&incoming.folders) {
                let parent = folder.parent_id.as_ref().and_then(|p| folders.get(p).cloned());
                let existing = state.folders.iter().find(|v| v.parent_id == parent && v.name.to_lowercase() == folder.name.to_lowercase()).map(|f| f.id.clone());
                let target = match existing {
                    Some(id) => id,
                    None => {
                        let f = Folder { id: new_id(), parent_id: parent, ..folder.clone() };
                        state.notebook.folders.push(f.clone());
                        f.id
                    }
                };
                folders.insert(folder.id.clone(), target);
            }
            let mut ids: HashMap<String, String> = HashMap::new();
            for mut note in incoming.notes.clone() {
                let id = new_id();
                ids.insert(note.id.clone(), id.clone());
                note.id = id;
                note.folder_id = folders.get(&note.folder_id).cloned().unwrap_or_else(|| "inbox".into());
                note.revision = 1;
                state.notebook.notes.push(note);
            }
            for mut d in incoming.dividers.clone() {
                let id = new_id();
                ids.insert(d.id.clone(), id.clone());
                d.id = id;
                d.view = if d.view == "all" { "all".into() } else { folders.get(&d.view).cloned().unwrap_or_default() };
                state.notebook.dividers.push(d);
            }
            let order = &plan.notebook.note_order;
            let ordered: Vec<String> = order_notes(&plan.notebook.notes, order).iter().map(|n| n.id.clone()).collect();
            for item in with_dividers(&ordered, &plan.notebook.dividers, order) {
                if let Some(id) = ids.get(&item) {
                    state.notebook.note_order.push(id.clone());
                }
            }
        }
        let action = if mode == "replace" { "restored notebook from" } else { "imported" };
        Store::event(state, action, plan.name.clone(), "You");
        Ok(json!({ "count": plan.notebook.notes.len(), "mode": mode }))
    });
    if result.is_err() {
        for f in written {
            let _ = fs::remove_file(f);
        }
    }
    result
}

pub fn list_backups(store: &Store) -> R<Vec<Value>> {
    let mut out = vec![];
    for name in backup_names(store)? {
        let Ok(text) = fs::read_to_string(store.dir.join("backups").join(&name)) else { continue };
        // An unreadable snapshot stays on disk but cannot be restored here.
        let Ok(state) = parse_state(&text) else { continue };
        let ms: i64 = name.split('-').next().unwrap().parse().unwrap_or(0);
        let at = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        out.push(json!({ "name": name, "at": at, "count": state.notes.len(), "demo": state.demo.is_some() }));
    }
    Ok(out)
}

// ---------- Markdown ----------

pub fn safe_name(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let n: String = value.nfc().map(|c| if (c as u32) < 0x20 || "/\\:*?\"<>|".contains(c) { '-' } else { c }).collect();
    let n = n.trim_start_matches('.');
    let n = n.trim_end_matches(['.', ' ']);
    let n = slice16(js_trim(n), 100);
    if n.is_empty() {
        "Untitled".into()
    } else {
        n
    }
}

pub fn parse_markdown(text: &str, filename: &str) -> R<(String, String)> {
    if text.contains('\0') || text.len() > 1_000_000 {
        return Err("Markdown notes must be text files smaller than 1 MB.".into());
    }
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let heading = regex::Regex::new(r"^# ([^\n]+)\n?(?:\n)?").unwrap();
    let stem = Path::new(filename).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    match heading.captures(&normalized) {
        Some(c) => {
            let title = slice16(js_trim(&c[1]), 200);
            let body = normalized[c[0].len()..].to_string();
            Ok((if title.is_empty() { "Untitled note".into() } else { title }, body))
        }
        None => {
            let title = slice16(js_trim(&stem), 200);
            Ok((if title.is_empty() { "Untitled note".into() } else { title }, normalized))
        }
    }
}

pub struct MarkdownFile {
    pub file: PathBuf,
    pub folder_name: Option<String>,
}

struct Asset {
    url: String,
    bytes: Vec<u8>,
    name: String,
    file: PathBuf,
}

fn markdown_ext(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| ["md", "markdown", "txt"].contains(&e.to_lowercase().as_str()))
}

fn percent_decode(s: &str) -> R<String> {
    percent_encoding::percent_decode_str(s).decode_utf8().map(|c| c.into_owned()).map_err(|_| "URI malformed".into())
}

/// Lexically resolve `rel` against `base`, as `path.resolve` does.
fn resolve(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for part in Path::new(rel).components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(p) => out.push(p),
            std::path::Component::RootDir => out = PathBuf::from("/"),
            _ => {}
        }
    }
    out
}

pub fn import_markdown(store: &Store, files: &[MarkdownFile], folder_id: &str, directories: bool) -> R<Vec<Note>> {
    if files.is_empty() || files.len() > 500 {
        return Err("Import between 1 and 500 Markdown files.".into());
    }
    let link = regex::Regex::new(r"!?\[[^\]]*\]\((attachments/[^)\n]+)\)").unwrap();
    let mut inputs = vec![];
    let mut total: u64 = 0;
    for item in files {
        let file = &item.file;
        if !file.is_absolute() || !markdown_ext(file) {
            return Err("Choose Markdown or text files.".into());
        }
        let meta = fs::symlink_metadata(file)?;
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 1_000_000 {
            return Err("Choose regular text files smaller than 1 MB.".into());
        }
        let text = String::from_utf8_lossy(&fs::read(file)?).into_owned();
        let (title, body) = parse_markdown(&text, &file.to_string_lossy())?;
        let directory = file.parent().unwrap().to_path_buf();
        let mut assets: Vec<Asset> = vec![];
        for c in link.captures_iter(&body) {
            let relative = percent_decode(&c[1])?;
            let asset = resolve(&directory, &relative);
            if !asset.starts_with(directory.join("attachments")) || asset == directory.join("attachments") {
                return Err("Invalid Markdown attachment path.".into());
            }
            if assets.iter().any(|a| a.file == asset) {
                continue;
            }
            let real_dir = fs::canonicalize(&directory)?;
            let real_asset = fs::canonicalize(&asset)?;
            if !real_asset.starts_with(real_dir.join("attachments")) || real_asset == real_dir.join("attachments") {
                return Err("Markdown attachments must stay within their folder.".into());
            }
            let m = fs::symlink_metadata(&asset)?;
            if !m.is_file() || m.file_type().is_symlink() || m.len() > LIMIT {
                return Err("Invalid Markdown attachment file.".into());
            }
            total += m.len();
            if total > 100 * 1024 * 1024 {
                return Err("Import up to 100 MB of Markdown attachments at once.".into());
            }
            let base = asset.file_name().unwrap().to_string_lossy().into_owned();
            let strip = regex::Regex::new(r"^[a-f0-9]{8}-").unwrap();
            assets.push(Asset { url: c[1].to_string(), bytes: fs::read(&asset)?, name: strip.replace(&base, "").into_owned(), file: asset });
        }
        let folder_name = if directories { item.folder_name.clone() } else { None };
        inputs.push((title, body, assets, folder_name));
    }
    let mut written: Vec<PathBuf> = vec![];
    let result = store.mutate(|store, state| {
        Store::folder(state, folder_id)?;
        let mut created = vec![];
        for (title, body, assets, folder_name) in &inputs {
            let mut target = folder_id.to_string();
            if let Some(name) = folder_name {
                let name = slice16(js_trim(name), 200);
                let existing = state.folders.iter().find(|f| f.parent_id.is_none() && f.name.to_lowercase() == name.to_lowercase()).map(|f| f.id.clone());
                target = match existing {
                    Some(id) => id,
                    None => {
                        let f = Folder { id: new_id(), name, color: "paper".into(), parent_id: None, icon: None, icon_color: None };
                        state.notebook.folders.push(f.clone());
                        f.id
                    }
                };
            }
            let input = crate::store::NoteInput::parse(&json!({ "title": title, "body": body, "folderId": target, "source": "Markdown import" }))?;
            let mut note = crate::store::new_note(&input);
            for asset in assets {
                let id = new_id();
                let ext = safe_ext(&asset.name);
                let mime = if ext == ".json" { "application/octet-stream" } else { mime_for(&ext) };
                let a = Attachment { id: id.clone(), name: asset.name.clone(), filename: format!("{id}{ext}"), mime: mime.into(), size: asset.bytes.len() as u64, inline: None };
                let path = store.dir.join("attachments").join(&a.filename);
                write_new(&path, &asset.bytes)?;
                written.push(path);
                if mime.starts_with("image/") {
                    note.body = note.body.replace(&format!("({})", asset.url), &format!("({})", attachment_url(&id)));
                }
                note.attachments.push(a);
            }
            state.notebook.notes.push(note.clone());
            state.notebook.note_order.push(note.id.clone());
            Store::event(state, "imported", note_label(&note.title, &note.body), "Markdown import");
            created.push(note);
        }
        Ok(created)
    });
    if result.is_err() {
        for f in written {
            let _ = fs::remove_file(f);
        }
    }
    result
}

/// Markdown dropped onto the notebook. The webview has the files' text but
/// not their paths, so `attachments/` links in them stay ordinary links.
pub fn import_markdown_texts(store: &Store, files: &[(String, String)], folder_id: &str) -> R<Vec<Note>> {
    if files.is_empty() || files.len() > 500 {
        return Err("Import between 1 and 500 Markdown files.".into());
    }
    let mut parsed = vec![];
    for (name, text) in files {
        let lower = name.to_lowercase();
        if ![".md", ".markdown", ".txt"].iter().any(|e| lower.ends_with(e)) {
            return Err("Choose Markdown or text files.".into());
        }
        parsed.push(parse_markdown(text, name)?);
    }
    store.mutate(|_, state| {
        Store::folder(state, folder_id)?;
        let mut created = vec![];
        for (title, body) in &parsed {
            let input = crate::store::NoteInput::parse(&json!({ "title": title, "body": body, "folderId": folder_id, "source": "Markdown import" }))?;
            let note = crate::store::new_note(&input);
            state.notebook.notes.push(note.clone());
            state.notebook.note_order.push(note.id.clone());
            Store::event(state, "imported", note_label(&note.title, &note.body), "Markdown import");
            created.push(note);
        }
        Ok(created)
    })
}

fn encode_component(s: &str) -> String {
    // encodeURIComponent's unreserved set.
    const SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');
    percent_encoding::utf8_percent_encode(s, SET).to_string()
}

pub fn export_markdown(store: &Store, destination: &Path, note_id: Option<&str>, folder_id: Option<&str>) -> R<Value> {
    let state = store.read()?;
    let folders = folder_id.map(|f| descendant_ids(&state.folders, f));
    let notes: Vec<Note> = match note_id {
        Some(id) => vec![Store::find(&state, id, false)?.clone()],
        None => state.notes.iter().filter(|n| n.deleted_at.is_none() && folders.as_ref().is_none_or(|f| f.contains(&n.folder_id))).cloned().collect(),
    };
    let output = if note_id.is_some() { destination.parent().unwrap().to_path_buf() } else { destination.to_path_buf() };
    fs::create_dir_all(&output)?;
    let mut directory_names: HashMap<String, String> = HashMap::new();
    let mut folder_names = serde_json::Map::new();
    for f in &state.folders {
        let mut name = safe_name(&f.name);
        if folder_names.keys().any(|v| v.to_lowercase() == name.to_lowercase()) {
            name = format!("{name}-{}", &f.id[..f.id.len().min(8)]);
        }
        directory_names.insert(f.id.clone(), name.clone());
        folder_names.insert(name, json!(f.name));
    }
    if note_id.is_none() {
        fs::write(output.join(".margin-export.json"), serde_json::to_string(&json!({ "format": "margin-markdown", "version": 1, "folders": folder_names })).unwrap())?;
    }
    for note in &notes {
        let directory = if note_id.is_some() { output.clone() } else { output.join(directory_names.get(&note.folder_id).map(String::as_str).unwrap_or("Inbox")) };
        fs::create_dir_all(&directory)?;
        let mut text = if note.title.is_empty() { format!("{}\n", note.body) } else { format!("# {}\n\n{}\n", note.title.replace('\n', " "), note.body) };
        if !note.attachments.is_empty() {
            let assets = directory.join("attachments").join(&note.id);
            fs::create_dir_all(&assets)?;
            let mut links = vec![];
            for a in &note.attachments {
                let name = format!("{}-{}", &a.id[..8], safe_name(&a.name));
                fs::copy(local_attachment(store, a)?, assets.join(&name))?;
                let url = format!("attachments/{}/{}", note.id, encode_component(&name));
                let label: String = a.name.chars().map(|c| if "[]\\\n".contains(c) { ' ' } else { c }).collect();
                if note.body.contains(&attachment_url(&a.id)) {
                    text = replace_attachment_urls(&text, &HashMap::from([(a.id.clone(), url)]));
                } else if a.inline != Some(true) {
                    links.push(format!("{}[{label}]({url})", if a.mime.starts_with("image/") { "!" } else { "" }));
                }
            }
            text.push_str(&format!("\n{}\n", links.join("\n\n")));
        }
        let path = match note_id {
            Some(_) => destination.to_path_buf(),
            None => directory.join(format!("{}-{}.md", safe_name(&note_label(&note.title, &note.body)), &note.id[..8])),
        };
        fs::write(&path, text)?;
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(json!({ "count": notes.len(), "path": destination }))
}

pub fn collect_markdown(directory: &Path) -> R<Vec<MarkdownFile>> {
    let mut names: HashMap<String, String> = HashMap::new();
    if let Ok(text) = fs::read_to_string(directory.join(".margin-export.json")) {
        // Regular Markdown folders need no Margin manifest.
        if let Ok(m) = serde_json::from_str::<Value>(&text) {
            if m["format"] == "margin-markdown" && m["version"] == 1 {
                if let Some(o) = m["folders"].as_object() {
                    for (k, v) in o {
                        if let Some(v) = v.as_str() {
                            if Path::new(k).file_name().and_then(|n| n.to_str()) == Some(k.as_str()) && !js_trim(v).is_empty() && len16(v) <= 200 {
                                names.insert(k.clone(), v.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    let mut files = vec![];
    fn walk(root: &Path, dir: &Path, depth: usize, names: &HashMap<String, String>, files: &mut Vec<MarkdownFile>) -> R<()> {
        if depth > 8 {
            return Err("Markdown folders may be up to eight levels deep.".into());
        }
        let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let kind = e.file_type()?;
            if name.starts_with('.') || name == "attachments" || kind.is_symlink() {
                continue;
            }
            let file = e.path();
            if kind.is_dir() {
                walk(root, &file, depth + 1, names, files)?;
            } else if kind.is_file() && markdown_ext(&file) {
                let relative = file.parent().unwrap().strip_prefix(root).unwrap();
                let top = relative.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
                files.push(MarkdownFile { file: file.clone(), folder_name: top.map(|t| names.get(&t).cloned().unwrap_or(t)) });
                if files.len() > 500 {
                    return Err("Import up to 500 Markdown files at once.".into());
                }
            }
        }
        Ok(())
    }
    walk(directory, directory, 0, &names, &mut files)?;
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::ListOptions;

    fn fixture() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        (dir, store)
    }

    #[test]
    fn history_records_and_restores_versions() {
        let (_d, store) = fixture();
        let note = store.create(&json!({ "title": "Draft", "body": "one" })).unwrap();
        let two = store.update(&note.id, &json!({ "body": "two" })).unwrap();
        let history = note_history(&store, &note.id).unwrap();
        assert_eq!(history[0].revision, two.revision);
        assert!(history.iter().any(|v| v.revision == 1 && v.note.body == "one"));
        assert!(restore_note_version(&store, &note.id, 1, 1).unwrap_err().conflict);
        let restored = restore_note_version(&store, &note.id, 1, two.revision).unwrap();
        assert_eq!(restored.body, "one");
        assert!(note_history(&store, &note.id).unwrap().iter().any(|v| v.note.body == "two"));
    }

    #[test]
    fn duplicates_are_independent() {
        let (_d, store) = fixture();
        let note = store.create(&json!({ "title": "Original", "pinned": true })).unwrap();
        let copy = duplicate_note(&store, &note.id, "Claude").unwrap();
        assert_eq!(copy.title, "Original (copy)");
        assert!(!copy.pinned && copy.revision == 1 && copy.source == "Claude");
    }

    #[test]
    fn backups_round_trip_with_attachments() {
        let (dir, store) = fixture();
        let file = dir.path().join("pic.png");
        fs::write(&file, b"\x89PNG\r\n\x1a\nrest").unwrap();
        let note = store.create(&json!({ "title": "With file" })).unwrap();
        let saved = store.attach(&note.id, file.to_str().unwrap(), "You").unwrap();
        let aid = saved.attachments[0].id.clone();
        store.update(&note.id, &json!({ "body": format!("![x](margin://attachment/{aid})") })).unwrap();
        let backup = dir.path().join("backup.json");
        fs::write(&backup, serde_json::to_string(&export_backup(&store).unwrap()).unwrap()).unwrap();

        let other = Store::open(dir.path().join("other")).unwrap();
        let plan = prepare_backup(&other, &backup).unwrap();
        let rev = other.read().unwrap().revision;
        apply_backup(&other, &plan, "merge", rev).unwrap();
        let imported = other.list(&ListOptions::new()).unwrap().notes;
        assert_eq!(imported.len(), 1);
        let a = &imported[0].attachments[0];
        assert_ne!(a.id, aid);
        assert!(imported[0].body.contains(&a.id));
        assert_eq!(fs::read(other.attachment_path(&a.id).unwrap().0).unwrap(), b"\x89PNG\r\n\x1a\nrest");
        assert!(apply_backup(&other, &plan, "merge", rev).is_err(), "a stale preview is refused");
        assert!(!list_backups(&other).unwrap().is_empty());
    }

    #[test]
    fn markdown_round_trip() {
        let (dir, store) = fixture();
        let folder = store.create_folder("Projects", "sky", None).unwrap();
        store.create(&json!({ "title": "Plan", "body": "- [ ] step", "folderId": folder.id })).unwrap();
        let out = dir.path().join("export");
        assert_eq!(export_markdown(&store, &out, None, None).unwrap()["count"], 1);
        let files = collect_markdown(&out).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].folder_name.as_deref(), Some("Projects"));
        let other = Store::open(dir.path().join("other")).unwrap();
        let created = import_markdown(&other, &files, "inbox", true).unwrap();
        assert_eq!(created[0].title, "Plan");
        assert_eq!(created[0].body, "- [ ] step\n");
        let state = other.read().unwrap();
        assert!(state.folders.iter().any(|f| f.name == "Projects" && f.id == created[0].folder_id));
    }

    #[test]
    fn names_and_markdown_titles() {
        assert_eq!(safe_name("a/b:c?"), "a-b-c-");
        assert_eq!(safe_name("..."), "Untitled");
        assert_eq!(parse_markdown("# Hello\n\nbody", "/x/y.md").unwrap(), ("Hello".into(), "body".into()));
        assert_eq!(parse_markdown("no heading", "/x/name.md").unwrap(), ("name".into(), "no heading".into()));
    }
}
