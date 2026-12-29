use openpad_plus_core::crc32::{checksum, checksum_chunks};
use openpad_plus_core::document::Document;
use openpad_plus_core::file_io::{read_file_bytes, save_file_atomic, write_bytes_atomic};
use openpad_plus_engines::encoding::{
    LineEnding, decode_to_utf8, detect_line_ending, normalize_line_endings,
};
use openpad_plus_engines::highlighter::SyntaxLang;
use openpad_plus_engines::json_engine::serde_json;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub fn default_line_ending() -> LineEnding {
    if cfg!(target_os = "windows") {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    }
}

pub fn line_ending_str(eol: LineEnding) -> &'static str {
    match eol {
        LineEnding::Crlf => "\r\n",
        LineEnding::Lf | LineEnding::Cr => "\n",
    }
}

fn detect_preferred_eol(text: &str) -> LineEnding {
    if !text.contains('\n') && !text.contains('\r') {
        return default_line_ending();
    }
    match detect_line_ending(text) {
        LineEnding::Crlf => LineEnding::Crlf,
        LineEnding::Lf | LineEnding::Cr => LineEnding::Lf,
    }
}

const MAX_SETTINGS_BYTES: u64 = 64 * 1024;
const MAX_FONT_FAMILY_CHARS: usize = 64;
const MAX_PASTE_BYTES: usize = 4 * 1024 * 1024;
const MAX_RECOVER_TABS: usize = 32;
const MAX_SAVED_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const MAX_DIRTY_HASH_BYTES: usize = 16 * 1024 * 1024;

pub const UI_FONT: &str = "Segoe UI";
pub const DEFAULT_EDITOR_FONT: &str = "Consolas";
pub const DEFAULT_FONT_SIZE: f32 = 15.0;
pub const MIN_FONT_SIZE: f32 = 12.0;
pub const MAX_FONT_SIZE: f32 = 22.0;

fn read_bounded_string(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    let link_meta = fs::symlink_metadata(path).ok()?;
    if link_meta.file_type().is_symlink() || !link_meta.is_file() {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut out = String::new();
    file.take(max_bytes).read_to_string(&mut out).ok()?;
    Some(out)
}

fn sanitize_font_family(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_FONT_FAMILY_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        DEFAULT_EDITOR_FONT.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn sanitize_paste_text(text: &str) -> String {
    let mut cleaned = if text.contains('\0') {
        text.replace('\0', "")
    } else {
        text.to_owned()
    };
    if cleaned.len() > MAX_PASTE_BYTES {
        let mut end = MAX_PASTE_BYTES;
        while end > 0 && !cleaned.is_char_boundary(end) {
            end -= 1;
        }
        cleaned.truncate(end);
    }
    cleaned
}

fn clamp_byte_on_rope(rope: &Document, mut pos: usize) -> usize {
    pos = pos.min(rope.text.len_bytes());
    while pos > 0 && rope.text.char_to_byte(rope.text.byte_to_char(pos)) != pos {
        pos -= 1;
    }
    pos
}

/// Exponential ease-out wheel scroller that stops ticking once settled (0% idle CPU/GPU).
#[derive(Debug, Clone, Default)]
pub struct SmoothScroller {
    pub current_y: f32,
    pub target_y: f32,
    pub max_y: f32,
    pub animating: bool,
    pub frame_scheduled: bool,
}

impl SmoothScroller {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_bounds(
        &mut self,
        total_items: usize,
        line_height: f32,
        viewport_h: f32,
        pad_y: f32,
    ) {
        let lh = if line_height.is_finite() && line_height > 0.0 {
            line_height
        } else {
            24.0
        };
        let vh = if viewport_h.is_finite() && viewport_h > 0.0 {
            viewport_h
        } else {
            200.0
        };
        let py = if pad_y.is_finite() && pad_y >= 0.0 {
            pad_y
        } else {
            0.0
        };
        let raw_max = (total_items as f32) * lh + py * 2.0 - vh;
        self.max_y = if raw_max.is_finite() {
            raw_max.max(0.0)
        } else {
            0.0
        };
        self.target_y = if self.target_y.is_finite() {
            self.target_y.clamp(0.0, self.max_y)
        } else {
            0.0
        };
        self.current_y = if self.current_y.is_finite() {
            self.current_y.clamp(0.0, self.max_y)
        } else {
            0.0
        };
    }

    pub fn on_wheel(&mut self, delta_y: f32) {
        if !delta_y.is_finite() {
            return;
        }
        let next = self.target_y - delta_y;
        self.target_y = if next.is_finite() {
            next.clamp(0.0, self.max_y)
        } else {
            0.0
        };
        if (self.target_y - self.current_y).abs() >= 0.5 {
            self.animating = true;
        }
    }

    pub fn ensure_visible(
        &mut self,
        item_idx: usize,
        line_height: f32,
        viewport_h: f32,
        pad_y: f32,
    ) {
        let top = (item_idx as f32) * line_height;
        let bottom = top + line_height + pad_y * 2.0;
        if top < self.target_y {
            self.target_y = top.clamp(0.0, self.max_y);
        } else if bottom > self.target_y + viewport_h {
            self.target_y = (bottom - viewport_h).clamp(0.0, self.max_y);
        }
        if (self.target_y - self.current_y).abs() >= 0.5 {
            self.animating = true;
        }
    }

    pub fn center_line(&mut self, item_idx: usize, line_height: f32, viewport_h: f32) {
        let desired = (item_idx as f32) * line_height - (viewport_h * 0.5) + (line_height * 0.5);
        self.target_y = desired.clamp(0.0, self.max_y);
        if (self.target_y - self.current_y).abs() >= 0.5 {
            self.animating = true;
        }
    }

    pub fn tick(&mut self) -> bool {
        self.frame_scheduled = false;
        let diff = self.target_y - self.current_y;
        if diff.abs() < 0.5 {
            self.current_y = self.target_y;
            self.animating = false;
            false
        } else {
            self.current_y += diff * 0.25;
            self.animating = true;
            true
        }
    }

    pub fn reset(&mut self) {
        self.current_y = 0.0;
        self.target_y = 0.0;
        self.animating = false;
    }
}

pub fn session_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_DATA_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir);

    let dir = base.join("openpad-plus").join("session");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn wal_path_for(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("tab_{id}.wal"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeTone {
    #[default]
    #[serde(alias = "NotepadCharcoal")]
    Dark,
    #[serde(alias = "SoftObsidian")]
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StartupMode {
    #[default]
    RestoreSession,
    OpenNewTab,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme_tone: ThemeTone,
    pub font_family: String,
    pub font_size: f32,
    pub word_wrap: bool,
    pub tab_size: usize,
    pub show_line_numbers: bool,
    pub startup_mode: StartupMode,
    pub run_on_startup: bool,
    pub recent_files_enabled: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme_tone: ThemeTone::Dark,
            font_family: DEFAULT_EDITOR_FONT.to_owned(),
            font_size: DEFAULT_FONT_SIZE,
            word_wrap: false,
            tab_size: 4,
            show_line_numbers: true,
            startup_mode: StartupMode::RestoreSession,
            run_on_startup: false,
            recent_files_enabled: true,
        }
    }
}

impl AppSettings {
    pub const FONT_PRESETS: &'static [&'static str] = &[
        "Consolas",
        "Cascadia Code",
        "Courier New",
        "Segoe UI",
        "Georgia",
    ];

    fn store_path(session_dir: &Path) -> PathBuf {
        session_dir.join("settings.json")
    }

    pub fn load(session_dir: &Path) -> Self {
        let mut s: Self = read_bounded_string(&Self::store_path(session_dir), MAX_SETTINGS_BYTES)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        s.sanitize();
        s
    }

    pub fn sanitize(&mut self) {
        self.font_family = sanitize_font_family(&self.font_family);
        if self.tab_size != 2 && self.tab_size != 4 {
            self.tab_size = 4;
        }
        self.clamp_font_size();
    }

    pub fn save(&self, session_dir: &Path) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = write_bytes_atomic(Self::store_path(session_dir), json.as_bytes());
        }
    }

    pub fn zoom_percent(&self) -> u32 {
        let fs = if self.font_size.is_finite() {
            self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
        } else {
            DEFAULT_FONT_SIZE
        };
        ((fs / DEFAULT_FONT_SIZE) * 100.0).round() as u32
    }

    pub fn clamp_font_size(&mut self) {
        self.font_size = if self.font_size.is_finite() {
            self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE).round()
        } else {
            DEFAULT_FONT_SIZE
        };
    }
}

#[cfg(target_os = "windows")]
pub fn sync_run_on_startup(enabled: bool) {
    use std::process::Command;
    const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "OpenPad+";
    const LEGACY_VALUE_NAME: &str = "OpenPadPlus";

    // Always clean up legacy value name so duplicate startup entries never accumulate.
    let _ = Command::new("reg")
        .args(["delete", RUN_KEY, "/v", LEGACY_VALUE_NAME, "/f"])
        .status();

    if enabled {
        if let Ok(exe) = std::env::current_exe() {
            let raw = exe.to_string_lossy();
            // Reject paths containing quotes or control characters to prevent registry argument tampering.
            if raw.is_empty() || raw.chars().any(|c| c == '"' || c.is_control()) {
                return;
            }
            let quoted = format!("\"{raw}\"");
            let _ = Command::new("reg")
                .args([
                    "add", RUN_KEY, "/v", VALUE_NAME, "/t", "REG_SZ", "/d", &quoted, "/f",
                ])
                .status();
        }
    } else {
        let _ = Command::new("reg")
            .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
            .status();
    }
}

#[cfg(not(target_os = "windows"))]
pub fn sync_run_on_startup(_enabled: bool) {}

pub fn lang_badge_color(lang: SyntaxLang, light: bool) -> u32 {
    if light {
        match lang {
            SyntaxLang::Plain => 0x5C6270FF,
            SyntaxLang::Rust => 0xB45309FF,
            SyntaxLang::Python => 0x1D4ED8FF,
            SyntaxLang::Html => 0xBE123CFF,
            SyntaxLang::Json => 0x7E22CEFF,
            SyntaxLang::JavaScript => 0xA16207FF,
            SyntaxLang::Css => 0x4338CAFF,
            SyntaxLang::Bash => 0x15803DFF,
            SyntaxLang::C => 0x0369A1FF,
            SyntaxLang::Yaml => 0xA21CAFFF,
            SyntaxLang::Toml => 0x0F766EFF,
            SyntaxLang::Xml => 0x9F1239FF,
            SyntaxLang::Sql => 0x0E7490FF,
            SyntaxLang::Markdown => 0x4338CAFF,
            SyntaxLang::PowerShell => 0x0369A1FF,
        }
    } else {
        match lang {
            SyntaxLang::Plain => 0x9CA3AFFF,
            SyntaxLang::Rust => 0xFAB387FF,
            SyntaxLang::Python => 0x89B4FAFF,
            SyntaxLang::Html => 0xF38BA8FF,
            SyntaxLang::Json => 0xCBA6F7FF,
            SyntaxLang::JavaScript => 0xF9E2AFFF,
            SyntaxLang::Css => 0xB4BEFEFF,
            SyntaxLang::Bash => 0xA6E3A1FF,
            SyntaxLang::C => 0x74C7ECFF,
            SyntaxLang::Yaml => 0xF5C2E7FF,
            SyntaxLang::Toml => 0x94E2D5FF,
            SyntaxLang::Xml => 0xEBA0ACFF,
            SyntaxLang::Sql => 0x89DCEBFF,
            SyntaxLang::Markdown => 0xB4BEFEFF,
            SyntaxLang::PowerShell => 0x74C7ECFF,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub is_light: bool,
    pub canvas: u32,
    pub chrome: u32,
    pub hairline: u32,
    pub surface: u32,
    pub surface_hover: u32,
    pub active_pill: u32,
    pub active_border: u32,
    pub gutter: u32,
    pub active_line: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub accent: u32,
    pub lavender: u32,
    pub mint: u32,
    pub coral: u32,
    pub danger: u32,
    pub danger_bg: u32,
    pub danger_border: u32,
    pub selection_bg: u32,
    pub match_active_bg: u32,
    pub match_bg: u32,
    pub diff_insert_bg: u32,
    pub diff_delete_bg: u32,
    pub scrollbar_thumb: u32,
    pub keycap_bg: u32,
    pub keyword_color: u32,
    pub tag_color: u32,
    pub attr_color: u32,
    pub string_color: u32,
    pub number_color: u32,
    pub comment_color: u32,
    pub func_color: u32,
    pub op_color: u32,
    pub backdrop: u32,
}

impl ThemePalette {
    pub fn for_tone(tone: ThemeTone) -> Self {
        match tone {
            ThemeTone::Dark => Self {
                is_light: false,
                canvas: 0x1E1E1EFF,
                chrome: 0x262626FF,
                hairline: 0x333333FF,
                surface: 0x2D2D2DFF,
                surface_hover: 0x353535FF,
                active_pill: 0x2D2D2DFF,
                active_border: 0x3C3C3CFF,
                gutter: 0x1E1E1EFF,
                active_line: 0x252526FF,
                text_primary: 0xF3F3F3FF,
                text_secondary: 0xA6A6A6FF,
                text_muted: 0x7C7C7CFF,
                accent: 0x89B4FAFF,
                lavender: 0xC4B5FDFF,
                mint: 0xA6E3A1FF,
                coral: 0xF5A97FFF,
                danger: 0xF38BA8FF,
                danger_bg: 0xF38BA824,
                danger_border: 0xF38BA866,
                selection_bg: 0x89B4FA38,
                match_active_bg: 0xF5A97F44,
                match_bg: 0x89B4FA2E,
                diff_insert_bg: 0xA6E3A11F,
                diff_delete_bg: 0xF38BA81F,
                scrollbar_thumb: 0xFFFFFF2E,
                keycap_bg: 0xFFFFFF14,
                keyword_color: 0x89B4FAFF,
                tag_color: 0xF38BA8FF,
                attr_color: 0xC4B5FDFF,
                string_color: 0xA6E3A1FF,
                number_color: 0xFAB387FF,
                comment_color: 0x7C828EFF,
                func_color: 0xF9E2AFFF,
                op_color: 0xCBA6F7FF,
                backdrop: 0x0000007A,
            },
            ThemeTone::Light => Self {
                is_light: true,
                canvas: 0xEDEEF0FF,
                chrome: 0xE2E4E8FF,
                hairline: 0xD2D6DEFF,
                surface: 0xF5F6F8FF,
                surface_hover: 0xDCDEE4FF,
                active_pill: 0xF5F6F8FF,
                active_border: 0xC2C8D4FF,
                gutter: 0xE8EAEDFF,
                active_line: 0xE7E9EEFF,
                text_primary: 0x1E2026FF,
                text_secondary: 0x4B5160FF,
                text_muted: 0x5C6270FF,
                accent: 0x2563EBFF,
                lavender: 0x6D28D9FF,
                mint: 0x15803DFF,
                coral: 0xC2410CFF,
                danger: 0xBE123CFF,
                danger_bg: 0xBE123C1A,
                danger_border: 0xBE123C55,
                selection_bg: 0x2563EB2E,
                match_active_bg: 0xF59E0B33,
                match_bg: 0x2563EB22,
                diff_insert_bg: 0x16A34A1F,
                diff_delete_bg: 0xDC26261F,
                scrollbar_thumb: 0x1E202633,
                keycap_bg: 0x1E202614,
                keyword_color: 0x1D4ED8FF,
                tag_color: 0xBE123CFF,
                attr_color: 0x6D28D9FF,
                string_color: 0x15803DFF,
                number_color: 0xB45309FF,
                comment_color: 0x6B7280FF,
                func_color: 0x9A3412FF,
                op_color: 0x7E22CEFF,
                backdrop: 0x1E202644,
            },
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecentFiles {
    pub paths: Vec<String>,
}

impl RecentFiles {
    fn store_path(session_dir: &Path) -> PathBuf {
        session_dir.join("recent_files.json")
    }

    pub fn load(session_dir: &Path) -> Self {
        let mut recent: Self =
            read_bounded_string(&Self::store_path(session_dir), MAX_SETTINGS_BYTES)
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
        recent.sanitize();
        recent
    }

    pub fn sanitize(&mut self) {
        let mut clean = Vec::with_capacity(8);
        for p in self.paths.drain(..) {
            if p.is_empty() || p.len() > 1024 || p.chars().any(char::is_control) {
                continue;
            }
            if !clean.contains(&p) {
                clean.push(p);
                if clean.len() >= 8 {
                    break;
                }
            }
        }
        self.paths = clean;
    }

    pub fn save(&self, session_dir: &Path) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = write_bytes_atomic(Self::store_path(session_dir), json.as_bytes());
        }
    }

    pub fn push(&mut self, path: &Path, session_dir: &Path) {
        let s = path.to_string_lossy().into_owned();
        self.paths.retain(|existing| existing != &s);
        self.paths.insert(0, s);
        self.paths.truncate(8);
        self.save(session_dir);
    }

    pub fn remove(&mut self, path: &str, session_dir: &Path) {
        let before = self.paths.len();
        self.paths.retain(|existing| existing != path);
        if self.paths.len() != before {
            self.save(session_dir);
        }
    }

    pub fn clear(&mut self, session_dir: &Path) {
        self.paths.clear();
        self.save(session_dir);
    }
}

pub struct TabState {
    pub id: u64,
    pub title: String,
    pub file_path: Option<PathBuf>,
    pub encoding_name: &'static str,
    pub line_ending: LineEnding,
    pub saved_snapshot: String,
    pub saved_version: u64,
    pub saved_doc_version: u64,
    pub saved_len: usize,
    pub saved_crc32: u32,
    pub saved_line_ending: LineEnding,
    pub document: Document,
    pub cursor_byte: usize,
    pub selection_anchor: Option<usize>,
    pub preferred_col: Option<usize>,
    pub dirty: bool,
    pub wal_path: PathBuf,
}

impl TabState {
    pub fn new(id: u64, title: impl Into<String>, wal_path: PathBuf) -> io::Result<Self> {
        let document = Document::recover("", &wal_path)?;
        let len = document.text.len_bytes();
        let line_ending = if len == 0 {
            default_line_ending()
        } else {
            let sample_end = clamp_byte_on_rope(&document, 4096);
            detect_preferred_eol(&document.text.byte_slice(..sample_end).to_string())
        };
        let saved_doc_version = document.version();
        let mut tab = Self {
            id,
            title: title.into(),
            file_path: None,
            encoding_name: "UTF-8",
            line_ending,
            saved_snapshot: String::new(),
            saved_version: 1,
            saved_doc_version,
            saved_len: 0,
            saved_crc32: checksum(b""),
            saved_line_ending: default_line_ending(),
            document,
            cursor_byte: len,
            selection_anchor: None,
            preferred_col: None,
            dirty: false,
            wal_path,
        };
        tab.refresh_dirty();
        Ok(tab)
    }

    /// Creates an in-memory tab without a WAL file (fallback for read-only storage).
    pub fn new_in_memory(id: u64, title: impl Into<String>, wal_path: PathBuf) -> Self {
        let document = Document::in_memory("");
        let saved_doc_version = document.version();
        Self {
            id,
            title: title.into(),
            file_path: None,
            encoding_name: "UTF-8",
            line_ending: default_line_ending(),
            saved_snapshot: String::new(),
            saved_version: 1,
            saved_doc_version,
            saved_len: 0,
            saved_crc32: checksum(b""),
            saved_line_ending: default_line_ending(),
            document,
            cursor_byte: 0,
            selection_anchor: None,
            preferred_col: None,
            dirty: false,
            wal_path,
        }
    }

    pub fn open_from_disk(id: u64, file_path: PathBuf, wal_path: PathBuf) -> io::Result<Self> {
        let bytes = read_file_bytes(&file_path)?;
        let (decoded, enc_name) = decode_to_utf8(&bytes);
        let line_ending = detect_preferred_eol(&decoded);
        let saved_len = decoded.len();
        let saved_crc32 = checksum(decoded.as_bytes());
        let title = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Untitled")
            .to_owned();
        let mut document = Document::recover(&decoded, &wal_path)?;
        let _ = document.checkpoint_saved();
        let saved_doc_version = document.version();
        let mut tab = Self {
            id,
            title,
            file_path: Some(file_path),
            encoding_name: enc_name,
            line_ending,
            saved_snapshot: if decoded.len() <= MAX_SAVED_SNAPSHOT_BYTES {
                decoded
            } else {
                String::new()
            },
            saved_version: 1,
            saved_doc_version,
            saved_len,
            saved_crc32,
            saved_line_ending: line_ending,
            document,
            cursor_byte: 0,
            selection_anchor: None,
            preferred_col: None,
            dirty: false,
            wal_path,
        };
        tab.refresh_dirty();
        Ok(tab)
    }

    /// Recomputes `dirty` against the saved baseline; avoids hashing multi-MB buffers on keystrokes.
    pub fn refresh_dirty(&mut self) {
        if self.file_path.is_none() {
            self.dirty = self.document.text.len_bytes() > 0;
            return;
        }
        let len = self.document.text.len_bytes();
        if self.line_ending != self.saved_line_ending || len != self.saved_len {
            self.dirty = true;
            return;
        }
        if self.document.version() == self.saved_doc_version {
            self.dirty = false;
            return;
        }
        if len > MAX_DIRTY_HASH_BYTES {
            self.dirty = true;
            return;
        }
        let current_crc = checksum_chunks(self.document.text.chunks().map(str::as_bytes));
        self.dirty = current_crc != self.saved_crc32;
    }

    pub fn save_to(&mut self, path: PathBuf) -> io::Result<()> {
        let current = self.document.as_string();
        let normalized = normalize_line_endings(&current, self.line_ending);
        if normalized != current {
            self.document.replace_all_atomic(&normalized)?;
        }
        if let Err(err) = save_file_atomic(&path, &mut self.document) {
            self.refresh_dirty();
            return Err(err);
        }
        self.saved_len = self.document.text.len_bytes();
        self.saved_crc32 = checksum_chunks(self.document.text.chunks().map(str::as_bytes));
        self.saved_line_ending = self.line_ending;
        self.saved_doc_version = self.document.version();
        self.saved_snapshot = if normalized.len() <= MAX_SAVED_SNAPSHOT_BYTES {
            normalized
        } else {
            String::new()
        };
        self.saved_version = self.saved_version.wrapping_add(1);
        self.title = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Untitled")
            .to_owned();
        self.file_path = Some(path);
        self.dirty = false;
        Ok(())
    }

    pub fn remove_wal(&self) {
        let _ = fs::remove_file(&self.wal_path);
    }

    pub fn recover_session(dir: &Path) -> io::Result<Vec<Self>> {
        let mut tabs = Vec::new();
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(tabs),
            Err(e) => return Err(e),
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            if path.extension().and_then(|s| s.to_str()) != Some("wal") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix("tab_"))
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            if let Ok(tab) = Self::new(id, format!("Untitled {id}"), path) {
                tabs.push(tab);
            }
        }
        tabs.sort_by_key(|t| t.id);
        tabs.truncate(MAX_RECOVER_TABS);
        Ok(tabs)
    }

    pub fn syntax_lang(&self) -> SyntaxLang {
        let by_name = self
            .file_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(SyntaxLang::from_filename)
            .unwrap_or_else(|| SyntaxLang::from_filename(&self.title));

        if by_name != SyntaxLang::Plain {
            return by_name;
        }
        let sample_end = clamp_byte_on_rope(&self.document, 256);
        let sample = self.document.text.byte_slice(..sample_end).to_string();
        let trimmed = sample.trim_start();
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            SyntaxLang::Json
        } else if trimmed.starts_with("fn ")
            || trimmed.starts_with("use ")
            || trimmed.starts_with("pub fn ")
        {
            SyntaxLang::Rust
        } else if trimmed.starts_with("<!DOCTYPE") || trimmed.starts_with("<html") {
            SyntaxLang::Html
        } else {
            SyntaxLang::Plain
        }
    }

    pub fn clamp_byte(&self, mut pos: usize) -> usize {
        pos = pos.min(self.document.text.len_bytes());
        while pos > 0
            && self
                .document
                .text
                .char_to_byte(self.document.text.byte_to_char(pos))
                != pos
        {
            pos -= 1;
        }
        pos
    }

    pub fn clamp_cursor(&mut self) {
        self.cursor_byte = self.clamp_byte(self.cursor_byte);
        if let Some(a) = self.selection_anchor {
            self.selection_anchor = Some(self.clamp_byte(a));
        }
    }

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.selection_anchor?;
        let cur = self.cursor_byte.min(self.document.text.len_bytes());
        let anc = anchor.min(self.document.text.len_bytes());
        if anc == cur {
            None
        } else if anc < cur {
            Some((anc, cur))
        } else {
            Some((cur, anc))
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        let (s, e) = self.selection_range()?;
        let sc = self.document.text.byte_to_char(s);
        let ec = self.document.text.byte_to_char(e);
        Some(self.document.text.slice(sc..ec).to_string())
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
    }

    pub fn select_all(&mut self) {
        self.selection_anchor = Some(0);
        self.cursor_byte = self.document.text.len_bytes();
        self.preferred_col = None;
    }

    pub fn delete_selection(&mut self) -> io::Result<bool> {
        let Some((s, e)) = self.selection_range() else {
            return Ok(false);
        };
        self.document.replace_range(s, e - s, "")?;
        self.cursor_byte = s;
        self.selection_anchor = None;
        self.preferred_col = None;
        self.refresh_dirty();
        Ok(true)
    }

    pub fn replace_selection_or_insert(&mut self, text: &str) -> io::Result<()> {
        self.clamp_cursor();
        if let Some((s, e)) = self.selection_range() {
            self.document.replace_range(s, e - s, text)?;
            self.cursor_byte = s + text.len();
            self.selection_anchor = None;
        } else {
            let pos = self.cursor_byte;
            self.document.insert(pos, text)?;
            self.cursor_byte = pos + text.len();
        }
        self.preferred_col = None;
        self.refresh_dirty();
        Ok(())
    }

    pub fn paste_atomic(&mut self, text: &str) -> io::Result<()> {
        self.clamp_cursor();
        let cleaned = sanitize_paste_text(text);
        if cleaned.is_empty() && self.selection_range().is_none() {
            return Ok(());
        }
        let normalized = normalize_line_endings(&cleaned, self.line_ending);
        let (s, del_len) = self
            .selection_range()
            .map_or((self.cursor_byte, 0), |(a, b)| (a, b - a));
        self.document.replace_range(s, del_len, &normalized)?;
        self.cursor_byte = self.clamp_byte(s.saturating_add(normalized.len()));
        self.selection_anchor = None;
        self.preferred_col = None;
        self.refresh_dirty();
        Ok(())
    }

    fn update_anchor_for_move(&mut self, extend: bool) {
        if extend {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor_byte);
            }
        } else {
            self.selection_anchor = None;
        }
    }

    pub fn move_left_sel(&mut self, extend: bool) {
        self.clamp_cursor();
        if !extend && let Some((s, _)) = self.selection_range() {
            self.cursor_byte = s;
            self.selection_anchor = None;
            self.preferred_col = None;
            return;
        }
        self.update_anchor_for_move(extend);
        self.preferred_col = None;
        let char_idx = self.document.text.byte_to_char(self.cursor_byte);
        if char_idx > 0 {
            self.cursor_byte = self.document.text.char_to_byte(char_idx - 1);
        }
    }

    pub fn move_right_sel(&mut self, extend: bool) {
        self.clamp_cursor();
        if !extend && let Some((_, e)) = self.selection_range() {
            self.cursor_byte = e;
            self.selection_anchor = None;
            self.preferred_col = None;
            return;
        }
        self.update_anchor_for_move(extend);
        self.preferred_col = None;
        let char_idx = self.document.text.byte_to_char(self.cursor_byte);
        if char_idx < self.document.text.len_chars() {
            self.cursor_byte = self.document.text.char_to_byte(char_idx + 1);
        }
    }

    pub fn move_home_sel(&mut self, extend: bool) {
        self.clamp_cursor();
        self.update_anchor_for_move(extend);
        self.preferred_col = None;
        let line_idx = self.document.text.byte_to_line(self.cursor_byte);
        self.cursor_byte = self.document.text.line_to_byte(line_idx);
    }

    pub fn move_end_sel(&mut self, extend: bool) {
        self.clamp_cursor();
        self.update_anchor_for_move(extend);
        self.preferred_col = None;
        let line_idx = self.document.text.byte_to_line(self.cursor_byte);
        let line_start = self.document.text.line_to_byte(line_idx);
        let display_len = self.line_display_text(line_idx).len();
        self.cursor_byte = (line_start + display_len).min(self.document.text.len_bytes());
    }

    pub fn move_up_sel(&mut self, extend: bool) {
        self.clamp_cursor();
        self.update_anchor_for_move(extend);
        let char_idx = self.document.text.byte_to_char(self.cursor_byte);
        let line_idx = self.document.text.char_to_line(char_idx);
        let col = char_idx - self.document.text.line_to_char(line_idx);
        let target_col = *self.preferred_col.get_or_insert(col);
        if line_idx > 0 {
            self.set_cursor_line_col(line_idx - 1, target_col);
        } else {
            self.cursor_byte = 0;
        }
    }

    pub fn move_down_sel(&mut self, extend: bool) {
        self.clamp_cursor();
        self.update_anchor_for_move(extend);
        let char_idx = self.document.text.byte_to_char(self.cursor_byte);
        let line_idx = self.document.text.char_to_line(char_idx);
        let col = char_idx - self.document.text.line_to_char(line_idx);
        let target_col = *self.preferred_col.get_or_insert(col);
        let total = self.total_lines();
        if line_idx + 1 < total {
            self.set_cursor_line_col(line_idx + 1, target_col);
        } else {
            let last_start = self.document.text.line_to_byte(total - 1);
            let last_len = self.line_display_text(total - 1).len();
            self.cursor_byte = (last_start + last_len).min(self.document.text.len_bytes());
        }
    }

    pub fn move_word_left_sel(&mut self, extend: bool) {
        self.clamp_cursor();
        self.update_anchor_for_move(extend);
        self.preferred_col = None;
        let mut idx = self.document.text.byte_to_char(self.cursor_byte);
        while idx > 0
            && !(self.document.text.char(idx - 1).is_alphanumeric()
                || self.document.text.char(idx - 1) == '_')
        {
            idx -= 1;
        }
        while idx > 0
            && (self.document.text.char(idx - 1).is_alphanumeric()
                || self.document.text.char(idx - 1) == '_')
        {
            idx -= 1;
        }
        self.cursor_byte = self.document.text.char_to_byte(idx);
    }

    pub fn move_word_right_sel(&mut self, extend: bool) {
        self.clamp_cursor();
        self.update_anchor_for_move(extend);
        self.preferred_col = None;
        let total = self.document.text.len_chars();
        let mut idx = self.document.text.byte_to_char(self.cursor_byte);
        while idx < total
            && !(self.document.text.char(idx).is_alphanumeric()
                || self.document.text.char(idx) == '_')
        {
            idx += 1;
        }
        while idx < total
            && (self.document.text.char(idx).is_alphanumeric()
                || self.document.text.char(idx) == '_')
        {
            idx += 1;
        }
        self.cursor_byte = self.document.text.char_to_byte(idx);
    }

    pub fn set_cursor_line_col(&mut self, line_idx: usize, col_chars: usize) {
        let target_line = line_idx.min(self.total_lines().saturating_sub(1));
        let display = self.line_display_text(target_line);
        let byte_in_line: usize = display.chars().take(col_chars).map(char::len_utf8).sum();
        let line_start = self.document.text.line_to_byte(target_line);
        self.cursor_byte = self.clamp_byte(line_start + byte_in_line);
    }

    pub fn delete_forward(&mut self) -> io::Result<bool> {
        self.clamp_cursor();
        if self.delete_selection()? {
            return Ok(true);
        }
        self.preferred_col = None;
        let char_idx = self.document.text.byte_to_char(self.cursor_byte);
        if char_idx >= self.document.text.len_chars() {
            return Ok(false);
        }
        let len = self.document.text.char_to_byte(char_idx + 1) - self.cursor_byte;
        self.document.delete(self.cursor_byte, len)?;
        self.refresh_dirty();
        Ok(true)
    }

    pub fn delete_backward(&mut self) -> io::Result<bool> {
        self.clamp_cursor();
        if self.delete_selection()? {
            return Ok(true);
        }
        self.preferred_col = None;
        let char_idx = self.document.text.byte_to_char(self.cursor_byte);
        if char_idx == 0 {
            return Ok(false);
        }
        let prev_byte = self.document.text.char_to_byte(char_idx - 1);
        self.document
            .delete(prev_byte, self.cursor_byte - prev_byte)?;
        self.cursor_byte = prev_byte;
        self.refresh_dirty();
        Ok(true)
    }

    pub fn current_line_leading_indent(&self) -> String {
        let line_idx = self
            .document
            .text
            .byte_to_line(self.cursor_byte.min(self.document.text.len_bytes()));
        let display = self.line_display_text(line_idx);
        display
            .chars()
            .take_while(|&c| c == ' ' || c == '\t')
            .collect()
    }

    pub fn cursor_line_col(&self) -> (usize, usize) {
        let pos = self.cursor_byte.min(self.document.text.len_bytes());
        let char_idx = self.document.text.byte_to_char(pos);
        let line_idx = self.document.text.char_to_line(char_idx);
        (
            line_idx + 1,
            char_idx - self.document.text.line_to_char(line_idx) + 1,
        )
    }

    pub fn total_lines(&self) -> usize {
        self.document.text.len_lines().max(1)
    }

    pub fn total_chars(&self) -> usize {
        self.document.text.len_chars()
    }

    pub fn is_markdown_or_text(&self) -> bool {
        let name = self
            .file_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or(&self.title)
            .to_ascii_lowercase();
        name.ends_with(".md") || name.ends_with(".markdown") || name.ends_with(".txt")
    }

    fn replace_current_line<F>(&mut self, transform: F) -> io::Result<()>
    where
        F: FnOnce(&str) -> String,
    {
        self.clamp_cursor();
        let line_idx = self.document.text.byte_to_line(self.cursor_byte);
        let line_start = self.document.text.line_to_byte(line_idx);
        let display = self.line_display_text(line_idx);
        let orig_end = (line_start + display.len()).min(self.document.text.len_bytes());
        let updated = transform(&display);
        if updated != display {
            self.document
                .replace_range(line_start, orig_end - line_start, &updated)?;
            self.cursor_byte = self.clamp_byte(line_start + updated.len());
            self.selection_anchor = None;
            self.refresh_dirty();
        }
        Ok(())
    }

    pub fn duplicate_line(&mut self) -> io::Result<()> {
        self.clamp_cursor();
        let eol = line_ending_str(self.line_ending);
        let line_idx = self.document.text.byte_to_line(self.cursor_byte);
        let line_start = self.document.text.line_to_byte(line_idx);
        let display = self.line_display_text(line_idx);
        let insert_at = (line_start + display.len()).min(self.document.text.len_bytes());
        let payload = format!("{eol}{display}");
        self.document.replace_range(insert_at, 0, &payload)?;
        self.cursor_byte = insert_at + payload.len();
        self.selection_anchor = None;
        self.preferred_col = None;
        self.refresh_dirty();
        Ok(())
    }

    pub fn move_line_up(&mut self) -> io::Result<bool> {
        self.clamp_cursor();
        let line_idx = self.document.text.byte_to_line(self.cursor_byte);
        if line_idx == 0 {
            return Ok(false);
        }
        let eol = line_ending_str(self.line_ending);
        let prev_start = self.document.text.line_to_byte(line_idx - 1);
        let cur_start = self.document.text.line_to_byte(line_idx);
        let col = self.cursor_byte.saturating_sub(cur_start);
        let prev = self.line_display_text(line_idx - 1);
        let cur = self.line_display_text(line_idx);
        let cur_end = (cur_start + cur.len()).min(self.document.text.len_bytes());
        self.document.replace_range(
            prev_start,
            cur_end - prev_start,
            &format!("{cur}{eol}{prev}"),
        )?;
        self.cursor_byte = self.clamp_byte(prev_start + col.min(cur.len()));
        self.selection_anchor = None;
        self.refresh_dirty();
        Ok(true)
    }

    pub fn move_line_down(&mut self) -> io::Result<bool> {
        self.clamp_cursor();
        let line_idx = self.document.text.byte_to_line(self.cursor_byte);
        if line_idx + 1 >= self.total_lines() {
            return Ok(false);
        }
        let eol = line_ending_str(self.line_ending);
        let cur_start = self.document.text.line_to_byte(line_idx);
        let col = self.cursor_byte.saturating_sub(cur_start);
        let cur = self.line_display_text(line_idx);
        let next_start = self.document.text.line_to_byte(line_idx + 1);
        let next = self.line_display_text(line_idx + 1);
        let next_end = (next_start + next.len()).min(self.document.text.len_bytes());
        self.document.replace_range(
            cur_start,
            next_end - cur_start,
            &format!("{next}{eol}{cur}"),
        )?;
        self.cursor_byte = self.clamp_byte(cur_start + next.len() + eol.len() + col.min(cur.len()));
        self.selection_anchor = None;
        self.refresh_dirty();
        Ok(true)
    }

    pub fn toggle_line_comment(&mut self) -> io::Result<()> {
        let (prefix, suffix) = self.syntax_lang().comment_prefix();
        self.replace_current_line(|display| {
            let trimmed = display.trim_start();
            let indent = &display[..display.len().saturating_sub(trimmed.len())];
            let tp = prefix.trim_end();
            let ts = suffix.trim_start();
            if let Some(inner) = trimmed.strip_prefix(prefix).and_then(|s| {
                if suffix.is_empty() {
                    Some(s)
                } else {
                    s.strip_suffix(suffix)
                }
            }) {
                format!("{indent}{inner}")
            } else if let Some(inner) = trimmed.strip_prefix(tp).and_then(|s| {
                if ts.is_empty() {
                    Some(s)
                } else {
                    s.strip_suffix(ts)
                }
            }) {
                format!("{indent}{}", inner.trim_start())
            } else {
                format!("{indent}{prefix}{trimmed}{suffix}")
            }
        })
    }

    pub fn set_heading_prefix(&mut self, level: usize) -> io::Result<()> {
        let level = level.min(6);
        self.replace_current_line(|display| {
            let body = display.trim_start_matches('#').trim_start();
            if level == 0 {
                body.to_owned()
            } else {
                format!("{} {body}", "#".repeat(level))
            }
        })
    }

    pub fn toggle_list_prefix(&mut self, prefix: &str) -> io::Result<()> {
        self.replace_current_line(|display| {
            display
                .strip_prefix(prefix)
                .map_or_else(|| format!("{prefix}{display}"), str::to_owned)
        })
    }

    pub fn indent_line(&mut self, outdent: bool, tab_size: usize) -> io::Result<()> {
        let spaces = " ".repeat(tab_size);
        self.replace_current_line(|display| {
            if outdent {
                if let Some(rest) = display.strip_prefix(&spaces) {
                    rest.to_owned()
                } else if let Some(rest) = display.strip_prefix('\t') {
                    rest.to_owned()
                } else {
                    let lead_spaces = display.bytes().take_while(|&b| b == b' ').count();
                    display[lead_spaces.min(tab_size)..].to_owned()
                }
            } else {
                format!("{spaces}{display}")
            }
        })
    }

    pub fn insert_markdown_wrap(
        &mut self,
        open: &str,
        close: &str,
        placeholder: &str,
    ) -> io::Result<()> {
        self.clamp_cursor();
        let inner = self
            .selected_text()
            .unwrap_or_else(|| placeholder.to_owned());
        let snippet = format!("{open}{inner}{close}");
        let (s, del_len) = self
            .selection_range()
            .map_or((self.cursor_byte, 0), |(a, b)| (a, b - a));
        self.document.replace_range(s, del_len, &snippet)?;
        self.cursor_byte = s + open.len() + inner.len();
        self.selection_anchor = None;
        self.refresh_dirty();
        Ok(())
    }

    pub fn clear_line_markdown_formatting(&mut self) -> io::Result<()> {
        self.replace_current_line(|display| {
            display
                .trim_start_matches('#')
                .trim_start()
                .replace("**", "")
                .replace("~~", "")
                .replace(['*', '_', '`'], "")
        })
    }

    pub fn clear_all(&mut self) -> io::Result<()> {
        if self.document.text.len_bytes() > 0 {
            self.document.replace_all_atomic("")?;
            self.cursor_byte = 0;
            self.selection_anchor = None;
            self.preferred_col = None;
            self.refresh_dirty();
        }
        Ok(())
    }

    pub fn line_display_text(&self, line_idx: usize) -> String {
        if line_idx >= self.document.text.len_lines() {
            return String::new();
        }
        self.document
            .text
            .line(line_idx)
            .to_string()
            .trim_end_matches(&['\r', '\n'][..])
            .to_owned()
    }

    /// Reads at most `max_bytes` of `line_idx` without cloning ultra-long single lines.
    /// Returns `(display_text, was_truncated)`.
    pub fn line_display_prefix(&self, line_idx: usize, max_bytes: usize) -> (String, bool) {
        if line_idx >= self.document.text.len_lines() {
            return (String::new(), false);
        }
        let line = self.document.text.line(line_idx);
        let total = line.len_bytes();
        let truncated = total > max_bytes;
        let mut end = total.min(max_bytes);
        while end > 0 && line.char_to_byte(line.byte_to_char(end)) != end {
            end -= 1;
        }
        let text = line
            .byte_slice(..end)
            .to_string()
            .trim_end_matches(&['\r', '\n'][..])
            .to_owned();
        (text, truncated)
    }

    pub fn convert_line_endings(&mut self, target: LineEnding) -> io::Result<()> {
        let target = if target == LineEnding::Cr {
            LineEnding::Lf
        } else {
            target
        };
        self.line_ending = target;
        let current = self.document.as_string();
        let converted = normalize_line_endings(&current, target);
        if converted != current {
            self.replace_all_text(&converted)?;
        }
        self.refresh_dirty();
        Ok(())
    }

    pub fn current_word_context(&self) -> (String, Option<String>) {
        let end = self.cursor_byte.min(self.document.text.len_bytes());
        let mut start = end.saturating_sub(128);
        while start > 0
            && self
                .document
                .text
                .char_to_byte(self.document.text.byte_to_char(start))
                != start
        {
            start -= 1;
        }
        let before = self.document.text.byte_slice(start..end).to_string();
        let mut tokens: Vec<&str> = before
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|s| !s.is_empty())
            .collect();
        if before
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            let prefix = tokens.pop().unwrap_or_default().to_owned();
            (prefix, tokens.pop().map(str::to_owned))
        } else {
            (String::new(), tokens.pop().map(str::to_owned))
        }
    }

    pub fn read_byte_slice(&self, start: usize, end: usize) -> Vec<u8> {
        let len = self.document.text.len_bytes();
        let (s, e) = (start.min(len), end.min(len));
        if s >= e {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(e - s);
        let (mut chunk, mut chunk_byte_idx, _, _) = self.document.text.chunk_at_byte(s);
        let mut pos = s;
        while pos < e {
            let off = pos - chunk_byte_idx;
            let take = (chunk.len() - off).min(e - pos);
            out.extend_from_slice(&chunk.as_bytes()[off..off + take]);
            pos += take;
            if pos < e {
                let next = self.document.text.chunk_at_byte(pos);
                chunk = next.0;
                chunk_byte_idx = next.1;
            }
        }
        out
    }

    pub fn replace_all_text(&mut self, new_text: &str) -> io::Result<()> {
        self.document.replace_all_atomic(new_text)?;
        self.cursor_byte = self.clamp_byte(self.cursor_byte);
        self.selection_anchor = None;
        self.refresh_dirty();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_wal(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("openpad-plus-wal_{tag}_{nanos}.wal"))
    }

    #[test]
    fn line_ending_switches_on_empty_and_multiline_tabs() -> io::Result<()> {
        let wal = temp_wal("eol");
        let mut tab = TabState::new(1, "Untitled 1", wal.clone())?;
        // Switching on an empty tab updates the explicit line_ending state.
        tab.convert_line_endings(LineEnding::Lf)?;
        assert_eq!(tab.line_ending, LineEnding::Lf);
        tab.convert_line_endings(LineEnding::Crlf)?;
        assert_eq!(tab.line_ending, LineEnding::Crlf);

        tab.replace_all_text("a\nb\nc")?;
        tab.convert_line_endings(LineEnding::Crlf)?;
        assert_eq!(tab.document.as_string(), "a\r\nb\r\nc");
        tab.convert_line_endings(LineEnding::Lf)?;
        assert_eq!(tab.document.as_string(), "a\nb\nc");

        let _ = fs::remove_file(wal);
        Ok(())
    }

    #[test]
    fn selection_replace_and_clear_all_undo_atomically() -> io::Result<()> {
        let wal = temp_wal("sel");
        let mut tab = TabState::new(1, "Untitled 1", wal.clone())?;
        tab.paste_atomic("hello world")?;
        tab.selection_anchor = Some(6);
        tab.cursor_byte = 11;
        assert_eq!(tab.selected_text().as_deref(), Some("world"));

        tab.paste_atomic("openpad\nnext")?;
        assert_eq!(
            tab.document.as_string(),
            "hello openpad\r\nnext"
                .replace("\r\n", line_ending_str(tab.line_ending))
                .as_str()
        );
        assert!(tab.document.undo()?);
        assert_eq!(tab.document.as_string(), "hello world");

        tab.clear_all()?;
        assert_eq!(tab.document.as_string(), "");
        assert!(tab.document.undo()?);
        assert_eq!(tab.document.as_string(), "hello world");

        let _ = fs::remove_file(wal);
        Ok(())
    }

    #[test]
    fn hostile_settings_and_recent_files_sanitize_safely() {
        let mut s = AppSettings {
            font_family: format!("  Bad\0Font\n{}", "X".repeat(200)),
            font_size: f32::NAN,
            tab_size: 999,
            ..Default::default()
        };
        s.sanitize();
        assert_eq!(s.font_size, 15.0);
        assert_eq!(s.tab_size, 4);
        assert!(s.font_family.len() <= MAX_FONT_FAMILY_CHARS);
        assert!(!s.font_family.contains('\0'));

        s.font_size = 99999.0;
        s.clamp_font_size();
        assert_eq!(s.font_size, 22.0);
        s.font_size = 0.0;
        s.clamp_font_size();
        assert_eq!(s.font_size, 12.0);

        let mut r = RecentFiles {
            paths: (0..25).map(|i| format!("C:/tmp/file_{i}.txt")).collect(),
        };
        r.paths.insert(0, String::new());
        r.paths.insert(1, "bad\0path".to_owned());
        r.sanitize();
        assert_eq!(r.paths.len(), 8);
        assert!(!r.paths.iter().any(|p| p.is_empty() || p.contains('\0')));

        let mut scroller = SmoothScroller::new();
        scroller.set_bounds(100, f32::NAN, f32::INFINITY, f32::NEG_INFINITY);
        scroller.on_wheel(f32::NAN);
        assert!(scroller.current_y.is_finite() && scroller.target_y.is_finite());
    }

    #[test]
    fn comment_toggle_and_unicode_paste_never_panic() -> io::Result<()> {
        let wal = temp_wal("comment_unicode");
        let mut tab = TabState::new(1, "index.html", wal.clone())?;
        // Guard against short delimiters where prefix and suffix overlap.
        tab.paste_atomic("<!-->")?;
        tab.toggle_line_comment()?;
        tab.paste_atomic("<!--")?;
        tab.toggle_line_comment()?;

        // Combining diacritics, ZWJ emoji, RTL text, and null bytes.
        tab.replace_all_text("")?;
        tab.paste_atomic(&format!("hi\0e\u{0301}👨‍👩‍👧‍👦مرحبا{}", "é".repeat(200)))?;
        assert!(!tab.document.as_string().contains('\0'));
        tab.select_all();
        assert!(tab.selected_text().is_some());
        tab.move_left_sel(true);
        tab.move_word_left_sel(false);
        tab.move_word_right_sel(true);
        let _ = tab.syntax_lang();

        let _ = fs::remove_file(wal);
        Ok(())
    }

    #[test]
    fn smart_dirty_tracks_untitled_saved_and_line_endings() -> io::Result<()> {
        let wal1 = temp_wal("dirty_untitled");
        let mut untitled = TabState::new(1, "Untitled 1", wal1.clone())?;
        assert!(!untitled.dirty);
        untitled.replace_selection_or_insert("hi")?;
        assert!(untitled.dirty);
        assert!(untitled.delete_backward()?);
        assert!(untitled.dirty);
        assert!(untitled.delete_backward()?);
        assert!(!untitled.dirty);
        let _ = fs::remove_file(wal1);

        let wal2 = temp_wal("dirty_saved");
        let disk = std::env::temp_dir().join(format!(
            "openpad-plus-saved_{}.txt",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&disk, "hello")?;
        let mut saved = TabState::open_from_disk(2, disk.clone(), wal2.clone())?;
        assert!(!saved.dirty);

        saved.cursor_byte = 5;
        saved.replace_selection_or_insert("!")?;
        assert!(saved.dirty);
        assert!(saved.delete_backward()?);
        assert!(!saved.dirty);

        saved.replace_selection_or_insert(" world")?;
        assert!(saved.dirty);
        assert!(saved.document.undo()?);
        saved.refresh_dirty();
        assert!(!saved.dirty);

        // Failed Save As to a reserved name leaves dirty state accurate.
        saved.replace_selection_or_insert("!")?;
        let bad = disk.parent().unwrap().join("CON.txt");
        assert!(saved.save_to(bad).is_err());
        assert!(saved.dirty);
        assert!(saved.delete_backward()?);
        assert!(!saved.dirty);

        let orig_eol = saved.line_ending;
        let other_eol = if orig_eol == LineEnding::Lf {
            LineEnding::Crlf
        } else {
            LineEnding::Lf
        };
        saved.convert_line_endings(other_eol)?;
        assert!(saved.dirty);
        saved.convert_line_endings(orig_eol)?;
        assert!(!saved.dirty);

        let _ = fs::remove_file(wal2);
        let _ = fs::remove_file(disk);
        Ok(())
    }

    #[test]
    fn line_display_prefix_and_in_memory_tab_are_safe() -> io::Result<()> {
        let wal = temp_wal("prefix");
        let mut tab = TabState::new_in_memory(9, "Untitled 9", wal);
        assert!(!tab.document.has_wal());

        let long_utf8 = "é".repeat(20_000);
        tab.replace_all_text(&long_utf8)?;
        let (prefix, truncated) = tab.line_display_prefix(0, 16 * 1024);
        assert!(truncated);
        assert!(prefix.len() <= 16 * 1024);
        assert!(prefix.chars().all(|c| c == 'é'));

        let missing = std::env::temp_dir().join("openpad-plus-nonexistent-session-dir-check");
        assert!(TabState::recover_session(&missing)?.is_empty());
        Ok(())
    }
}
