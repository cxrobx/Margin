//! Updates from GitHub Releases, as `app/updater.mjs` did them: a check 20 s
//! after launch and then daily while Preferences → Check for updates
//! automatically is on, and on demand from Check for Updates…. Margin asks
//! before downloading and again before restarting, saves the open note first,
//! and only accepts a newer stable version. The feed is Tauri's signed
//! `latest.json`; `MARGIN_UPDATE_FEED=http://127.0.0.1:<port>/` points a test
//! run at a local feed.

use crate::Locked;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::AppHandle;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::UpdaterExt;

pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(20);
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 3600);

#[derive(Default)]
struct UpdateState {
    busy: bool,
    ready: Option<(String, tauri_plugin_updater::Update, Vec<u8>)>,
    declined: Option<String>,
}

static STATE: Mutex<Option<UpdateState>> = Mutex::new(None);
static AUTOMATIC: AtomicBool = AtomicBool::new(false);
/// Bumped whenever the schedule changes, so an old timer loop stops itself.
static SCHEDULE: AtomicU64 = AtomicU64::new(0);

fn with_state<T>(f: impl FnOnce(&mut UpdateState) -> T) -> T {
    let mut guard = STATE.locked();
    f(guard.get_or_insert_with(UpdateState::default))
}

/// Dev builds and test runs never update themselves.
pub fn enabled() -> bool {
    !cfg!(debug_assertions) && std::env::var_os("MARGIN_SMOKE_TEST").is_none()
}

fn parse(v: &str) -> Option<([u64; 3], bool)> {
    let v = v.trim().split('+').next()?;
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, !p.is_empty()),
        None => (v, false),
    };
    let n: Vec<u64> = core.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    (n.len() == 3).then(|| ([n[0], n[1], n[2]], pre))
}

/// A newer stable release than `current`; prereleases are never offered.
pub fn is_newer_stable(candidate: &str, current: &str) -> bool {
    let (Some((next, next_pre)), Some((now, now_pre))) = (parse(candidate), parse(current)) else { return false };
    if next_pre {
        return false;
    }
    if next != now {
        return next > now;
    }
    now_pre
}

/// `MARGIN_UPDATE_FEED`, if it is a loopback http URL with a port.
pub fn feed_override() -> Option<Result<url::Url, String>> {
    let raw = std::env::var("MARGIN_UPDATE_FEED").ok().filter(|v| !v.is_empty())?;
    let Ok(mut url) = url::Url::parse(&raw) else { return Some(Err("MARGIN_UPDATE_FEED is not a URL".into())) };
    let host = url.host_str().unwrap_or("");
    if url.scheme() != "http" || !["127.0.0.1", "localhost", "[::1]"].contains(&host) || !url.username().is_empty() || url.password().is_some() || url.port().is_none() {
        return Some(Err("MARGIN_UPDATE_FEED must be http://127.0.0.1:<port>/ (or localhost, [::1]); it was ignored".into()));
    }
    if !url.path().ends_with('/') {
        let p = format!("{}/", url.path());
        url.set_path(&p);
    }
    Some(Ok(url.join("latest.json").unwrap()))
}

/// Release notes as plain text, at most `limit` characters.
pub fn release_notes_text(notes: &str, limit: usize) -> String {
    let mut t = notes.to_string();
    for (pattern, with) in [
        (r"(?is)<\s*(script|style)\b[^>]*>.*?<\s*/\s*(script|style)\s*>", ""),
        (r"(?i)<\s*br\s*/?\s*>", "\n"),
        (r"(?i)<\s*li\b[^>]*>", "\n• "),
        (r"(?i)<\s*/\s*(p|div|h[1-6]|ul|ol|pre|blockquote|tr)\s*>", "\n"),
        (r"<[^>]*>", ""),
    ] {
        t = regex::Regex::new(pattern).unwrap().replace_all(&t, with).into_owned();
    }
    for (e, c) in [("&nbsp;", " "), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&#x27;", "'"), ("&amp;", "&")] {
        t = t.replace(e, c);
    }
    let t = t.split('\n').map(str::trim).collect::<Vec<_>>().join("\n");
    let t = regex::Regex::new(r"\n{3,}").unwrap().replace_all(&t, "\n\n").trim().to_string();
    if t.chars().count() > limit {
        let cut: String = t.chars().take(limit).collect();
        let cut = regex::Regex::new(r"\s+\S*$").unwrap().replace(&cut, "").into_owned();
        return format!("{cut}…");
    }
    t
}

fn summarize(e: &str) -> String {
    let first = e.lines().next().unwrap_or("Unknown error").trim();
    if first.chars().count() > 240 {
        format!("{}…", first.chars().take(237).collect::<String>())
    } else {
        first.to_string()
    }
}

fn log(app: &AppHandle, level: &str, message: &str) {
    crate::log(app, "updater.log", &format!("{level} {message}"));
}

async fn ask(app: &AppHandle, title: &str, text: &str, yes: &str, no: &str) -> bool {
    crate::activate(app);
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().message(text).title(title).kind(MessageDialogKind::Info).buttons(MessageDialogButtons::OkCancelCustom(yes.into(), no.into())).show(move |ok| {
        let _ = tx.send(ok);
    });
    let ok = rx.await.unwrap_or(false);
    crate::restore_focus(app);
    ok
}

async fn tell(app: &AppHandle, title: &str, text: &str) {
    crate::activate(app);
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().message(text).title(title).kind(MessageDialogKind::Info).show(move |_| {
        let _ = tx.send(());
    });
    let _ = rx.await;
    crate::restore_focus(app);
}

fn updater(app: &AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    let mut builder = app.updater_builder().version_comparator(|current, release| is_newer_stable(&release.version.to_string(), &current.to_string()));
    match feed_override() {
        Some(Ok(url)) => {
            log(app, "WARN", &format!("Update feed overridden for testing: {url}"));
            builder = builder.endpoints(vec![url]).map_err(|e| e.to_string())?;
        }
        Some(Err(e)) => log(app, "WARN", &e),
        None => {}
    }
    builder.build().map_err(|e| e.to_string())
}

fn version(app: &AppHandle) -> String {
    app.package_info().version.to_string()
}

/// One check. `manual` is Check for Updates…, which also reports "up to date"
/// and errors; a background check stays quiet about both.
pub async fn check(app: AppHandle, manual: bool) {
    if !enabled() {
        if manual {
            tell(&app, "Updates are off in this build", "Development and test builds don't update themselves.").await;
        }
        return;
    }
    let ready = with_state(|s| s.ready.as_ref().map(|r| r.0.clone()));
    if let Some(v) = ready {
        if manual {
            prompt_restart(&app, &v).await;
        }
        return;
    }
    if with_state(|s| std::mem::replace(&mut s.busy, true)) {
        if manual {
            tell(&app, "Already checking for updates", "Margin Notes will ask before it restarts.").await;
        }
        return;
    }
    let result = run(&app, manual).await;
    with_state(|s| s.busy = false);
    if let Some(v) = result {
        prompt_restart(&app, &v).await;
    }
}

async fn run(app: &AppHandle, manual: bool) -> Option<String> {
    let current = version(app);
    let found = match updater(app) {
        Ok(u) => u.check().await.map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    let update = match found {
        Err(e) => {
            log(app, "ERROR", &format!("Update check failed: {e}"));
            if manual {
                tell(app, "Margin Notes could not check for updates", &format!("{}\n\nCheck your connection and try again.", summarize(&e))).await;
            }
            return None;
        }
        Ok(None) => {
            if manual {
                tell(app, "You're up to date", &format!("Margin Notes {current} is the newest version.")).await;
            }
            return None;
        }
        Ok(Some(u)) => u,
    };
    let v = update.version.clone();
    if !manual && with_state(|s| s.declined.as_deref() == Some(v.as_str())) {
        return None;
    }
    let notes = release_notes_text(update.body.as_deref().unwrap_or(""), 900);
    let detail = if notes.is_empty() { format!("You have {current}.") } else { format!("You have {current}.\n\n{notes}") };
    if !ask(app, &format!("Margin Notes {v} is available"), &detail, "Download", "Later").await {
        with_state(|s| s.declined = Some(v.clone()));
        return None;
    }
    match update.download(|_, _| {}, || {}).await {
        Ok(bytes) => {
            with_state(|s| s.ready = Some((v.clone(), update, bytes)));
            Some(v)
        }
        Err(e) => {
            with_state(|s| s.declined = Some(v.clone()));
            log(app, "ERROR", &format!("Download failed: {e}"));
            tell(app, "The update could not be downloaded", &format!("{}\n\nMargin Notes {current} is unchanged. Try again from Check for Updates.", summarize(&e.to_string()))).await;
            None
        }
    }
}

async fn prompt_restart(app: &AppHandle, v: &str) {
    if !ask(app, &format!("Margin Notes {v} is ready to install"), "Restart Margin Notes to finish updating. Your notes are saved automatically.", "Restart Now", "Later").await {
        return;
    }
    crate::flush_editor(app).await;
    let Some((_, update, bytes)) = with_state(|s| s.ready.take()) else { return };
    match update.install(&bytes) {
        Ok(()) => {
            crate::prepare_to_quit(app);
            app.restart();
        }
        Err(e) => {
            log(app, "ERROR", &format!("Could not install: {e}"));
            with_state(|s| s.declined = Some(v.to_string()));
            tell(app, "The update could not be installed", &format!("{}\n\nMargin Notes {} is unchanged and keeps running.", summarize(&e.to_string()), version(app))).await;
        }
    }
}

/// Preferences → Check for updates automatically. Off stops the schedule, so
/// no background request is made; Check for Updates… still works on demand.
pub fn set_automatic(app: &AppHandle, on: bool) {
    if !enabled() || AUTOMATIC.swap(on, Ordering::SeqCst) == on {
        return;
    }
    let generation = SCHEDULE.fetch_add(1, Ordering::SeqCst) + 1;
    if !on {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut wait = FIRST_CHECK_DELAY;
        loop {
            tokio::time::sleep(wait).await;
            if SCHEDULE.load(Ordering::SeqCst) != generation {
                return;
            }
            check(app.clone(), false).await;
            wait = CHECK_INTERVAL;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_newer_stable_versions() {
        assert!(is_newer_stable("0.2.0", "0.1.6"));
        assert!(!is_newer_stable("0.1.6", "0.1.6"));
        assert!(!is_newer_stable("0.2.0-beta.1", "0.1.6"));
        assert!(is_newer_stable("0.1.6", "0.1.6-rc.1"));
        assert!(!is_newer_stable("nope", "0.1.6"));
        assert!(!is_newer_stable("0.1.5", "0.1.6"));
    }

    #[test]
    fn notes_become_plain_text() {
        assert_eq!(release_notes_text("<h2>New</h2><ul><li>One &amp; two</li></ul><script>x</script>", 900), "New\n\n• One & two");
        let long = "word ".repeat(400);
        let cut = release_notes_text(&long, 20);
        assert!(cut.ends_with('…') && cut.chars().count() <= 21);
    }
}
