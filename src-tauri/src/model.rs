//! The notebook's on-disk shape, `notes.json`, and its validation. A port of
//! `shared/schema.mjs` and the palette schemas in `shared/themes.mjs`: the same
//! fields, defaults, limits and strictness, so a notebook written by the
//! Electron builds opens here unchanged and the other way round.
//!
//! zod counts string lengths in UTF-16 code units, so the limits here do too.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

pub const MIN_NOTE_BODY_HEIGHT: i64 = 56;
pub const MAX_NOTE_BODY_HEIGHT: i64 = 1600;
pub const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;

pub const COLORS: [&str; 6] = ["paper", "sage", "sand", "rose", "lavender", "sky"];
pub const ICON_HUES: [&str; 10] = ["blue", "red", "green", "orange", "amber", "purple", "teal", "pink", "sand", "grey"];
pub const KINDS: [&str; 4] = ["note", "checklist", "link", "code"];
pub const BUILT_IN_THEMES: [&str; 4] = ["default", "vault", "cxtasks-glass", "monokai-soda"];

pub fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The first `n` UTF-16 units of `s`, like JavaScript's `slice(0, n)` (never
/// splitting a character).
pub fn slice16(s: &str, n: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in s.chars() {
        used += c.len_utf16();
        if used > n {
            break;
        }
        out.push(c);
    }
    out
}

/// JavaScript's `String.prototype.trim` whitespace, which includes U+FEFF.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

pub fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

// ---------- palettes (shared/themes.mjs) ----------

pub type Rgb = [u8; 3];

/// `link: rgb.nullable().optional()`: absent, null and a colour are three
/// different things, and a round trip keeps them apart.
mod double_option {
    use super::*;
    pub fn serialize<S: Serializer>(v: &Option<Option<Rgb>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(inner) => inner.serialize(s),
            None => s.serialize_none(),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<Rgb>>, D::Error> {
        Option::<Rgb>::deserialize(d).map(Some)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderColour {
    pub name: String,
    pub color: Rgb,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Decoration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headings: Option<Vec<Option<Rgb>>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub link: Option<Option<Rgb>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders: Option<Vec<FolderColour>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Palette {
    pub mode: String,
    pub revision: String,
    pub bg_primary: Rgb,
    pub bg_sidebar: Rgb,
    pub bg_surface: Rgb,
    pub bg_elevated: Rgb,
    pub bg_input: Rgb,
    pub ink: Rgb,
    pub secondary: Rgb,
    pub muted: Rgb,
    pub faint: Rgb,
    pub accent: Rgb,
    pub accent_hover: Rgb,
    #[serde(default)]
    pub font: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoration: Option<Decoration>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Variants {
    pub light: Option<Palette>,
    pub dark: Option<Palette>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct VaultTheme {
    pub palette: Option<Palette>,
    pub variants: Variants,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedTheme {
    pub id: String,
    pub name: String,
    pub palettes: Variants,
    pub created_at: String,
}

pub fn valid_font(s: &str) -> bool {
    len16(s) <= 512 && s.chars().all(|c| c.is_alphanumeric() || " \"'_,?.-".contains(c))
}

pub fn validate_palette(p: &Palette) -> Result<(), String> {
    if p.mode != "light" && p.mode != "dark" {
        return Err("Invalid palette mode.".into());
    }
    if p.revision.len() > 64 || !p.revision.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid palette revision.".into());
    }
    if !valid_font(&p.font) {
        return Err("Invalid palette font.".into());
    }
    if let Some(d) = &p.decoration {
        if d.headings.as_ref().is_some_and(|h| h.len() != 6) {
            return Err("Invalid palette headings.".into());
        }
        if let Some(folders) = &d.folders {
            if folders.len() > 256 || folders.iter().any(|f| js_trim(&f.name).is_empty() || len16(&f.name) > 255) {
                return Err("Invalid palette folders.".into());
            }
        }
    }
    Ok(())
}

pub fn validate_variants(v: &Variants) -> Result<(), String> {
    for (p, mode) in [(&v.light, "light"), (&v.dark, "dark")] {
        if let Some(p) = p {
            validate_palette(p)?;
            if p.mode != mode {
                return Err("Palette mode does not match its variant".into());
            }
        }
    }
    Ok(())
}

/// The `/api/vault-look` URL for a local Onyx address, or the error zod gave.
pub fn vault_endpoint(address: &str) -> Result<url::Url, String> {
    const MESSAGE: &str = "Use a local Onyx address, such as http://127.0.0.1:8899.";
    let url = url::Url::parse(js_trim(address)).map_err(|_| MESSAGE.to_string())?;
    let host = url.host_str().unwrap_or("");
    let local = host.eq_ignore_ascii_case("localhost")
        || host == "[::1]"
        || (host.starts_with("127.") && host.split('.').count() == 4 && host.split('.').all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit())));
    if !["http", "https"].contains(&url.scheme()) || !url.username().is_empty() || url.password().is_some() || !local {
        return Err(MESSAGE.into());
    }
    url.join("/api/vault-look").map_err(|_| MESSAGE.to_string())
}

// ---------- notebook ----------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Appearance {
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub icon_color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub id: String,
    pub name: String,
    pub color: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub icon_color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Divider {
    pub id: String,
    pub view: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SectionAppearances {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<Appearance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<Appearance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash: Option<Appearance>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub filename: String,
    pub mime: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline: Option<bool>,
}

fn d_folder() -> String {
    "inbox".into()
}
fn d_color() -> String {
    "paper".into()
}
fn d_kind() -> String {
    "note".into()
}
fn d_source() -> String {
    "You".into()
}
fn d_notebook() -> String {
    "main".into()
}
fn d_true() -> bool {
    true
}
fn d_glass() -> f64 {
    0.38
}
fn d_vault() -> String {
    "http://127.0.0.1:8899".into()
}
fn d_theme_id() -> String {
    "default".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Note {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default = "d_folder")]
    pub folder_id: String,
    #[serde(default = "d_color")]
    pub color: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub icon_color: Option<String>,
    #[serde(default = "d_kind")]
    pub kind: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub body_height: Option<i64>,
    #[serde(default = "d_source")]
    pub source: String,
    pub id: String,
    pub collapsed: bool,
    pub revision: u64,
    pub attachments: Vec<Attachment>,
    pub created_at: String,
    pub updated_at: String,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub id: String,
    pub action: String,
    pub title: String,
    pub source: String,
    pub at: String,
}

/// The parts of the state that demo mode swaps out (`notebookSchema`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notebook {
    #[serde(default = "d_notebook")]
    pub notebook_id: String,
    pub folders: Vec<Folder>,
    #[serde(default)]
    pub dividers: Vec<Divider>,
    #[serde(default)]
    pub section_appearances: SectionAppearances,
    pub notes: Vec<Note>,
    #[serde(default)]
    pub note_order: Vec<String>,
    #[serde(default)]
    pub tab_order: Vec<String>,
    pub activity: Vec<Activity>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub cxtasks_links: bool,
    #[serde(default = "d_true")]
    pub auto_update_check: bool,
    pub always_on_top: bool,
    pub hot_edge: bool,
    #[serde(default = "d_true")]
    pub show_edge_tab: bool,
    pub edge: String,
    pub theme: String,
    #[serde(default = "d_theme_id")]
    pub theme_id: String,
    #[serde(default = "d_glass")]
    pub glass_transparency: f64,
    #[serde(default = "d_vault")]
    pub vault_address: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Demo {
    pub started_at: String,
    pub normal: Notebook,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    #[serde(flatten)]
    pub notebook: Notebook,
    pub version: u8,
    pub revision: u64,
    #[serde(deserialize_with = "settings_compat")]
    pub settings: Settings,
    #[serde(default)]
    pub demo: Option<Demo>,
    #[serde(default)]
    pub themes: Vec<SavedTheme>,
    #[serde(default)]
    pub vault_theme: VaultTheme,
}

/// The saturation slider was retired; notebooks that saved it must still open.
fn settings_compat<'de, D: Deserializer<'de>>(d: D) -> Result<Settings, D::Error> {
    let mut v = Value::deserialize(d)?;
    if let Some(o) = v.as_object_mut() {
        o.remove("themeSaturation");
    }
    serde_json::from_value(v).map_err(serde::de::Error::custom)
}

impl std::ops::Deref for State {
    type Target = Notebook;
    fn deref(&self) -> &Notebook {
        &self.notebook
    }
}
impl std::ops::DerefMut for State {
    fn deref_mut(&mut self) -> &mut Notebook {
        &mut self.notebook
    }
}

/// What to call a note wherever a name is needed: its title, else its first line.
pub fn note_label(title: &str, body: &str) -> String {
    let t = js_trim(title);
    if !t.is_empty() {
        return t.to_string();
    }
    let first = js_trim(body).split('\n').next().unwrap_or("");
    let re = regex::Regex::new(r"(?i)^(?:[-#*>\s]|\[[ x]\])+").unwrap();
    let label = slice16(js_trim(&re.replace(first, "")), 80);
    if label.is_empty() {
        "Untitled note".into()
    } else {
        label
    }
}

pub fn valid_image_icon(value: &str) -> bool {
    use base64::Engine;
    const PREFIX: &str = "data:image/png;base64,";
    let Some(encoded) = value.strip_prefix(PREFIX) else { return false };
    if value.len() > 90_000 || encoded.len() % 4 != 0 || encoded.is_empty() {
        return false;
    }
    let pad = encoded.bytes().rev().take_while(|b| *b == b'=').count();
    if pad > 2 || !encoded[..encoded.len() - pad].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/') {
        return false;
    }
    let Ok(png) = base64::engine::general_purpose::STANDARD.decode(encoded) else { return false };
    // Canonical encoding only, as Buffer's round trip demands.
    if base64::engine::general_purpose::STANDARD.encode(&png) != encoded {
        return false;
    }
    let be = |i: usize| u32::from_be_bytes([png[i], png[i + 1], png[i + 2], png[i + 3]]);
    png.len() >= 45
        && png.len() <= 65_536
        && png[..8] == [137, 80, 78, 71, 13, 10, 26, 10]
        && be(8) == 13
        && &png[12..16] == b"IHDR"
        && (1..=256).contains(&be(16))
        && (1..=256).contains(&be(20))
        && &png[png.len() - 8..png.len() - 4] == b"IEND"
}

pub fn valid_icon(icon: &Option<String>) -> Result<(), String> {
    let Some(v) = icon else { return Ok(()) };
    let lucide = v.strip_prefix("lucide:").is_some_and(|name| !name.is_empty() && name.split('-').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())));
    if len16(v) > 90_000 || !(lucide || valid_image_icon(v)) {
        return Err("Choose a built-in icon or a small PNG image.".into());
    }
    Ok(())
}

pub fn valid_icon_color(c: &Option<String>) -> Result<(), String> {
    match c {
        Some(c) if !ICON_HUES.contains(&c.as_str()) => Err(format!("Invalid icon color: {c}")),
        _ => Ok(()),
    }
}

pub fn valid_color(c: &str) -> Result<(), String> {
    if COLORS.contains(&c) {
        Ok(())
    } else {
        Err(format!("Invalid color: {c}. Choose paper, sage, sand, rose, lavender or sky."))
    }
}

fn valid_appearance(a: &Appearance) -> Result<(), String> {
    valid_icon(&a.icon)?;
    valid_icon_color(&a.icon_color)
}

pub fn valid_title(t: &str) -> Result<(), String> {
    if len16(t) > 200 {
        return Err("Titles may be up to 200 characters.".into());
    }
    Ok(())
}
pub fn valid_body(b: &str) -> Result<(), String> {
    if len16(b) > 1_000_000 {
        return Err("Notes may be up to 1,000,000 characters.".into());
    }
    Ok(())
}
pub fn valid_kind(k: &str) -> Result<(), String> {
    if KINDS.contains(&k) {
        Ok(())
    } else {
        Err(format!("Invalid note type: {k}. Choose note, checklist, link or code."))
    }
}
pub fn valid_body_height(h: Option<i64>) -> Result<(), String> {
    match h {
        Some(h) if !(MIN_NOTE_BODY_HEIGHT..=MAX_NOTE_BODY_HEIGHT).contains(&h) => Err(format!("Note heights are between {MIN_NOTE_BODY_HEIGHT} and {MAX_NOTE_BODY_HEIGHT}.")),
        _ => Ok(()),
    }
}
pub fn valid_source(s: &str) -> Result<(), String> {
    let n = len16(s);
    if n == 0 || n > 80 {
        return Err("Source must be between 1 and 80 characters.".into());
    }
    Ok(())
}

pub fn validate_note(n: &Note) -> Result<(), String> {
    valid_title(&n.title)?;
    valid_body(&n.body)?;
    valid_color(&n.color)?;
    valid_icon(&n.icon)?;
    valid_icon_color(&n.icon_color)?;
    valid_kind(&n.kind)?;
    valid_body_height(n.body_height)?;
    valid_source(&n.source)?;
    if !is_uuid(&n.id) || n.revision < 1 || n.attachments.iter().any(|a| !is_uuid(&a.id)) {
        return Err("Invalid note identity.".into());
    }
    Ok(())
}

pub fn validate_settings(s: &Settings) -> Result<(), String> {
    if !["left", "right"].contains(&s.edge.as_str()) {
        return Err("Choose the left or right edge.".into());
    }
    if !["light", "dark", "system"].contains(&s.theme.as_str()) {
        return Err("Choose light, dark or system.".into());
    }
    if !BUILT_IN_THEMES.contains(&s.theme_id.as_str()) && !is_uuid(&s.theme_id) {
        return Err("Theme not found.".into());
    }
    if !(0.0..=1.0).contains(&s.glass_transparency) {
        return Err("Glass transparency is between 0 and 1.".into());
    }
    if len16(&s.vault_address) > 500 || vault_endpoint(&s.vault_address).is_err() {
        return Err("Use a local Onyx address, such as http://127.0.0.1:8899.".into());
    }
    Ok(())
}

pub fn validate_notebook(nb: &Notebook) -> Result<(), String> {
    let n = len16(&nb.notebook_id);
    if n == 0 || n > 80 {
        return Err("Invalid notebook identity.".into());
    }
    for f in &nb.folders {
        let name = len16(&f.name);
        if name == 0 || name > 200 || js_trim(&f.name) != f.name {
            return Err("Folder names must be between 1 and 200 characters.".into());
        }
        valid_color(&f.color)?;
        valid_icon(&f.icon)?;
        valid_icon_color(&f.icon_color)?;
    }
    for d in &nb.dividers {
        if !is_uuid(&d.id) || d.view.is_empty() || len16(&d.label) > 80 {
            return Err("Invalid section.".into());
        }
    }
    for a in [&nb.section_appearances.all, &nb.section_appearances.pinned, &nb.section_appearances.trash].into_iter().flatten() {
        valid_appearance(a)?;
    }
    for note in &nb.notes {
        validate_note(note)?;
    }
    if nb.note_order.iter().any(|id| !is_uuid(id)) {
        return Err("Invalid note order.".into());
    }
    Ok(())
}

pub fn validate_state(s: &State) -> Result<(), String> {
    if s.version != 1 {
        return Err("Unsupported notebook version.".into());
    }
    validate_notebook(&s.notebook)?;
    validate_settings(&s.settings)?;
    if let Some(d) = &s.demo {
        validate_notebook(&d.normal)?;
    }
    if s.themes.len() > 50 {
        return Err("Up to 50 saved themes.".into());
    }
    for t in &s.themes {
        let n = len16(js_trim(&t.name));
        if !is_uuid(&t.id) || n == 0 || n > 80 {
            return Err("Invalid saved theme.".into());
        }
        validate_variants(&t.palettes)?;
        if t.palettes.light.is_none() && t.palettes.dark.is_none() {
            return Err("Capture a vault appearance first".into());
        }
    }
    if let Some(p) = &s.vault_theme.palette {
        validate_palette(p)?;
    }
    validate_variants(&s.vault_theme.variants)?;
    Ok(())
}

/// Parse and validate a whole notebook, applying the same defaults as zod.
/// zod's `.trim()` also normalises titles and names on the way in.
pub fn parse_state(text: &str) -> Result<State, String> {
    let mut state: State = serde_json::from_str(text).map_err(|e| e.to_string())?;
    normalise(&mut state.notebook);
    if let Some(d) = &mut state.demo {
        normalise(&mut d.normal);
    }
    for t in &mut state.themes {
        t.name = js_trim(&t.name).to_string();
    }
    validate_state(&state)?;
    Ok(state)
}

fn normalise(nb: &mut Notebook) {
    for f in &mut nb.folders {
        f.name = js_trim(&f.name).to_string();
    }
    for d in &mut nb.dividers {
        d.label = js_trim(&d.label).to_string();
    }
    for n in &mut nb.notes {
        n.title = js_trim(&n.title).to_string();
        n.source = js_trim(&n.source).to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_lengths_and_slices() {
        assert_eq!(len16("a😀"), 3);
        assert_eq!(slice16("a😀b", 2), "a");
        assert_eq!(slice16("a😀b", 3), "a😀");
    }

    #[test]
    fn labels_follow_the_first_line() {
        assert_eq!(note_label("  Title ", "x"), "Title");
        assert_eq!(note_label("", "- [ ] Buy milk\nmore"), "Buy milk");
        assert_eq!(note_label("", "## Heading"), "Heading");
        assert_eq!(note_label("", "   "), "Untitled note");
    }

    #[test]
    fn vault_addresses_are_local_only() {
        assert_eq!(vault_endpoint("http://127.0.0.1:8899").unwrap().as_str(), "http://127.0.0.1:8899/api/vault-look");
        assert!(vault_endpoint("http://localhost:1/x").is_ok());
        assert!(vault_endpoint("http://example.com").is_err());
        assert!(vault_endpoint("http://user:pw@127.0.0.1").is_err());
        assert!(vault_endpoint("file:///etc").is_err());
    }

    #[test]
    fn retired_settings_still_open() {
        let s: Settings = serde_json::from_value(serde_json::json!({"alwaysOnTop": true, "hotEdge": false, "edge": "right", "theme": "light"})).unwrap();
        assert!(s.show_edge_tab && s.auto_update_check && s.theme_id == "default");
        let text = r#"{"notebookId":"x","folders":[],"notes":[],"activity":[],"version":1,"revision":0,"settings":{"alwaysOnTop":true,"hotEdge":false,"edge":"right","theme":"light","themeSaturation":0.5}}"#;
        assert!(parse_state(text).is_ok());
    }

    #[test]
    fn image_icons_must_be_small_canonical_pngs() {
        assert!(!valid_image_icon("data:image/png;base64,AAAA"));
        assert!(valid_icon(&Some("lucide:book-open".into())).is_ok());
        assert!(valid_icon(&Some("lucide:Book".into())).is_err());
    }
}
