//! Match vault: read Onyx's measured Obsidian palette from its local API
//! (`app/vault-theme.mjs` and the parsers in `shared/themes.mjs`). Only known
//! tokens are read; Onyx's stylesheet never enters Margin.

use crate::model::{valid_font, vault_endpoint, Decoration, FolderColour, Palette, Rgb};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::time::Duration;

fn declarations(block: &str) -> HashMap<String, String> {
    block
        .split(';')
        .map(|d| match d.find(':') {
            Some(i) => (d[..i].trim().to_string(), d[i + 1..].trim().to_string()),
            None => (d.trim().to_string(), String::new()),
        })
        .collect()
}

fn triple(value: &str) -> Option<Rgb> {
    let parts: Vec<&str> = value.split(' ').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let n: Vec<u16> = parts.iter().map(|p| p.parse().unwrap()).collect();
    if n.iter().any(|v| *v > 255) {
        return None;
    }
    Some([n[0] as u8, n[1] as u8, n[2] as u8])
}

pub fn parse_vault_look(body: &Value) -> Option<Palette> {
    let mode = body["mode"].as_str()?;
    let css = body["css"].as_str()?;
    if body["ok"] != true || body["available"] != true || !["light", "dark"].contains(&mode) || css.encode_utf16().count() > 100_000 {
        return None;
    }
    let start = css.find(":root.vault-look{")? + ":root.vault-look{".len();
    let block = &css[start..start + css[start..].find('}')?];
    let d = declarations(block);
    let revision = body["revision"].as_str().unwrap_or("");
    let revision = if revision.len() <= 64 && revision.chars().all(|c| c.is_ascii_hexdigit()) { revision } else { "" };
    let get = |key: &str| triple(d.get(key)?);
    let font = d.get("--ui-font").cloned().unwrap_or_default();
    Some(Palette {
        mode: mode.into(),
        revision: revision.into(),
        bg_primary: get("--bg-primary")?,
        bg_sidebar: get("--bg-sidebar")?,
        bg_surface: get("--bg-surface")?,
        bg_elevated: get("--bg-elevated")?,
        bg_input: get("--bg-input")?,
        ink: get("--ink")?,
        secondary: get("--secondary")?,
        muted: get("--muted")?,
        faint: get("--faint")?,
        accent: get("--accent")?,
        accent_hover: get("--accent-hover")?,
        font: if valid_font(&font) { font } else { String::new() },
        decoration: None,
    })
}

/// Plain computed `rgb(r, g, b)` only.
pub fn parse_computed_colour(value: &str) -> Option<Rgb> {
    if value.len() > 100 {
        return None;
    }
    let re = regex::Regex::new(r"(?i)^rgb\(\s*(\d{1,3})\s*(?:,\s*|\s+)(\d{1,3})\s*(?:,\s*|\s+)(\d{1,3})\s*\)$").unwrap();
    let c = re.captures(value.trim())?;
    let n: Vec<u16> = (1..=3).map(|i| c[i].parse().unwrap()).collect();
    if n.iter().any(|v| *v > 255) {
        return None;
    }
    Some([n[0] as u8, n[1] as u8, n[2] as u8])
}

fn snapshot_rules(body: &Value, mode: &str) -> Option<Vec<(String, HashMap<String, String>)>> {
    let css = body["css"].as_str()?;
    if body["ok"] != true || body["available"] != true || body["enabled"] == false || css.encode_utf16().count() > 100_000 {
        return None;
    }
    let re = regex::Regex::new(r"([^{}]+)\{([^{}]*)\}").unwrap();
    let rules: Vec<(String, HashMap<String, String>)> = re.captures_iter(css).map(|c| (c[1].trim().to_string(), declarations(&c[2]))).collect();
    if !rules.iter().any(|(_, d)| d.get("color-scheme").map(String::as_str) == Some(mode)) {
        return None;
    }
    Some(rules)
}

pub fn parse_vault_decorations(markdown: &Value, sidebar: &Value, mode: &str) -> Option<Decoration> {
    let mut result = Decoration::default();
    let mut any = false;
    if let Some(reading) = snapshot_rules(markdown, mode) {
        let colour = |element: &str| reading.iter().find(|(s, _)| s.ends_with(&format!(" > main {element}"))).and_then(|(_, d)| parse_computed_colour(d.get("color")?));
        result.headings = Some((1..=6).map(|i| colour(&format!("h{i}"))).collect());
        result.link = Some(colour("a"));
        any = true;
    }
    if snapshot_rules(sidebar, mode).is_some() {
        if let Some(folders) = sidebar["folders"].as_array().filter(|f| f.len() <= 256) {
            result.folders = Some(
                folders
                    .iter()
                    .filter_map(|f| {
                        let color = parse_computed_colour(f["color"].as_str()?)?;
                        let name = f["name"].as_str()?;
                        let ok = !name.trim().is_empty() && name.encode_utf16().count() <= 255 && !name.chars().any(|c| (c as u32) < 0x20);
                        ok.then(|| FolderColour { name: name.trim().into(), color })
                    })
                    .collect(),
            );
            any = true;
        }
    }
    any.then_some(result)
}

fn read_json(url: &str) -> Value {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_millis(1500)).redirects(0).build();
    let Ok(response) = agent.get(url).set("Accept", "application/json").call() else { return Value::Null };
    let mut bytes = Vec::new();
    if response.into_reader().take(300_001).read_to_end(&mut bytes).is_err() || bytes.len() > 300_000 {
        return Value::Null;
    }
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// The vault palette Onyx measured, with headings, links and folder colours
/// when it shares them. None when Onyx isn't running or isn't matching the vault.
pub fn fetch_vault_theme(address: &str) -> Result<Option<Palette>, String> {
    let endpoint = vault_endpoint(address)?;
    let markdown = endpoint.join("/api/markdown-theme").unwrap();
    let sidebar = endpoint.join("/api/sidebar-theme").unwrap();
    let (base, markdown, sidebar) = std::thread::scope(|s| {
        let a = s.spawn(|| read_json(endpoint.as_str()));
        let b = s.spawn(|| read_json(markdown.as_str()));
        let c = s.spawn(|| read_json(sidebar.as_str()));
        (a.join().unwrap(), b.join().unwrap(), c.join().unwrap())
    });
    let Some(mut palette) = parse_vault_look(&base) else { return Ok(None) };
    palette.decoration = parse_vault_decorations(&markdown, &sidebar, &palette.mode);
    Ok(Some(palette))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CSS: &str = ":root.vault-look{--bg-primary:1 2 3;--bg-sidebar:1 2 3;--bg-surface:1 2 3;--bg-elevated:1 2 3;--bg-input:1 2 3;--ink:9 9 9;--secondary:1 1 1;--muted:2 2 2;--faint:3 3 3;--accent:200 10 10;--accent-hover:210 20 20;--ui-font:Inter, sans-serif}";

    #[test]
    fn reads_only_known_tokens() {
        let p = parse_vault_look(&json!({ "ok": true, "available": true, "mode": "dark", "revision": "abc", "css": CSS })).unwrap();
        assert_eq!(p.accent, [200, 10, 10]);
        assert_eq!(p.font, "Inter, sans-serif");
        assert!(parse_vault_look(&json!({ "ok": true, "available": false, "mode": "dark", "css": CSS })).is_none());
        assert!(parse_vault_look(&json!({ "ok": true, "available": true, "mode": "dark", "css": CSS.replace("200 10 10", "300 0 0") })).is_none());
    }

    #[test]
    fn https_vault_addresses_reach_the_network_layer() {
        // Without TLS in ureq an https URL failed as UnknownScheme before any connection.
        let err = ureq::get("https://127.0.0.1:1/api/vault-look").timeout(Duration::from_millis(500)).call().unwrap_err();
        assert_ne!(err.kind(), ureq::ErrorKind::UnknownScheme);
    }

    #[test]
    fn decorations_follow_the_mode() {
        let md = json!({ "ok": true, "available": true, "css": "body{color-scheme:dark}.x > main h1{color:rgb(1, 2, 3)}.x > main a{color:rgb(4 5 6)}" });
        let side = json!({ "ok": true, "available": true, "css": "body{color-scheme:dark}", "folders": [{ "name": "Work", "color": "rgb(7, 8, 9)" }, { "name": "", "color": "rgb(1,1,1)" }] });
        let d = parse_vault_decorations(&md, &side, "dark").unwrap();
        assert_eq!(d.headings.unwrap()[0], Some([1, 2, 3]));
        assert_eq!(d.link, Some(Some([4, 5, 6])));
        assert_eq!(d.folders.unwrap().len(), 1);
        assert!(parse_vault_decorations(&md, &side, "light").is_none());
    }
}
