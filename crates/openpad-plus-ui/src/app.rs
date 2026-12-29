use crate::editor_view::{EditorEvent, EditorView};
use crate::palette::{CommandPalette, PaletteCommand};
use crate::status_bar::render_status_bar;
use crate::tabs::{
    AppSettings, DEFAULT_EDITOR_FONT, DEFAULT_FONT_SIZE, RecentFiles, SmoothScroller, StartupMode,
    TabState, ThemePalette, ThemeTone, UI_FONT, session_dir, sync_run_on_startup, wal_path_for,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use openpad_plus_core::macro_rec::MacroAction;
use openpad_plus_core::search::{find_all_str, replace_all};
use openpad_plus_engines::diff::{DiffCache, DiffLine, DiffTag};
use openpad_plus_engines::encoding::LineEnding;
use openpad_plus_engines::hex_view::{format_hex_slice, total_hex_pages};
use openpad_plus_engines::json_engine::{JsonTreeCache, MAX_JSON_BYTES};
use std::path::PathBuf;

const DIFF_ROW_HEIGHT: f32 = 22.0;
const JSON_ROW_HEIGHT: f32 = 26.0;
const PANEL_OVERSCAN: usize = 3;
const MAX_DIFF_BYTES: usize = 4 * 1024 * 1024;
const MAX_FIND_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_FIND_QUERY_LEN: usize = 1024;
const MAX_GOTO_INPUT_LEN: usize = 16;
const MAX_FONT_INPUT_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceMode {
    Editor,
    SplitDiff,
    JsonTree,
    Hex,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopMenu {
    None,
    File,
    Edit,
    View,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MdMenu {
    None,
    Heading,
    List,
    Table,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FindField {
    Query,
    Replace,
}

#[derive(Debug, Default)]
struct FindBarState {
    open: bool,
    show_replace: bool,
    active_field: Option<FindField>,
    query: String,
    query_cursor: usize,
    replacement: String,
    replace_cursor: usize,
    use_regex: bool,
    case_sensitive: bool,
    last_status: String,
    matches: Vec<(usize, usize)>,
    match_previews: Vec<(usize, usize, String)>,
    show_matches_dropdown: bool,
    active_match_idx: Option<usize>,
}

fn clamp_utf8(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn prev_char(s: &str, idx: usize) -> usize {
    s[..clamp_utf8(s, idx)]
        .char_indices()
        .next_back()
        .map_or(0, |(i, _)| i)
}

fn next_char(s: &str, idx: usize) -> usize {
    let idx = clamp_utf8(s, idx);
    s[idx..]
        .chars()
        .next()
        .map_or(s.len(), |c| idx + c.len_utf8())
}

fn word_left(s: &str, idx: usize) -> usize {
    let mut pos = clamp_utf8(s, idx);
    while pos > 0
        && !s[prev_char(s, pos)..pos]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        pos = prev_char(s, pos);
    }
    while pos > 0
        && s[prev_char(s, pos)..pos]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        pos = prev_char(s, pos);
    }
    pos
}

fn word_right(s: &str, idx: usize) -> usize {
    let mut pos = clamp_utf8(s, idx);
    while pos < s.len()
        && !s[pos..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        pos = next_char(s, pos);
    }
    while pos < s.len()
        && s[pos..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        pos = next_char(s, pos);
    }
    pos
}

impl FindBarState {
    fn active_mut(&mut self) -> (&mut String, &mut usize) {
        match self.active_field.unwrap_or(FindField::Query) {
            FindField::Query => (&mut self.query, &mut self.query_cursor),
            FindField::Replace => (&mut self.replacement, &mut self.replace_cursor),
        }
    }

    fn insert(&mut self, text: &str) {
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            return;
        }
        let (buf, cur) = self.active_mut();
        if buf.len() >= MAX_FIND_QUERY_LEN {
            return;
        }
        let remaining = MAX_FIND_QUERY_LEN - buf.len();
        let mut take_len = filtered.len().min(remaining);
        while take_len > 0 && !filtered.is_char_boundary(take_len) {
            take_len -= 1;
        }
        if take_len == 0 {
            return;
        }
        *cur = clamp_utf8(buf, *cur);
        buf.insert_str(*cur, &filtered[..take_len]);
        *cur += take_len;
        self.last_status.clear();
    }

    fn backspace(&mut self) {
        let (buf, cur) = self.active_mut();
        let end = clamp_utf8(buf, *cur);
        if end > 0 {
            let start = prev_char(buf, end);
            buf.drain(start..end);
            *cur = start;
            self.last_status.clear();
        }
    }

    fn delete_fwd(&mut self) {
        let (buf, cur) = self.active_mut();
        let start = clamp_utf8(buf, *cur);
        if start < buf.len() {
            buf.drain(start..next_char(buf, start));
            self.last_status.clear();
        }
    }

    fn build_pattern(&self) -> String {
        let base = if self.use_regex {
            self.query.clone()
        } else {
            regex_escape(&self.query)
        };
        if self.case_sensitive {
            base
        } else {
            format!("(?i){base}")
        }
    }
}

fn regex_escape(literal: &str) -> String {
    let mut out = String::with_capacity(literal.len());
    for c in literal.chars() {
        if "\\.^$|?*+()[]{}".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn render_input_with_caret(
    text: String,
    cursor: usize,
    placeholder: &'static str,
    focused: bool,
    palette: ThemePalette,
    font_family: SharedString,
) -> AnyElement {
    let caret = || {
        div()
            .w(px(2.))
            .h(px(14.))
            .rounded(px(1.))
            .bg(rgba(palette.accent))
    };
    let run_for = |s: &str, color: u32| TextRun {
        len: s.len(),
        font: gpui::font(font_family.clone()),
        color: rgba(color).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    if text.is_empty() {
        return div()
            .font_family(font_family.clone())
            .flex()
            .flex_row()
            .items_center()
            .min_h(px(18.))
            .when(focused, |el| el.child(caret()))
            .child(
                StyledText::new(placeholder)
                    .with_runs(vec![run_for(placeholder, palette.text_muted)]),
            )
            .into_any_element();
    }
    let cur = clamp_utf8(&text, cursor);
    let before = text[..cur].to_owned();
    let after = text[cur..].to_owned();
    div()
        .font_family(font_family.clone())
        .flex()
        .flex_row()
        .items_center()
        .min_h(px(18.))
        .overflow_hidden()
        .when(!before.is_empty(), |el| {
            let r = run_for(&before, palette.text_primary);
            el.child(StyledText::new(before).with_runs(vec![r]))
        })
        .when(focused, |el| el.child(caret()))
        .when(!after.is_empty(), |el| {
            let r = run_for(&after, palette.text_primary);
            el.child(StyledText::new(after).with_runs(vec![r]))
        })
        .into_any_element()
}

fn build_markdown_table(cols: usize, rows: usize) -> String {
    let (cols, rows) = (cols.max(1), rows.max(1));
    let mut out = String::from("|");
    for c in 1..=cols {
        out.push_str(&format!(" Col {c} |"));
    }
    out.push_str("\n|");
    for _ in 1..=cols {
        out.push_str(" --- |");
    }
    for _ in 0..rows {
        out.push_str("\n|");
        for _ in 1..=cols {
            out.push_str("     |");
        }
    }
    out.push('\n');
    out
}

pub struct OpenPadPlusApp {
    session_path: PathBuf,
    settings: AppSettings,
    tabs: Vec<Entity<TabState>>,
    active_idx: usize,
    next_tab_id: u64,
    recent_files: RecentFiles,
    rail_open: bool,
    mode: WorkspaceMode,
    open_menu: TopMenu,
    hex_page: usize,
    md_bar_override: Option<bool>,
    md_menu: MdMenu,
    md_table_hover: (usize, usize),
    diff_cache: DiffCache,
    diff_cache_key: Option<(u64, u64, usize, usize)>,
    diff_rows: Vec<DiffLine>,
    diff_label: String,
    diff_scroller: SmoothScroller,
    json_cache: JsonTreeCache,
    json_entries: Vec<(String, String)>,
    json_error: Option<String>,
    json_empty: bool,
    json_entries_key: Option<(u64, u64)>,
    json_scroller: SmoothScroller,
    find_cache_key: Option<(u64, u64, String, bool, bool)>,
    find_cached_info: String,
    goto_open: bool,
    goto_input: String,
    goto_cursor: usize,
    goto_focus: FocusHandle,
    font_input: String,
    font_input_cursor: usize,
    font_input_focus: FocusHandle,
    editor: Entity<EditorView>,
    palette: CommandPalette,
    palette_focus: FocusHandle,
    find: FindBarState,
    find_focus: FocusHandle,
    status_notice: Option<(String, bool)>,
    _editor_sub: Subscription,
}

impl OpenPadPlusApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session_path = session_dir();
        let settings = AppSettings::load(&session_path);
        let recent_files = RecentFiles::load(&session_path);
        let recovered = if settings.startup_mode == StartupMode::RestoreSession {
            TabState::recover_session(&session_path).unwrap_or_default()
        } else {
            Vec::new()
        };

        let mut tabs = Vec::new();
        let mut max_id = 0u64;
        let mut status_notice = None;
        for tab in recovered {
            max_id = max_id.max(tab.id);
            tabs.push(cx.new(|_| tab));
        }
        if tabs.is_empty() {
            max_id = 1;
            let primary_wal = wal_path_for(&session_path, 1);
            let initial = match TabState::new(1, "Untitled 1", primary_wal) {
                Ok(tab) => tab,
                Err(_) => {
                    let fb_dir = std::env::temp_dir()
                        .join(format!("openpad-plus-fallback-{}", std::process::id()));
                    let _ = std::fs::create_dir_all(&fb_dir);
                    let fb_wal = wal_path_for(&fb_dir, 1);
                    match TabState::new(1, "Untitled 1", fb_wal.clone()) {
                        Ok(tab) => tab,
                        Err(e) => {
                            status_notice = Some((
                                format!(
                                    "Session journal unavailable ({e}); edits stay in memory until saved."
                                ),
                                true,
                            ));
                            TabState::new_in_memory(1, "Untitled 1", fb_wal)
                        }
                    }
                }
            };
            tabs.push(cx.new(|_| initial));
        }

        let theme = ThemePalette::for_tone(settings.theme_tone);
        let (ff, fs, wrap, ts, ln) = (
            settings.font_family.clone(),
            settings.font_size,
            settings.word_wrap,
            settings.tab_size,
            settings.show_line_numbers,
        );
        let font_input = settings.font_family.clone();
        let font_input_cursor = font_input.len();

        let editor = cx.new(|cx| {
            let mut ed = EditorView::new(tabs[0].clone(), cx);
            ed.apply_settings(theme, ff, fs, wrap, ts, ln);
            ed
        });
        let editor_sub =
            cx.subscribe_in(&editor, window, |this, _, event, window, cx| match event {
                EditorEvent::StateChanged => cx.notify(),
                EditorEvent::NewTab => this.new_tab(window, cx),
                EditorEvent::CloseTab => this.close_tab(this.active_idx, window, cx),
                EditorEvent::OpenFile => this.open_file_dialog(window, cx),
                EditorEvent::SaveFile { save_as } => this.save_active_tab(*save_as, window, cx),
                EditorEvent::ToggleFind { replace } => this.toggle_find(*replace, window, cx),
                EditorEvent::ToggleGoToLine => this.toggle_goto(window, cx),
                EditorEvent::TogglePalette => this.toggle_palette(window, cx),
                EditorEvent::OpenSettings => this.set_mode(WorkspaceMode::Settings, window, cx),
                EditorEvent::ToggleMarkdownBar => {
                    this.md_bar_override = Some(!this.is_markdown_bar_visible(cx));
                    this.md_menu = MdMenu::None;
                    cx.notify();
                }
                EditorEvent::ZoomDelta(delta) => this.adjust_font_size(*delta as f32, cx),
                EditorEvent::ZoomReset => this.set_font_size(DEFAULT_FONT_SIZE, cx),
            });

        editor.clone().update(cx, |ed, cx| ed.focus(window, cx));

        Self {
            session_path,
            settings,
            tabs,
            active_idx: 0,
            next_tab_id: max_id + 1,
            recent_files,
            rail_open: true,
            mode: WorkspaceMode::Editor,
            open_menu: TopMenu::None,
            hex_page: 0,
            md_bar_override: None,
            md_menu: MdMenu::None,
            md_table_hover: (3, 3),
            diff_cache: DiffCache::new(),
            diff_cache_key: None,
            diff_rows: Vec::new(),
            diff_label: String::new(),
            diff_scroller: SmoothScroller::new(),
            json_cache: JsonTreeCache::new(),
            json_entries: Vec::new(),
            json_error: None,
            json_empty: true,
            json_entries_key: None,
            json_scroller: SmoothScroller::new(),
            find_cache_key: None,
            find_cached_info: String::new(),
            goto_open: false,
            goto_input: String::new(),
            goto_cursor: 0,
            goto_focus: cx.focus_handle(),
            font_input,
            font_input_cursor,
            font_input_focus: cx.focus_handle(),
            editor,
            palette: CommandPalette::new(),
            palette_focus: cx.focus_handle(),
            find: FindBarState::default(),
            find_focus: cx.focus_handle(),
            status_notice,
            _editor_sub: editor_sub,
        }
    }

    fn theme(&self) -> ThemePalette {
        ThemePalette::for_tone(self.settings.theme_tone)
    }

    fn sync_editor_settings(&mut self, cx: &mut Context<Self>) {
        let (theme, ff, fs, wrap, ts, ln) = (
            self.theme(),
            self.settings.font_family.clone(),
            self.settings.font_size,
            self.settings.word_wrap,
            self.settings.tab_size,
            self.settings.show_line_numbers,
        );
        self.editor.update(cx, |ed, cx| {
            ed.apply_settings(theme, ff, fs, wrap, ts, ln);
            cx.notify();
        });
    }

    fn save_settings(&self) {
        self.settings.save(&self.session_path);
    }

    fn adjust_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.set_font_size(self.settings.font_size + delta, cx);
    }

    fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        self.settings.font_size = size;
        self.settings.clamp_font_size();
        self.save_settings();
        self.sync_editor_settings(cx);
        cx.notify();
    }

    fn set_font_family(&mut self, family: String, cx: &mut Context<Self>) {
        let val = if family.trim().is_empty() {
            DEFAULT_EDITOR_FONT.to_owned()
        } else {
            family.trim().to_owned()
        };
        self.settings.font_family = val.clone();
        self.font_input = val;
        self.font_input_cursor = self.font_input.len();
        self.save_settings();
        self.sync_editor_settings(cx);
        cx.notify();
    }

    fn is_markdown_bar_visible(&self, cx: &App) -> bool {
        if self.mode != WorkspaceMode::Editor {
            return false;
        }
        self.md_bar_override
            .unwrap_or_else(|| self.tabs[self.active_idx].read(cx).is_markdown_or_text())
    }

    fn close_overlays(&mut self, cx: &mut Context<Self>) {
        self.open_menu = TopMenu::None;
        self.md_menu = MdMenu::None;
        self.find.show_matches_dropdown = false;
        self.editor
            .update(cx, |ed, _| ed.cancel_transient_interactions());
    }

    fn toggle_top_menu(&mut self, menu: TopMenu, cx: &mut Context<Self>) {
        let next = if self.open_menu == menu {
            TopMenu::None
        } else {
            menu
        };
        self.close_overlays(cx);
        self.open_menu = next;
        cx.notify();
    }

    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let wal_path = wal_path_for(&self.session_path, id);
        let tab = match TabState::new(id, format!("Untitled {id}"), wal_path.clone()) {
            Ok(tab) => {
                self.status_notice = None;
                tab
            }
            Err(e) => {
                self.status_notice = Some((
                    format!("Journal unavailable ({e}); new tab opened in memory."),
                    true,
                ));
                TabState::new_in_memory(id, format!("Untitled {id}"), wal_path)
            }
        };
        let entity = cx.new(|_| tab);
        self.tabs.push(entity.clone());
        self.active_idx = self.tabs.len() - 1;
        self.mode = WorkspaceMode::Editor;
        self.close_overlays(cx);
        self.hex_page = 0;
        self.md_bar_override = None;
        self.sync_editor_settings(cx);
        self.editor.update(cx, |ed, cx| {
            ed.set_active_tab(entity, cx);
            ed.focus(window, cx);
        });
        cx.notify();
    }

    fn open_file_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        if let Some(path) = rfd::FileDialog::new().pick_file() {
            self.open_path(path, window, cx);
        }
    }

    fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(existing) = self
            .tabs
            .iter()
            .position(|t| t.read(cx).file_path.as_ref() == Some(&path))
        {
            self.switch_tab(existing, window, cx);
            return;
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        match TabState::open_from_disk(id, path.clone(), wal_path_for(&self.session_path, id)) {
            Ok(tab) => {
                if self.settings.recent_files_enabled {
                    self.recent_files.push(&path, &self.session_path);
                }
                self.status_notice = None;
                let entity = cx.new(|_| tab);
                self.tabs.push(entity.clone());
                self.active_idx = self.tabs.len() - 1;
                self.mode = WorkspaceMode::Editor;
                self.close_overlays(cx);
                self.hex_page = 0;
                self.md_bar_override = None;
                self.sync_editor_settings(cx);
                self.editor.update(cx, |ed, cx| {
                    ed.set_active_tab(entity, cx);
                    ed.focus(window, cx);
                });
                cx.notify();
            }
            Err(err) => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                self.status_notice = Some((format!("Could not open {name}: {err}"), true));
                cx.notify();
            }
        }
    }

    fn save_active_tab(&mut self, save_as: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        let active = self.tabs[self.active_idx].clone();
        let existing_path = active.read(cx).file_path.clone();
        let target_path = if save_as || existing_path.is_none() {
            rfd::FileDialog::new()
                .set_file_name(&active.read(cx).title)
                .save_file()
        } else {
            existing_path
        };
        if let Some(path) = target_path {
            let mut save_res = Ok(());
            active.update(cx, |tab, cx| {
                save_res = tab.save_to(path.clone());
                if save_res.is_ok() {
                    cx.notify();
                }
            });
            match save_res {
                Ok(()) => {
                    if self.settings.recent_files_enabled {
                        self.recent_files.push(&path, &self.session_path);
                    }
                    self.status_notice = None;
                    self.editor.update(cx, |ed, cx| ed.refresh_caches(cx));
                    cx.notify();
                }
                Err(err) => {
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                    self.status_notice = Some((format!("Could not save {name}: {err}"), true));
                    cx.notify();
                }
            }
        }
    }

    fn close_tab(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        if idx >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(idx);
        removed.read(cx).remove_wal();
        if self.tabs.is_empty() {
            cx.quit();
            return;
        }
        if idx < self.active_idx {
            self.active_idx -= 1;
        } else if self.active_idx >= self.tabs.len() {
            self.active_idx = self.tabs.len() - 1;
        }
        self.diff_cache_key = None;
        self.json_entries_key = None;
        self.find_cache_key = None;
        self.find.matches.clear();
        self.find.match_previews.clear();
        self.find.active_match_idx = None;
        self.find.show_matches_dropdown = false;
        let target = self.tabs[self.active_idx].clone();
        self.editor.update(cx, |ed, cx| {
            ed.clear_search_highlights(cx);
            ed.set_active_tab(target, cx);
            if self.mode == WorkspaceMode::Editor {
                ed.focus(window, cx);
            }
        });
        cx.notify();
    }

    fn switch_tab(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if idx >= self.tabs.len() {
            return;
        }
        self.active_idx = idx;
        self.hex_page = 0;
        self.md_bar_override = None;
        self.close_overlays(cx);
        if self.mode == WorkspaceMode::Settings {
            self.mode = WorkspaceMode::Editor;
        }
        self.sync_editor_settings(cx);
        let target = self.tabs[idx].clone();
        self.editor.update(cx, |ed, cx| {
            ed.set_active_tab(target, cx);
            if self.mode == WorkspaceMode::Editor {
                ed.focus(window, cx);
            }
        });
        cx.notify();
    }

    fn set_mode(&mut self, mode: WorkspaceMode, window: &mut Window, cx: &mut Context<Self>) {
        let leaving_settings =
            self.mode == WorkspaceMode::Settings && mode != WorkspaceMode::Settings;
        self.mode = mode;
        self.close_overlays(cx);
        if leaving_settings || mode == WorkspaceMode::Editor {
            self.sync_editor_settings(cx);
        }
        match mode {
            WorkspaceMode::Editor => {
                self.editor.update(cx, |ed, cx| ed.focus(window, cx));
            }
            WorkspaceMode::SplitDiff => {
                self.diff_scroller.reset();
                self.ensure_diff_cached(cx);
            }
            WorkspaceMode::JsonTree => {
                self.json_scroller.reset();
                self.ensure_json_cached(cx);
            }
            WorkspaceMode::Hex | WorkspaceMode::Settings => {}
        }
        cx.notify();
    }

    fn undo_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        self.tabs[self.active_idx].clone().update(cx, |tab, cx| {
            if tab.document.undo().unwrap_or(false) {
                tab.clear_selection();
                tab.clamp_cursor();
                tab.refresh_dirty();
                cx.notify();
            }
        });
        self.editor.update(cx, |ed, cx| {
            ed.refresh_caches(cx);
            ed.reveal_cursor(cx);
            ed.focus(window, cx);
        });
        cx.notify();
    }

    fn redo_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        self.tabs[self.active_idx].clone().update(cx, |tab, cx| {
            if tab.document.redo().unwrap_or(false) {
                tab.clear_selection();
                tab.clamp_cursor();
                tab.refresh_dirty();
                cx.notify();
            }
        });
        self.editor.update(cx, |ed, cx| {
            ed.refresh_caches(cx);
            ed.reveal_cursor(cx);
            ed.focus(window, cx);
        });
        cx.notify();
    }

    fn ensure_diff_cached(&mut self, cx: &App) {
        let active = self.tabs[self.active_idx].read(cx);
        let right_ver = active
            .document
            .version()
            .wrapping_add(active.id.wrapping_shl(32));
        let right_len = active.document.text.len_bytes();
        let use_saved = !active.saved_snapshot.is_empty() && (active.dirty || self.tabs.len() == 1);
        let oversized_saved = active.file_path.is_some()
            && active.saved_snapshot.is_empty()
            && active.saved_len > 16 * 1024 * 1024;

        let (label, left_ver, left_len) = if oversized_saved {
            (
                "Saved file too large for baseline diff (>16 MB)".to_owned(),
                active
                    .saved_version
                    .wrapping_add(active.id.wrapping_shl(32)),
                active.saved_len,
            )
        } else if use_saved {
            (
                format!("Saved: {}", active.title),
                active
                    .saved_version
                    .wrapping_add(active.id.wrapping_shl(32)),
                active.saved_snapshot.len(),
            )
        } else if self.tabs.len() > 1 {
            let prev = self.tabs[if self.active_idx == 0 {
                1
            } else {
                self.active_idx - 1
            }]
            .read(cx);
            (
                format!("Tab: {}", prev.title),
                prev.document
                    .version()
                    .wrapping_add(prev.id.wrapping_shl(32)),
                prev.document.text.len_bytes(),
            )
        } else {
            (
                "Saved Baseline (Empty)".to_owned(),
                active
                    .saved_version
                    .wrapping_add(active.id.wrapping_shl(32)),
                active.saved_snapshot.len(),
            )
        };

        let key = (left_ver, right_ver, left_len, right_len);
        self.diff_label = label;
        if self.diff_cache_key == Some(key) {
            return;
        }
        if oversized_saved {
            self.diff_rows.clear();
            self.diff_cache_key = Some(key);
            return;
        }
        if left_len > MAX_DIFF_BYTES || right_len > MAX_DIFF_BYTES {
            self.diff_rows.clear();
            self.diff_label = "Buffer too large for Split Diff (>4 MB)".to_owned();
            self.diff_cache_key = Some(key);
            return;
        }
        let new_text = active.document.as_string();
        let old_text = if use_saved || self.tabs.len() <= 1 {
            active.saved_snapshot.clone()
        } else {
            self.tabs[if self.active_idx == 0 {
                1
            } else {
                self.active_idx - 1
            }]
            .read(cx)
            .document
            .as_string()
        };
        if old_text == new_text {
            self.diff_rows.clear();
        } else {
            self.diff_rows = self
                .diff_cache
                .diff_cached(left_ver, right_ver, &old_text, &new_text)
                .to_vec();
        }
        self.diff_cache_key = Some(key);
    }

    fn ensure_json_cached(&mut self, cx: &App) {
        let active = self.tabs[self.active_idx].read(cx);
        let key = (active.id, active.document.version());
        if self.json_entries_key == Some(key) {
            return;
        }
        let byte_len = active.document.text.len_bytes();
        if byte_len == 0 {
            self.json_entries.clear();
            self.json_error = None;
            self.json_empty = true;
            self.json_entries_key = Some(key);
            return;
        }
        if byte_len > MAX_JSON_BYTES {
            self.json_entries.clear();
            self.json_error = Some("JSON exceeds 16 MB safety limit".to_owned());
            self.json_empty = false;
            self.json_entries_key = Some(key);
            return;
        }
        let src = active.document.as_string();
        if src.trim().is_empty() {
            self.json_entries.clear();
            self.json_error = None;
            self.json_empty = true;
            self.json_entries_key = Some(key);
            return;
        }
        self.json_empty = false;
        let doc_key = active.id.wrapping_shl(32) ^ active.document.version();
        match self.json_cache.refresh_entries_cached(doc_key, &src) {
            Ok(entries) => {
                self.json_entries = entries.to_vec();
                self.json_error = None;
            }
            Err(err) => {
                self.json_entries.clear();
                self.json_error = Some(err.to_owned());
            }
        }
        self.json_entries_key = Some(key);
    }

    fn convert_active_eol(&mut self, target: LineEnding, cx: &mut Context<Self>) {
        self.tabs[self.active_idx].clone().update(cx, |tab, cx| {
            let _ = tab.convert_line_endings(target);
            cx.notify();
        });
        self.editor.update(cx, |ed, cx| ed.refresh_caches(cx));
        cx.notify();
    }

    fn apply_md_edit<F>(&mut self, f: F, window: &mut Window, cx: &mut Context<Self>)
    where
        F: FnOnce(&mut TabState),
    {
        self.tabs[self.active_idx].clone().update(cx, |tab, cx| {
            f(tab);
            cx.notify();
        });
        self.md_menu = MdMenu::None;
        self.editor.update(cx, |ed, cx| {
            ed.refresh_caches(cx);
            ed.focus(window, cx);
        });
        cx.notify();
    }

    fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        if self.palette.open {
            self.close_palette(window, cx);
        } else {
            self.palette.toggle();
            window.focus(&self.palette_focus, cx);
            cx.notify();
        }
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette.close();
        if self.mode == WorkspaceMode::Editor {
            let editor_focus = self.editor.read(cx).focus_handle(cx);
            window.focus(&editor_focus, cx);
        }
        cx.notify();
    }

    fn toggle_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        if self.goto_open {
            self.close_goto(window, cx);
        } else {
            if self.mode == WorkspaceMode::Settings {
                self.mode = WorkspaceMode::Editor;
                self.sync_editor_settings(cx);
            }
            self.goto_open = true;
            self.goto_input.clear();
            self.goto_cursor = 0;
            self.find.open = false;
            window.focus(&self.goto_focus, cx);
            cx.notify();
        }
    }

    fn close_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.goto_open = false;
        self.goto_input.clear();
        self.goto_cursor = 0;
        if self.mode == WorkspaceMode::Editor {
            let editor_focus = self.editor.read(cx).focus_handle(cx);
            window.focus(&editor_focus, cx);
        }
        cx.notify();
    }

    fn submit_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(line_num) = self.goto_input.trim().parse::<usize>()
            && line_num >= 1
        {
            self.mode = WorkspaceMode::Editor;
            self.goto_open = false;
            self.goto_input.clear();
            self.goto_cursor = 0;
            self.editor.update(cx, |ed, cx| {
                ed.go_to_line(line_num, cx);
                ed.focus(window, cx);
            });
            cx.notify();
            return;
        }
        self.close_goto(window, cx);
    }

    fn execute_palette_command(
        &mut self,
        cmd: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_overlays(cx);
        match cmd {
            PaletteCommand::ToggleMacroRecord => {
                self.palette.close();
                self.editor.update(cx, |ed, cx| {
                    ed.toggle_macro_recording(cx);
                    ed.focus(window, cx);
                });
                cx.notify();
                return;
            }
            PaletteCommand::PlayMacro1x => {
                self.palette.close();
                self.editor.update(cx, |ed, cx| {
                    ed.replay_macro(1, cx);
                    ed.focus(window, cx);
                });
                cx.notify();
                return;
            }
            PaletteCommand::PlayMacro5x => {
                self.palette.close();
                self.editor.update(cx, |ed, cx| {
                    ed.replay_macro(5, cx);
                    ed.focus(window, cx);
                });
                cx.notify();
                return;
            }
            PaletteCommand::GoToLine => {
                self.palette.close();
                self.toggle_goto(window, cx);
                return;
            }
            PaletteCommand::OpenSettings => {
                self.palette.close();
                self.set_mode(WorkspaceMode::Settings, window, cx);
                return;
            }
            _ => {}
        }

        let active = self.tabs[self.active_idx].clone();
        let mut err = None;
        active.update(cx, |tab, cx| match cmd.execute(tab) {
            Ok(()) => cx.notify(),
            Err(e) => err = Some(e),
        });
        if let Some(msg) = err {
            self.palette.last_error = Some(msg);
        } else {
            self.palette.close();
            self.editor.update(cx, |ed, cx| {
                ed.refresh_caches(cx);
                ed.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn toggle_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        if self.find.open && self.find.show_replace == replace {
            self.close_find(window, cx);
        } else {
            if self.mode == WorkspaceMode::Settings {
                self.mode = WorkspaceMode::Editor;
                self.sync_editor_settings(cx);
            }
            self.goto_open = false;
            self.find.open = true;
            self.find.show_replace = replace;
            self.find.active_field = Some(FindField::Query);
            self.find_cache_key = None;
            window.focus(&self.find_focus, cx);
            cx.notify();
        }
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.open = false;
        self.find.active_field = None;
        self.find.show_matches_dropdown = false;
        self.find.active_match_idx = None;
        self.editor
            .update(cx, |ed, cx| ed.clear_search_highlights(cx));
        if self.mode == WorkspaceMode::Editor {
            let editor_focus = self.editor.read(cx).focus_handle(cx);
            window.focus(&editor_focus, cx);
        }
        cx.notify();
    }

    fn jump_to_match(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&(start, _)) = self.find.matches.get(idx) else {
            return;
        };
        self.find.active_match_idx = Some(idx);
        self.tabs[self.active_idx].clone().update(cx, |tab, cx| {
            tab.cursor_byte = start;
            tab.clear_selection();
            tab.preferred_col = None;
            tab.clamp_cursor();
            cx.notify();
        });
        let matches = self.find.matches.clone();
        self.mode = WorkspaceMode::Editor;
        self.editor.update(cx, |ed, cx| {
            ed.set_search_highlights(matches, Some(idx), cx);
            ed.reveal_cursor(cx);
        });
        let editor_focus = self.editor.read(cx).focus_handle(cx);
        window.focus(&editor_focus, cx);
        cx.notify();
    }

    fn run_replace_all(&mut self, cx: &mut Context<Self>) {
        if self.find.query.is_empty() {
            return;
        }
        let pattern = self.find.build_pattern();
        let replacement = self.find.replacement.clone();
        let mut status = String::new();
        self.tabs[self.active_idx].clone().update(cx, |tab, cx| {
            match replace_all(&mut tab.document, &pattern, &replacement) {
                Ok(count) => {
                    tab.clear_selection();
                    tab.clamp_cursor();
                    tab.refresh_dirty();
                    status = format!("Replaced {count}");
                    cx.notify();
                }
                Err(e) => status = format!("Err: {e}"),
            }
        });
        self.find.last_status = status;
        self.editor.update(cx, |ed, cx| ed.refresh_caches(cx));
        cx.notify();
    }

    fn handle_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let mods = ks.modifiers;
        let key = ks.key.as_str();
        let ctrl = mods.control || mods.platform;

        if key == "escape" && (self.open_menu != TopMenu::None || self.md_menu != MdMenu::None) {
            self.close_overlays(cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if !ctrl {
            return;
        }
        if mods.shift && key.eq_ignore_ascii_case("p") {
            self.toggle_palette(window, cx);
            cx.stop_propagation();
        } else if mods.shift && key.eq_ignore_ascii_case("r") {
            self.editor
                .update(cx, |ed, cx| ed.toggle_macro_recording(cx));
            cx.stop_propagation();
        } else if mods.shift && key.eq_ignore_ascii_case("m") {
            self.md_bar_override = Some(!self.is_markdown_bar_visible(cx));
            cx.notify();
            cx.stop_propagation();
        } else if !mods.shift && key == "," {
            self.set_mode(WorkspaceMode::Settings, window, cx);
            cx.stop_propagation();
        } else if key == "=" || key == "+" {
            self.adjust_font_size(1.0, cx);
            cx.stop_propagation();
        } else if key == "-" {
            self.adjust_font_size(-1.0, cx);
            cx.stop_propagation();
        } else if key == "0" {
            self.set_font_size(DEFAULT_FONT_SIZE, cx);
            cx.stop_propagation();
        } else if !mods.shift && key.eq_ignore_ascii_case("f") {
            self.toggle_find(false, window, cx);
            cx.stop_propagation();
        } else if !mods.shift && key.eq_ignore_ascii_case("h") {
            self.toggle_find(true, window, cx);
            cx.stop_propagation();
        } else if !mods.shift && key.eq_ignore_ascii_case("g") {
            self.toggle_goto(window, cx);
            cx.stop_propagation();
        } else if !mods.shift && key.eq_ignore_ascii_case("w") {
            self.close_tab(self.active_idx, window, cx);
            cx.stop_propagation();
        } else if !mods.shift && key.eq_ignore_ascii_case("n") {
            self.new_tab(window, cx);
            cx.stop_propagation();
        } else if !mods.shift && key.eq_ignore_ascii_case("o") {
            self.open_file_dialog(window, cx);
            cx.stop_propagation();
        } else if key.eq_ignore_ascii_case("s") {
            self.save_active_tab(mods.shift, window, cx);
            cx.stop_propagation();
        }
    }

    fn handle_goto_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.goto_open {
            return;
        }
        let ks = &event.keystroke;
        let mods = ks.modifiers;
        let key = ks.key.as_str();
        let ctrl = mods.control || mods.platform;

        if ctrl && mods.shift && key.eq_ignore_ascii_case("p") {
            self.toggle_palette(window, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("g") {
            self.close_goto(window, cx);
            cx.stop_propagation();
            return;
        }
        match key {
            "escape" => self.close_goto(window, cx),
            "enter" => self.submit_goto(window, cx),
            "backspace" => {
                let end = clamp_utf8(&self.goto_input, self.goto_cursor);
                if end > 0 {
                    let start = prev_char(&self.goto_input, end);
                    self.goto_input.drain(start..end);
                    self.goto_cursor = start;
                    cx.notify();
                }
            }
            "left" => {
                self.goto_cursor = prev_char(&self.goto_input, self.goto_cursor);
                cx.notify();
            }
            "right" => {
                self.goto_cursor = next_char(&self.goto_input, self.goto_cursor);
                cx.notify();
            }
            _ if !ctrl && !mods.alt => {
                if let Some(ch) = ks
                    .key_char
                    .as_deref()
                    .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
                    && self.goto_input.len() < MAX_GOTO_INPUT_LEN
                {
                    let cur = clamp_utf8(&self.goto_input, self.goto_cursor);
                    let room = MAX_GOTO_INPUT_LEN - self.goto_input.len();
                    let take = ch.len().min(room);
                    self.goto_input.insert_str(cur, &ch[..take]);
                    self.goto_cursor = cur + take;
                    cx.notify();
                }
            }
            _ => {}
        }
        cx.stop_propagation();
    }

    fn handle_font_input_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let mods = ks.modifiers;
        let key = ks.key.as_str();
        let ctrl = mods.control || mods.platform;

        if ctrl {
            // Let global Ctrl shortcuts bubble up to handle_root_key_down.
            return;
        }
        match key {
            "enter" => {
                let family = self.font_input.clone();
                self.set_font_family(family, cx);
            }
            "backspace" => {
                let end = clamp_utf8(&self.font_input, self.font_input_cursor);
                if end > 0 {
                    let start = prev_char(&self.font_input, end);
                    self.font_input.drain(start..end);
                    self.font_input_cursor = start;
                    cx.notify();
                }
            }
            "delete" => {
                let start = clamp_utf8(&self.font_input, self.font_input_cursor);
                if start < self.font_input.len() {
                    self.font_input
                        .drain(start..next_char(&self.font_input, start));
                    cx.notify();
                }
            }
            "left" => {
                self.font_input_cursor = prev_char(&self.font_input, self.font_input_cursor);
                cx.notify();
            }
            "right" => {
                self.font_input_cursor = next_char(&self.font_input, self.font_input_cursor);
                cx.notify();
            }
            "home" => {
                self.font_input_cursor = 0;
                cx.notify();
            }
            "end" => {
                self.font_input_cursor = self.font_input.len();
                cx.notify();
            }
            "escape" => {
                self.set_mode(WorkspaceMode::Editor, window, cx);
            }
            _ if !mods.alt => {
                if let Some(ch) = ks
                    .key_char
                    .as_deref()
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .or_else(|| (key == "space").then_some(" "))
                    && self.font_input.chars().count() < MAX_FONT_INPUT_LEN
                {
                    let cur = clamp_utf8(&self.font_input, self.font_input_cursor);
                    self.font_input.insert_str(cur, ch);
                    self.font_input_cursor = cur + ch.len();
                    cx.notify();
                }
            }
            _ => {}
        }
        cx.stop_propagation();
    }

    fn handle_find_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.find.open {
            return;
        }
        let ks = &event.keystroke;
        let mods = ks.modifiers;
        let key = ks.key.as_str();
        let ctrl = mods.control || mods.platform;

        if ctrl && mods.shift && key.eq_ignore_ascii_case("p") {
            self.toggle_palette(window, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("f") {
            self.toggle_find(false, window, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("h") {
            self.toggle_find(true, window, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("g") {
            self.toggle_goto(window, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("w") {
            self.close_tab(self.active_idx, window, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key == "left" {
            let (buf, cur) = self.find.active_mut();
            *cur = word_left(buf, *cur);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key == "right" {
            let (buf, cur) = self.find.active_mut();
            *cur = word_right(buf, *cur);
            cx.notify();
            cx.stop_propagation();
            return;
        }

        // Pressing Enter in Find-only mode cycles to the next match; in Replace mode it runs Replace All.
        match key {
            "escape" => self.close_find(window, cx),
            "tab" if self.find.show_replace => {
                self.find.active_field =
                    Some(if self.find.active_field == Some(FindField::Replace) {
                        FindField::Query
                    } else {
                        FindField::Replace
                    });
                cx.notify();
            }
            "enter" if self.find.show_replace => self.run_replace_all(cx),
            "enter" if !self.find.matches.is_empty() => {
                let len = self.find.matches.len();
                let next = match (self.find.active_match_idx, mods.shift) {
                    (Some(i), false) => (i + 1) % len,
                    (Some(i), true) => {
                        if i == 0 {
                            len - 1
                        } else {
                            i - 1
                        }
                    }
                    (None, false) => 0,
                    (None, true) => len - 1,
                };
                self.jump_to_match(next, window, cx);
                // Keep Find focus so repeated Enter presses keep stepping through matches.
                window.focus(&self.find_focus, cx);
            }
            "left" => {
                let (b, c) = self.find.active_mut();
                *c = prev_char(b, *c);
                cx.notify();
            }
            "right" => {
                let (b, c) = self.find.active_mut();
                *c = next_char(b, *c);
                cx.notify();
            }
            "home" => {
                *self.find.active_mut().1 = 0;
                cx.notify();
            }
            "end" => {
                let (b, c) = self.find.active_mut();
                *c = b.len();
                cx.notify();
            }
            "backspace" => {
                self.find.backspace();
                cx.notify();
            }
            "delete" => {
                self.find.delete_fwd();
                cx.notify();
            }
            _ if !ctrl && !mods.alt => {
                if let Some(ch) = ks
                    .key_char
                    .as_deref()
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .or_else(|| (key == "space").then_some(" "))
                {
                    self.find.insert(ch);
                    cx.notify();
                }
            }
            _ => {}
        }
        cx.stop_propagation();
    }

    fn handle_palette_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.palette.open {
            return;
        }
        let ks = &event.keystroke;
        let mods = ks.modifiers;
        let key = ks.key.as_str();
        let ctrl = mods.control || mods.platform;

        if ctrl && mods.shift && key.eq_ignore_ascii_case("p") {
            self.close_palette(window, cx);
            cx.stop_propagation();
            return;
        }
        match key {
            "escape" => self.close_palette(window, cx),
            "up" => {
                self.palette.move_up();
                cx.notify();
            }
            "down" => {
                self.palette.move_down();
                cx.notify();
            }
            "backspace" => {
                self.palette.pop_char();
                cx.notify();
            }
            "enter" => {
                if let Some(cmd) = self.palette.selected_command() {
                    self.execute_palette_command(cmd, window, cx);
                }
            }
            _ if !ctrl && !mods.alt => {
                if let Some(ch) = ks
                    .key_char
                    .as_deref()
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .or_else(|| (key == "space").then_some(" "))
                {
                    self.palette.push_str(ch);
                    cx.notify();
                }
            }
            _ => {}
        }
        cx.stop_propagation();
    }

    fn render_mode_pill(
        &self,
        mode: WorkspaceMode,
        label: &'static str,
        id: &'static str,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.mode == mode;
        div()
            .id(id)
            .px(px(10.))
            .py(px(3.))
            .rounded(px(999.))
            .cursor_pointer()
            .text_size(px(12.))
            .font_weight(if active {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(if active {
                rgba(palette.text_primary)
            } else {
                rgba(palette.text_secondary)
            })
            .when(active, |el| {
                el.bg(rgba(palette.active_pill))
                    .border_1()
                    .border_color(rgba(palette.active_border))
            })
            .when(!active, |el| {
                el.border_1().border_color(rgba(0x00000000)).hover(|h| {
                    h.bg(rgba(palette.surface_hover))
                        .text_color(rgba(palette.text_primary))
                })
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.set_mode(mode, window, cx);
                }),
            )
            .child(label)
    }

    fn render_top_menu_dropdown(
        &self,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item = |id: &'static str, label: &'static str, shortcut: &'static str| {
            div()
                .id(id)
                .px(px(12.))
                .py(px(6.))
                .rounded(px(6.))
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(18.))
                .hover(|h| h.bg(rgba(palette.surface_hover)))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(rgba(palette.text_primary))
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgba(palette.text_muted))
                        .child(shortcut),
                )
        };

        let left_offset = match self.open_menu {
            TopMenu::File => 50.0,
            TopMenu::Edit => 96.0,
            TopMenu::View => 144.0,
            TopMenu::None => 50.0,
        };

        let menu_body = match self.open_menu {
            TopMenu::File => div()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(item("m-new", "New Tab", "Ctrl+N").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.new_tab(w, cx);
                    }),
                ))
                .child(item("m-open", "Open", "Ctrl+O").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.open_file_dialog(w, cx);
                    }),
                ))
                .child(item("m-save", "Save", "Ctrl+S").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.save_active_tab(false, w, cx);
                    }),
                ))
                .child(item("m-saveas", "Save As", "Ctrl+Shift+S").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.save_active_tab(true, w, cx);
                    }),
                ))
                .child(div().h(px(1.)).my(px(3.)).bg(rgba(palette.hairline)))
                .child(item("m-close", "Close Tab", "Ctrl+W").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.close_tab(t.active_idx, w, cx);
                    }),
                ))
                .child(item("m-exit", "Exit", "Alt+F4").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                        cx.quit();
                    }),
                )),
            TopMenu::Edit => div()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(item("m-undo", "Undo", "Ctrl+Z").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.undo_active(w, cx);
                    }),
                ))
                .child(item("m-redo", "Redo", "Ctrl+Y").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.redo_active(w, cx);
                    }),
                ))
                .child(div().h(px(1.)).my(px(3.)).bg(rgba(palette.hairline)))
                .child(item("m-cut", "Cut", "Ctrl+X").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.editor.update(cx, |ed, cx| {
                            ed.cut_selection(cx);
                            ed.focus(w, cx);
                        });
                    }),
                ))
                .child(item("m-copy", "Copy", "Ctrl+C").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.editor.update(cx, |ed, cx| {
                            ed.copy_selection(cx);
                            ed.focus(w, cx);
                        });
                    }),
                ))
                .child(item("m-paste", "Paste", "Ctrl+V").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.editor.update(cx, |ed, cx| {
                            ed.paste_clipboard(cx);
                            ed.focus(w, cx);
                        });
                    }),
                ))
                .child(item("m-selall", "Select All", "Ctrl+A").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.editor.update(cx, |ed, cx| {
                            ed.select_all(cx);
                            ed.focus(w, cx);
                        });
                    }),
                ))
                .child(div().h(px(1.)).my(px(3.)).bg(rgba(palette.hairline)))
                .child(item("m-find", "Find", "Ctrl+F").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.toggle_find(false, w, cx);
                    }),
                ))
                .child(item("m-repl", "Replace", "Ctrl+H").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.toggle_find(true, w, cx);
                    }),
                ))
                .child(item("m-goto", "Go to Line", "Ctrl+G").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.toggle_goto(w, cx);
                    }),
                ))
                .child(item("m-dup", "Duplicate Line", "Ctrl+D").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.editor
                            .update(cx, |ed, _| ed.macro_rec.record(MacroAction::DuplicateLine));
                        t.tabs[t.active_idx].clone().update(cx, |tab, cx| {
                            let _ = tab.duplicate_line();
                            cx.notify();
                        });
                        t.editor.update(cx, |ed, cx| {
                            ed.refresh_caches(cx);
                            ed.reveal_cursor(cx);
                            ed.focus(w, cx);
                        });
                        cx.notify();
                    }),
                ))
                .child(item("m-cmt", "Toggle Comment", "Ctrl+/").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.editor
                            .update(cx, |ed, _| ed.macro_rec.record(MacroAction::ToggleComment));
                        t.tabs[t.active_idx].clone().update(cx, |tab, cx| {
                            let _ = tab.toggle_line_comment();
                            cx.notify();
                        });
                        t.editor.update(cx, |ed, cx| {
                            ed.refresh_caches(cx);
                            ed.reveal_cursor(cx);
                            ed.focus(w, cx);
                        });
                        cx.notify();
                    }),
                ))
                .child(div().h(px(1.)).my(px(3.)).bg(rgba(palette.hairline)))
                .child(item("m-fmt-json", "Format JSON", "").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.execute_palette_command(PaletteCommand::FormatJson, w, cx);
                    }),
                ))
                .child(item("m-min-json", "Minify JSON", "").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.execute_palette_command(PaletteCommand::MinifyJson, w, cx);
                    }),
                ))
                .child(item("m-clear-all", "Clear All", "").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.execute_palette_command(PaletteCommand::ClearAll, w, cx);
                    }),
                )),
            TopMenu::View => div()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(item("m-rail", "Toggle Sidebar", "").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, _, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.rail_open = !t.rail_open;
                        cx.notify();
                    }),
                ))
                .child(item("m-wrap", "Word Wrap", "").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, _, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.settings.word_wrap = !t.settings.word_wrap;
                        t.save_settings();
                        t.sync_editor_settings(cx);
                        cx.notify();
                    }),
                ))
                .child(
                    item("m-md", "Toggle Markdown Toolbar", "Ctrl+Shift+M").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|t, _, _, cx| {
                            cx.stop_propagation();
                            t.close_overlays(cx);
                            t.md_bar_override = Some(!t.is_markdown_bar_visible(cx));
                            cx.notify();
                        }),
                    ),
                )
                .child(div().h(px(1.)).my(px(3.)).bg(rgba(palette.hairline)))
                .child(item("m-zin", "Zoom In", "Ctrl+=").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, _, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.adjust_font_size(1.0, cx);
                    }),
                ))
                .child(item("m-zout", "Zoom Out", "Ctrl+-").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, _, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.adjust_font_size(-1.0, cx);
                    }),
                ))
                .child(item("m-zrst", "Reset Zoom", "Ctrl+0").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, _, cx| {
                        cx.stop_propagation();
                        t.close_overlays(cx);
                        t.set_font_size(DEFAULT_FONT_SIZE, cx);
                    }),
                ))
                .child(div().h(px(1.)).my(px(3.)).bg(rgba(palette.hairline)))
                .child(item("m-ved", "Editor", "").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.set_mode(WorkspaceMode::Editor, w, cx);
                    }),
                ))
                .child(item("m-vdiff", "Split Diff", "").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.set_mode(WorkspaceMode::SplitDiff, w, cx);
                    }),
                ))
                .child(item("m-vjson", "JSON Tree", "").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.set_mode(WorkspaceMode::JsonTree, w, cx);
                    }),
                ))
                .child(item("m-vhex", "Hex", "").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, w, cx| {
                        cx.stop_propagation();
                        t.set_mode(WorkspaceMode::Hex, w, cx);
                    }),
                )),
            TopMenu::None => div(),
        };

        // Positioned strictly BELOW the 44px top bar so top-bar menu toggles never race with it.
        div()
            .id("top-menu-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.open_menu = TopMenu::None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("top-menu-card")
                    .absolute()
                    .top(px(2.))
                    .left(px(left_offset))
                    .min_w(px(240.))
                    .p(px(5.))
                    .rounded(px(9.))
                    .bg(rgba(palette.surface))
                    .border_1()
                    .border_color(rgba(palette.active_border))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(menu_body),
            )
            .into_any_element()
    }

    fn render_markdown_toolbar(
        &self,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let md_menu = self.md_menu;

        let pill = |id: &'static str, label: &'static str, active: bool| {
            div()
                .id(id)
                .px(px(9.))
                .py(px(3.5))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(rgba(palette.text_primary))
                .bg(if active {
                    rgba(palette.active_pill)
                } else {
                    rgba(0x00000000)
                })
                .border_1()
                .border_color(if active {
                    rgba(palette.active_border)
                } else {
                    rgba(0x00000000)
                })
                .hover(|h| h.bg(rgba(palette.surface_hover)))
                .child(label)
        };

        div()
            .relative()
            .w_full()
            .h(px(38.))
            .px(px(12.))
            .bg(rgba(palette.chrome))
            .border_b_1()
            .border_color(rgba(palette.hairline))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .child(
                pill("md-heading", "Heading ▾", md_menu == MdMenu::Heading).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, _, cx| {
                        cx.stop_propagation();
                        t.open_menu = TopMenu::None;
                        t.md_menu = if t.md_menu == MdMenu::Heading {
                            MdMenu::None
                        } else {
                            MdMenu::Heading
                        };
                        cx.notify();
                    }),
                ),
            )
            .child(
                pill("md-list", "List ▾", md_menu == MdMenu::List).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, _, cx| {
                        cx.stop_propagation();
                        t.open_menu = TopMenu::None;
                        t.md_menu = if t.md_menu == MdMenu::List {
                            MdMenu::None
                        } else {
                            MdMenu::List
                        };
                        cx.notify();
                    }),
                ),
            )
            .child(
                div()
                    .w(px(1.))
                    .h(px(18.))
                    .mx(px(4.))
                    .bg(rgba(palette.hairline)),
            )
            .child(
                pill("md-bold", "B", false)
                    .font_weight(FontWeight::BOLD)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|t, _, w, cx| {
                            cx.stop_propagation();
                            t.apply_md_edit(
                                |tab| {
                                    let _ = tab.insert_markdown_wrap("**", "**", "bold");
                                },
                                w,
                                cx,
                            );
                        }),
                    ),
            )
            .child(pill("md-italic", "I", false).italic().on_mouse_down(
                MouseButton::Left,
                cx.listener(|t, _, w, cx| {
                    cx.stop_propagation();
                    t.apply_md_edit(
                        |tab| {
                            let _ = tab.insert_markdown_wrap("*", "*", "italic");
                        },
                        w,
                        cx,
                    );
                }),
            ))
            .child(pill("md-strike", "S", false).line_through().on_mouse_down(
                MouseButton::Left,
                cx.listener(|t, _, w, cx| {
                    cx.stop_propagation();
                    t.apply_md_edit(
                        |tab| {
                            let _ = tab.insert_markdown_wrap("~~", "~~", "strike");
                        },
                        w,
                        cx,
                    );
                }),
            ))
            .child(pill("md-link", "Link", false).on_mouse_down(
                MouseButton::Left,
                cx.listener(|t, _, w, cx| {
                    cx.stop_propagation();
                    t.apply_md_edit(
                        |tab| {
                            let _ = tab.insert_markdown_wrap("[", "](https://)", "link");
                        },
                        w,
                        cx,
                    );
                }),
            ))
            .child(
                pill("md-table", "Table ▾", md_menu == MdMenu::Table).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|t, _, _, cx| {
                        cx.stop_propagation();
                        t.open_menu = TopMenu::None;
                        t.md_menu = if t.md_menu == MdMenu::Table {
                            MdMenu::None
                        } else {
                            MdMenu::Table
                        };
                        cx.notify();
                    }),
                ),
            )
            .child(
                div()
                    .w(px(1.))
                    .h(px(18.))
                    .mx(px(4.))
                    .bg(rgba(palette.hairline)),
            )
            .child(pill("md-clear", "Clear", false).on_mouse_down(
                MouseButton::Left,
                cx.listener(|t, _, w, cx| {
                    cx.stop_propagation();
                    t.apply_md_edit(
                        |tab| {
                            let _ = tab.clear_line_markdown_formatting();
                        },
                        w,
                        cx,
                    );
                }),
            ))
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgba(palette.text_muted))
                    .child("Ctrl+B · Ctrl+I · Ctrl+Shift+X · Ctrl+K · Ctrl+Space"),
            )
    }

    fn render_md_menu_overlay(&self, palette: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let hover_rc = self.md_table_hover;
        let ts = self.settings.tab_size;

        let card: AnyElement = match self.md_menu {
            MdMenu::Heading => div()
                .id("md-heading-menu")
                .absolute()
                .top(px(2.))
                .left(px(12.))
                .w(px(190.))
                .p(px(5.))
                .rounded(px(8.))
                .bg(rgba(palette.surface))
                .border_1()
                .border_color(rgba(palette.active_border))
                .flex()
                .flex_col()
                .gap(px(2.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(
                    [
                        (1usize, "Title (#)"),
                        (2, "Subtitle (##)"),
                        (3, "Heading (###)"),
                        (0, "Body"),
                    ]
                    .into_iter()
                    .map(|(lvl, lbl)| {
                        div()
                            .id(("md-h", lvl))
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .text_color(rgba(palette.text_primary))
                            .hover(|h| h.bg(rgba(palette.surface_hover)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |t, _, w, cx| {
                                    cx.stop_propagation();
                                    t.apply_md_edit(
                                        |tab| {
                                            let _ = tab.set_heading_prefix(lvl);
                                        },
                                        w,
                                        cx,
                                    );
                                }),
                            )
                            .child(lbl)
                    }),
                )
                .into_any_element(),
            MdMenu::List => div()
                .id("md-list-menu")
                .absolute()
                .top(px(2.))
                .left(px(96.))
                .w(px(200.))
                .p(px(5.))
                .rounded(px(8.))
                .bg(rgba(palette.surface))
                .border_1()
                .border_color(rgba(palette.active_border))
                .flex()
                .flex_col()
                .gap(px(2.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .id("md-bullet")
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .text_color(rgba(palette.text_primary))
                        .hover(|h| h.bg(rgba(palette.surface_hover)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|t, _, w, cx| {
                                cx.stop_propagation();
                                t.apply_md_edit(
                                    |tab| {
                                        let _ = tab.toggle_list_prefix("- ");
                                    },
                                    w,
                                    cx,
                                );
                            }),
                        )
                        .child("Bulleted list (- )"),
                )
                .child(
                    div()
                        .id("md-num")
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .text_color(rgba(palette.text_primary))
                        .hover(|h| h.bg(rgba(palette.surface_hover)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|t, _, w, cx| {
                                cx.stop_propagation();
                                t.apply_md_edit(
                                    |tab| {
                                        let _ = tab.toggle_list_prefix("1. ");
                                    },
                                    w,
                                    cx,
                                );
                            }),
                        )
                        .child("Numbered list (1. )"),
                )
                .child(
                    div()
                        .id("md-indent")
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .text_color(rgba(palette.text_primary))
                        .hover(|h| h.bg(rgba(palette.surface_hover)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |t, _, w, cx| {
                                cx.stop_propagation();
                                t.apply_md_edit(
                                    |tab| {
                                        let _ = tab.indent_line(false, ts);
                                    },
                                    w,
                                    cx,
                                );
                            }),
                        )
                        .child("Increase indent"),
                )
                .child(
                    div()
                        .id("md-outdent")
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .text_color(rgba(palette.text_primary))
                        .hover(|h| h.bg(rgba(palette.surface_hover)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |t, _, w, cx| {
                                cx.stop_propagation();
                                t.apply_md_edit(
                                    |tab| {
                                        let _ = tab.indent_line(true, ts);
                                    },
                                    w,
                                    cx,
                                );
                            }),
                        )
                        .child("Decrease indent"),
                )
                .into_any_element(),
            MdMenu::Table => div()
                .id("md-table-picker")
                .absolute()
                .top(px(2.))
                .left(px(310.))
                .p(px(10.))
                .rounded(px(10.))
                .bg(rgba(palette.surface))
                .border_1()
                .border_color(rgba(palette.active_border))
                .flex()
                .flex_col()
                .gap(px(4.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgba(palette.text_secondary))
                        .child(format!("Insert table: {}×{}", hover_rc.0, hover_rc.1)),
                )
                .children((1usize..=5).map(|r| {
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(4.))
                        .children((1usize..=5).map(|c| {
                            let selected = r <= hover_rc.0 && c <= hover_rc.1;
                            div()
                                .id(("tbl-cell", r * 10 + c))
                                .size(px(18.))
                                .rounded(px(3.))
                                .cursor_pointer()
                                .bg(if selected {
                                    rgba((palette.accent & 0xFFFF_FF00) | 0x55)
                                } else {
                                    rgba(palette.canvas)
                                })
                                .border_1()
                                .border_color(if selected {
                                    rgba(palette.accent)
                                } else {
                                    rgba(palette.active_border)
                                })
                                .on_hover(cx.listener(move |t, hovered: &bool, _, cx| {
                                    if *hovered {
                                        t.md_table_hover = (r, c);
                                        cx.notify();
                                    }
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |t, _, w, cx| {
                                        cx.stop_propagation();
                                        let tbl = build_markdown_table(c, r);
                                        t.apply_md_edit(
                                            |tab| {
                                                let _ = tab.paste_atomic(&tbl);
                                            },
                                            w,
                                            cx,
                                        );
                                    }),
                                )
                        }))
                }))
                .into_any_element(),
            MdMenu::None => div().into_any_element(),
        };

        // Backdrop and dropdown card live together below the 38px toolbar so items are never occluded.
        div()
            .id("md-menu-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|t, _, _, cx| {
                    t.md_menu = MdMenu::None;
                    cx.notify();
                }),
            )
            .child(card)
            .into_any_element()
    }

    fn render_settings_view(
        &mut self,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tone = self.settings.theme_tone;
        let startup = self.settings.startup_mode;
        let run_on_startup = self.settings.run_on_startup;
        let word_wrap = self.settings.word_wrap;
        let tab_size = self.settings.tab_size;
        let show_ln = self.settings.show_line_numbers;
        let recent_enabled = self.settings.recent_files_enabled;
        let font_family = self.settings.font_family.clone();
        let font_size = self.settings.font_size;
        let zoom_pct = self.settings.zoom_percent();
        let font_input = self.font_input.clone();
        let font_cursor = self.font_input_cursor;
        let font_focused = self.font_input_focus.is_focused(window);
        let active_fg = if palette.is_light {
            rgb(0xFFFFFF)
        } else {
            rgb(0x111318)
        };

        let card = |title: &'static str, body: AnyElement| {
            div()
                .w_full()
                .max_w(px(680.))
                .p(px(16.))
                .rounded(px(10.))
                .bg(rgba(palette.surface))
                .border_1()
                .border_color(rgba(palette.active_border))
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgba(palette.text_primary))
                        .child(title),
                )
                .child(body)
        };

        let seg_pill = |id: &'static str, label: &'static str, active: bool| {
            div()
                .id(id)
                .px(px(12.))
                .py(px(5.))
                .rounded(px(999.))
                .cursor_pointer()
                .text_size(px(12.5))
                .bg(if active {
                    rgba(palette.accent)
                } else {
                    rgba(palette.canvas)
                })
                .text_color(if active {
                    active_fg
                } else {
                    rgba(palette.text_secondary)
                })
                .border_1()
                .border_color(if active {
                    rgba(palette.accent)
                } else {
                    rgba(palette.hairline)
                })
                .child(label)
        };

        div()
            .id("settings-view")
            .flex_1()
            .size_full()
            .overflow_y_scroll()
            .bg(rgba(palette.canvas))
            .p(px(28.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div()
                    .w_full()
                    .max_w(px(680.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgba(palette.text_primary))
                            .child("Settings"),
                    )
                    .child(
                        div()
                            .id("settings-back")
                            .px(px(12.))
                            .py(px(5.))
                            .rounded(px(999.))
                            .cursor_pointer()
                            .bg(rgba(palette.surface))
                            .border_1()
                            .border_color(rgba(palette.active_border))
                            .hover(|h| h.bg(rgba(palette.surface_hover)))
                            .text_size(px(12.5))
                            .text_color(rgba(palette.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|t, _, w, cx| t.set_mode(WorkspaceMode::Editor, w, cx)),
                            )
                            .child("← Back to Editor"),
                    ),
            )
            .child(card(
                "Appearance",
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.))
                    .child(
                        seg_pill("theme-dark", "Dark Mode", tone == ThemeTone::Dark).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|t, _, _, cx| {
                                t.settings.theme_tone = ThemeTone::Dark;
                                t.save_settings();
                                t.sync_editor_settings(cx);
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        seg_pill("theme-light", "Light Mode", tone == ThemeTone::Light)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|t, _, _, cx| {
                                    t.settings.theme_tone = ThemeTone::Light;
                                    t.save_settings();
                                    t.sync_editor_settings(cx);
                                    cx.notify();
                                }),
                            ),
                    )
                    .into_any_element(),
            ))
            .child(card(
                "Editor Font & Zoom",
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div().flex().flex_row().flex_wrap().gap(px(6.)).children(
                            AppSettings::FONT_PRESETS
                                .iter()
                                .enumerate()
                                .map(|(i, &preset)| {
                                    let active = font_family.eq_ignore_ascii_case(preset);
                                    div()
                                        .id(("font-preset", i))
                                        .px(px(11.))
                                        .py(px(5.))
                                        .rounded(px(999.))
                                        .cursor_pointer()
                                        .text_size(px(12.5))
                                        .font_family(preset)
                                        .bg(if active {
                                            rgba(palette.accent)
                                        } else {
                                            rgba(palette.canvas)
                                        })
                                        .text_color(if active {
                                            active_fg
                                        } else {
                                            rgba(palette.text_secondary)
                                        })
                                        .border_1()
                                        .border_color(if active {
                                            rgba(palette.accent)
                                        } else {
                                            rgba(palette.hairline)
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |t, _, _, cx| {
                                                t.set_font_family(preset.to_owned(), cx)
                                            }),
                                        )
                                        .child(preset)
                                }),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("custom-font-input")
                                    .w(px(260.))
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded(px(6.))
                                    .cursor_text()
                                    .bg(rgba(palette.canvas))
                                    .border_1()
                                    .border_color(if font_focused {
                                        rgba(palette.accent)
                                    } else {
                                        rgba(palette.hairline)
                                    })
                                    .font_family(font_family.clone())
                                    .text_size(px(12.5))
                                    .track_focus(&self.font_input_focus)
                                    .on_key_down(cx.listener(Self::handle_font_input_key))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|t, _, w, cx| {
                                            w.focus(&t.font_input_focus, cx);
                                            cx.notify();
                                        }),
                                    )
                                    .child(render_input_with_caret(
                                        font_input,
                                        font_cursor,
                                        "Custom system font...",
                                        font_focused,
                                        palette,
                                        font_family.clone().into(),
                                    )),
                            )
                            .child(
                                div()
                                    .id("apply-font-btn")
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .bg(rgba(palette.canvas))
                                    .border_1()
                                    .border_color(rgba(palette.active_border))
                                    .hover(|h| h.bg(rgba(palette.surface_hover)))
                                    .text_size(px(12.5))
                                    .text_color(rgba(palette.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|t, _, _, cx| {
                                            let f = t.font_input.clone();
                                            t.set_font_family(f, cx);
                                        }),
                                    )
                                    .child("Apply Font"),
                            ),
                    )
                    .child({
                        const SAMPLE: &str = "The quick brown fox 0123456789 — fn main() {}";
                        let preview_family: SharedString = font_family.clone().into();
                        let run = TextRun {
                            len: SAMPLE.len(),
                            font: gpui::font(preview_family.clone()),
                            color: rgba(palette.text_primary).into(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        div()
                            .id("font-live-preview")
                            .w_full()
                            .px(px(12.))
                            .py(px(10.))
                            .rounded(px(8.))
                            .bg(rgba(palette.canvas))
                            .border_1()
                            .border_color(rgba(palette.hairline))
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgba(palette.text_muted))
                                            .child("FONT PREVIEW"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(rgba(palette.lavender))
                                            .child(format!("{font_family} · {font_size:.0} px")),
                                    ),
                            )
                            .child(
                                div()
                                    .font_family(preview_family)
                                    .text_size(px(font_size))
                                    .text_color(rgba(palette.text_primary))
                                    .overflow_hidden()
                                    .child(StyledText::new(SAMPLE).with_runs(vec![run])),
                            )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgba(palette.text_secondary))
                                    .child("Font Size"),
                            )
                            .child(
                                div()
                                    .id("font-dec")
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .bg(rgba(palette.canvas))
                                    .border_1()
                                    .border_color(rgba(palette.hairline))
                                    .text_color(rgba(palette.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|t, _, _, cx| t.adjust_font_size(-1.0, cx)),
                                    )
                                    .child("−"),
                            )
                            .child(
                                div()
                                    .min_w(px(90.))
                                    .text_align(TextAlign::Center)
                                    .text_size(px(13.))
                                    .text_color(rgba(palette.text_primary))
                                    .child(format!("{font_size:.0} px ({zoom_pct}%)")),
                            )
                            .child(
                                div()
                                    .id("font-inc")
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .bg(rgba(palette.canvas))
                                    .border_1()
                                    .border_color(rgba(palette.hairline))
                                    .text_color(rgba(palette.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|t, _, _, cx| t.adjust_font_size(1.0, cx)),
                                    )
                                    .child("+"),
                            )
                            .child(
                                div()
                                    .id("font-reset")
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .bg(rgba(palette.canvas))
                                    .border_1()
                                    .border_color(rgba(palette.hairline))
                                    .text_size(px(12.))
                                    .text_color(rgba(palette.text_secondary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|t, _, _, cx| {
                                            t.set_font_size(DEFAULT_FONT_SIZE, cx)
                                        }),
                                    )
                                    .child("Reset 100%"),
                            ),
                    )
                    .into_any_element(),
            ))
            .child(card(
                "Editor & Startup",
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .w(px(130.))
                                    .text_size(px(12.5))
                                    .text_color(rgba(palette.text_secondary))
                                    .child("Word Wrap"),
                            )
                            .child(seg_pill("wrap-on", "On", word_wrap).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|t, _, _, cx| {
                                    t.settings.word_wrap = true;
                                    t.save_settings();
                                    t.sync_editor_settings(cx);
                                    cx.notify();
                                }),
                            ))
                            .child(seg_pill("wrap-off", "Off", !word_wrap).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|t, _, _, cx| {
                                    t.settings.word_wrap = false;
                                    t.save_settings();
                                    t.sync_editor_settings(cx);
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .w(px(130.))
                                    .text_size(px(12.5))
                                    .text_color(rgba(palette.text_secondary))
                                    .child("Tab Size"),
                            )
                            .child(seg_pill("tab-2", "2 Spaces", tab_size == 2).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|t, _, _, cx| {
                                    t.settings.tab_size = 2;
                                    t.save_settings();
                                    t.sync_editor_settings(cx);
                                    cx.notify();
                                }),
                            ))
                            .child(seg_pill("tab-4", "4 Spaces", tab_size == 4).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|t, _, _, cx| {
                                    t.settings.tab_size = 4;
                                    t.save_settings();
                                    t.sync_editor_settings(cx);
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .w(px(130.))
                                    .text_size(px(12.5))
                                    .text_color(rgba(palette.text_secondary))
                                    .child("Line Numbers"),
                            )
                            .child(seg_pill("ln-on", "On", show_ln).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|t, _, _, cx| {
                                    t.settings.show_line_numbers = true;
                                    t.save_settings();
                                    t.sync_editor_settings(cx);
                                    cx.notify();
                                }),
                            ))
                            .child(seg_pill("ln-off", "Off", !show_ln).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|t, _, _, cx| {
                                    t.settings.show_line_numbers = false;
                                    t.save_settings();
                                    t.sync_editor_settings(cx);
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .w(px(130.))
                                    .text_size(px(12.5))
                                    .text_color(rgba(palette.text_secondary))
                                    .child("On Startup"),
                            )
                            .child(
                                seg_pill(
                                    "start-restore",
                                    "Previous Session",
                                    startup == StartupMode::RestoreSession,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|t, _, _, cx| {
                                        t.settings.startup_mode = StartupMode::RestoreSession;
                                        t.save_settings();
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                seg_pill(
                                    "start-new",
                                    "Open New Tab",
                                    startup == StartupMode::OpenNewTab,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|t, _, _, cx| {
                                        t.settings.startup_mode = StartupMode::OpenNewTab;
                                        t.save_settings();
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .w(px(130.))
                                    .text_size(px(12.5))
                                    .text_color(rgba(palette.text_secondary))
                                    .child("Run on Startup"),
                            )
                            .child(
                                seg_pill("autostart-on", "On", run_on_startup).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|t, _, _, cx| {
                                        t.settings.run_on_startup = true;
                                        t.save_settings();
                                        sync_run_on_startup(true);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                seg_pill("autostart-off", "Off", !run_on_startup).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|t, _, _, cx| {
                                        t.settings.run_on_startup = false;
                                        t.save_settings();
                                        sync_run_on_startup(false);
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .into_any_element(),
            ))
            .child(card(
                "Recent Files History",
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .child(seg_pill("recent-on", "On", recent_enabled).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|t, _, _, cx| {
                            t.settings.recent_files_enabled = true;
                            t.save_settings();
                            cx.notify();
                        }),
                    ))
                    .child(
                        seg_pill("recent-off", "Off", !recent_enabled).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|t, _, _, cx| {
                                t.settings.recent_files_enabled = false;
                                t.save_settings();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        div()
                            .id("clear-history")
                            .px(px(12.))
                            .py(px(5.))
                            .rounded(px(999.))
                            .cursor_pointer()
                            .bg(rgba(palette.danger_bg))
                            .border_1()
                            .border_color(rgba(palette.danger_border))
                            .text_size(px(12.5))
                            .text_color(rgba(palette.danger))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|t, _, _, cx| {
                                    t.recent_files.clear(&t.session_path);
                                    cx.notify();
                                }),
                            )
                            .child("Clear History"),
                    )
                    .into_any_element(),
            ))
            .child(card(
                "About OpenPad+",
                div()
                    .text_size(px(12.5))
                    .text_color(rgba(palette.text_secondary))
                    .child("v2.13.2 • Apache-2.0 • Open Source Pure Rust")
                    .into_any_element(),
            ))
    }

    fn render_split_diff(
        &mut self,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.ensure_diff_cached(cx);
        let active_title = self.tabs[self.active_idx].read(cx).title.clone();
        let raw_vh = f32::from(window.viewport_size().height);
        let viewport_h = if raw_vh.is_finite() {
            (raw_vh - 110.0).max(200.0)
        } else {
            600.0
        };
        let total = self.diff_rows.len();
        self.diff_scroller
            .set_bounds(total, DIFF_ROW_HEIGHT, viewport_h, 6.0);

        if self.diff_scroller.animating && !self.diff_scroller.frame_scheduled {
            self.diff_scroller.frame_scheduled = true;
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.diff_scroller.tick();
                    cx.notify();
                });
            });
        }

        let first = ((self.diff_scroller.current_y / DIFF_ROW_HEIGHT)
            .floor()
            .max(0.0) as usize)
            .min(total.saturating_sub(1));
        let end = (first + (viewport_h / DIFF_ROW_HEIGHT).ceil() as usize + PANEL_OVERSCAN)
            .min(total)
            .max(first);
        let sub_px = self.diff_scroller.current_y - (first as f32 * DIFF_ROW_HEIGHT);

        let body: AnyElement = if total == 0 {
            div()
                .p(px(24.))
                .text_color(rgba(palette.text_muted))
                .child("No changes to compare")
                .into_any_element()
        } else {
            let rows = self.diff_rows[first..end]
                .iter()
                .enumerate()
                .map(|(offset, row)| {
                    let (bg, fg, prefix) = match row.tag {
                        DiffTag::Equal => (rgba(0x00000000), rgba(palette.text_secondary), " "),
                        DiffTag::Insert => (rgba(palette.diff_insert_bg), rgba(palette.mint), "+"),
                        DiffTag::Delete => {
                            (rgba(palette.diff_delete_bg), rgba(palette.danger), "-")
                        }
                    };
                    div()
                        .w_full()
                        .h(px(DIFF_ROW_HEIGHT))
                        .px(px(14.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .bg(bg)
                        .child(
                            div()
                                .w(px(34.))
                                .text_color(rgba(palette.text_muted))
                                .child(format!("{}", first + offset + 1)),
                        )
                        .child(div().w(px(12.)).text_color(fg).child(prefix))
                        .child(
                            div()
                                .flex_1()
                                .overflow_hidden()
                                .text_color(fg)
                                .child(row.text.trim_end_matches(&['\r', '\n'][..]).to_owned()),
                        )
                });
            div()
                .mt(px(6.0 - sub_px))
                .flex()
                .flex_col()
                .children(rows)
                .into_any_element()
        };

        div()
            .id("split-diff-view")
            .flex_1()
            .size_full()
            .overflow_hidden()
            .bg(rgba(palette.canvas))
            .font_family(self.settings.font_family.clone())
            .text_size(px(13.))
            .flex()
            .flex_col()
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let dy = match event.delta {
                    ScrollDelta::Pixels(p) => f32::from(p.y),
                    ScrollDelta::Lines(l) => l.y * DIFF_ROW_HEIGHT * 3.0,
                };
                this.diff_scroller.on_wheel(dy);
                cx.notify();
            }))
            .child(
                div()
                    .px(px(16.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(rgba(palette.hairline))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_size(px(11.5))
                    .text_color(rgba(palette.text_secondary))
                    .child(format!("Comparing  {}  →  {active_title}", self.diff_label))
                    .child(format!("{total} diff rows")),
            )
            .child(div().flex_1().w_full().overflow_hidden().child(body))
    }

    fn render_json_tree(
        &mut self,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.ensure_json_cached(cx);
        let raw_vh = f32::from(window.viewport_size().height);
        let viewport_h = if raw_vh.is_finite() {
            (raw_vh - 104.0).max(200.0)
        } else {
            600.0
        };
        let total = self.json_entries.len();
        self.json_scroller
            .set_bounds(total, JSON_ROW_HEIGHT, viewport_h, 16.0);

        if self.json_scroller.animating && !self.json_scroller.frame_scheduled {
            self.json_scroller.frame_scheduled = true;
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.json_scroller.tick();
                    cx.notify();
                });
            });
        }

        let first = ((self.json_scroller.current_y / JSON_ROW_HEIGHT)
            .floor()
            .max(0.0) as usize)
            .min(total.saturating_sub(1));
        let end = (first + (viewport_h / JSON_ROW_HEIGHT).ceil() as usize + PANEL_OVERSCAN)
            .min(total)
            .max(first);
        let sub_px = self.json_scroller.current_y - (first as f32 * JSON_ROW_HEIGHT);

        let body: AnyElement = if self.json_empty {
            div()
                .p(px(24.))
                .text_color(rgba(palette.text_muted))
                .child("Empty tab — open or paste JSON to inspect")
                .into_any_element()
        } else if let Some(e) = self.json_error.clone() {
            div()
                .m(px(16.))
                .p(px(12.))
                .rounded(px(8.))
                .bg(rgba(palette.danger_bg))
                .border_1()
                .border_color(rgba(palette.danger_border))
                .text_color(rgba(palette.danger))
                .child(format!("JSON Parse Error: {e}"))
                .into_any_element()
        } else if total == 0 {
            div()
                .p(px(24.))
                .text_color(rgba(palette.text_muted))
                .child("Valid JSON (no nested keys).")
                .into_any_element()
        } else {
            let rows = self.json_entries[first..end].iter().map(|(path, val)| {
                div()
                    .h(px(JSON_ROW_HEIGHT))
                    .px(px(10.))
                    .rounded(px(5.))
                    .bg(rgba(palette.surface))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.))
                    .child(div().text_color(rgba(palette.lavender)).child(path.clone()))
                    .child(
                        div()
                            .text_color(rgba(palette.string_color))
                            .child(val.clone()),
                    )
            });
            div()
                .px(px(16.))
                .mt(px(16.0 - sub_px))
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(rows)
                .into_any_element()
        };

        div()
            .id("json-tree-view")
            .flex_1()
            .size_full()
            .overflow_hidden()
            .bg(rgba(palette.canvas))
            .font_family(self.settings.font_family.clone())
            .text_size(px(13.))
            .flex()
            .flex_col()
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let dy = match event.delta {
                    ScrollDelta::Pixels(p) => f32::from(p.y),
                    ScrollDelta::Lines(l) => l.y * JSON_ROW_HEIGHT * 3.0,
                };
                this.json_scroller.on_wheel(dy);
                cx.notify();
            }))
            .child(body)
    }

    fn render_hex_view(&self, palette: ThemePalette, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.tabs[self.active_idx].read(cx);
        let total_bytes = tab.document.text.len_bytes();
        let rows_per_page = 32usize;
        let pages = total_hex_pages(total_bytes, rows_per_page);
        let current_page = self.hex_page.min(pages.saturating_sub(1));
        let page_bytes = rows_per_page.saturating_mul(16);
        let start = current_page.saturating_mul(page_bytes).min(total_bytes);
        let end = start.saturating_add(page_bytes).min(total_bytes);
        let lines = format_hex_slice(start, &tab.read_byte_slice(start, end));

        div()
            .id("hex-view")
            .flex_1()
            .size_full()
            .overflow_hidden()
            .bg(rgba(palette.canvas))
            .font_family(self.settings.font_family.clone())
            .text_size(px(13.))
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(16.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(rgba(palette.hairline))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgba(palette.text_secondary))
                            .child(format!(
                                "{total_bytes} bytes  •  Page {} / {pages}",
                                current_page + 1
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id("hex-prev")
                                    .px(px(10.))
                                    .py(px(2.))
                                    .rounded(px(999.))
                                    .cursor_pointer()
                                    .bg(rgba(palette.surface))
                                    .border_1()
                                    .border_color(rgba(palette.hairline))
                                    .text_size(px(11.))
                                    .text_color(rgba(palette.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|t, _, _, cx| {
                                            t.hex_page = t.hex_page.saturating_sub(1);
                                            cx.notify();
                                        }),
                                    )
                                    .child("Prev"),
                            )
                            .child(
                                div()
                                    .id("hex-next")
                                    .px(px(10.))
                                    .py(px(2.))
                                    .rounded(px(999.))
                                    .cursor_pointer()
                                    .bg(rgba(palette.surface))
                                    .border_1()
                                    .border_color(rgba(palette.hairline))
                                    .text_size(px(11.))
                                    .text_color(rgba(palette.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |t, _, _, cx| {
                                            if t.hex_page + 1 < pages {
                                                t.hex_page += 1;
                                                cx.notify();
                                            }
                                        }),
                                    )
                                    .child("Next"),
                            ),
                    ),
            )
            .child(
                div()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(lines.into_iter().map(|line| {
                        div()
                            .h(px(20.))
                            .text_color(rgba(palette.text_primary))
                            .child(line)
                    })),
            )
    }
}

impl Render for OpenPadPlusApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.theme();
        let zoom_pct = self.settings.zoom_percent();
        let is_rec = self.editor.read(cx).macro_rec.is_recording();
        let has_macro = !self.editor.read(cx).macro_rec.is_empty();
        let md_bar_visible = self.is_markdown_bar_visible(cx);
        let find_is_focused = self.find_focus.is_focused(window);
        let goto_is_focused = self.goto_focus.is_focused(window);

        let active_tab = self.tabs[self.active_idx].read(cx);
        let active_id = active_tab.id;
        let active_ver = active_tab.document.version();

        let status_entity = cx.entity().downgrade();
        let status_bar =
            render_status_bar(active_tab, palette, zoom_pct, is_rec, move |eol, _, cx| {
                let _ = status_entity.update(cx, |this, cx| this.convert_active_eol(eol, cx));
            });

        let tab_rows = self
            .tabs
            .iter()
            .enumerate()
            .map(|(idx, entity)| {
                let tab = entity.read(cx);
                (idx, tab.title.clone(), idx == self.active_idx, tab.dirty)
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|(idx, title, is_active, dirty)| {
                let active_row = is_active && self.mode != WorkspaceMode::Settings;
                div()
                    .id(("rail-tab", idx))
                    .px(px(10.))
                    .py(px(6.5))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .when(active_row, |el| {
                        el.bg(rgba(palette.active_pill))
                            .border_1()
                            .border_color(rgba(palette.active_border))
                    })
                    .when(!active_row, |el| {
                        el.border_1()
                            .border_color(rgba(0x00000000))
                            .hover(|h| h.bg(rgba(palette.surface_hover)))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |t, _, w, cx| t.switch_tab(idx, w, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.))
                            .when(dirty, |r| {
                                r.child(
                                    div()
                                        .size(px(6.5))
                                        .rounded(px(999.))
                                        .bg(rgba(palette.coral)),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(if active_row {
                                        rgba(palette.text_primary)
                                    } else {
                                        rgba(palette.text_secondary)
                                    })
                                    .overflow_hidden()
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .id(("close-tab", idx))
                            .min_w(px(20.))
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .text_size(px(13.))
                            .text_color(rgba(palette.text_muted))
                            .hover(|h| {
                                h.bg(rgba(palette.danger_bg))
                                    .text_color(rgba(palette.danger))
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |t, _, w, cx| {
                                    cx.stop_propagation();
                                    t.close_tab(idx, w, cx);
                                }),
                            )
                            .child("×"),
                    )
            })
            .collect::<Vec<_>>();

        let recent_rows = if self.settings.recent_files_enabled {
            self.recent_files
                .paths
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let pb = PathBuf::from(p);
                    let label = pb
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(p.as_str())
                        .to_owned();
                    (i, p.clone(), pb, label)
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|(i, raw, pb, label)| {
                    div()
                        .id(("recent", i))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .text_size(px(12.5))
                        .text_color(rgba(palette.text_secondary))
                        .hover(|h| {
                            h.bg(rgba(palette.surface_hover))
                                .text_color(rgba(palette.text_primary))
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |t, _, w, cx| t.open_path(pb.clone(), w, cx)),
                        )
                        .child(div().flex_1().min_w_0().overflow_hidden().child(label))
                        .child(
                            div()
                                .id(("remove-recent", i))
                                .min_w(px(20.))
                                .h(px(20.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.))
                                .text_size(px(13.))
                                .text_color(rgba(palette.text_muted))
                                .hover(|h| {
                                    h.bg(rgba(palette.danger_bg))
                                        .text_color(rgba(palette.danger))
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |t, _, _, cx| {
                                        cx.stop_propagation();
                                        t.recent_files.remove(&raw, &t.session_path);
                                        cx.notify();
                                    }),
                                )
                                .child("×"),
                        )
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        type HighlightSync = (Vec<(usize, usize)>, Option<usize>);
        let mut sync_highlights: Option<HighlightSync> = None;
        let match_info = if self.find.open && !self.find.query.is_empty() {
            let key = (
                active_id,
                active_ver,
                self.find.query.clone(),
                self.find.use_regex,
                self.find.case_sensitive,
            );
            if self.find_cache_key.as_ref() != Some(&key) {
                if self.tabs[self.active_idx]
                    .read(cx)
                    .document
                    .text
                    .len_bytes()
                    > MAX_FIND_FILE_BYTES
                {
                    self.find_cached_info = "File too large for live Find (>16 MB)".to_owned();
                    self.find.matches.clear();
                    self.find.match_previews.clear();
                    self.find.active_match_idx = None;
                    sync_highlights = Some((Vec::new(), None));
                    self.find_cache_key = Some(key);
                } else {
                    let text = self.tabs[self.active_idx].read(cx).document.as_string();
                    match find_all_str(&text, &self.find.build_pattern()) {
                        Ok(spans) => {
                            let tab = self.tabs[self.active_idx].read(cx);
                            let previews = spans
                                .iter()
                                .map(|&(start, _)| {
                                    let line_idx = tab
                                        .document
                                        .text
                                        .byte_to_line(start.min(tab.document.text.len_bytes()));
                                    let (line, _) = tab.line_display_prefix(line_idx, 512);
                                    let trimmed = line.trim();
                                    let snippet = if trimmed.len() > 200 {
                                        format!("{}…", &trimmed[..clamp_utf8(trimmed, 200)])
                                    } else {
                                        trimmed.to_owned()
                                    };
                                    (line_idx + 1, start, snippet)
                                })
                                .collect();
                            self.find_cached_info = format!(
                                "{} match{}",
                                spans.len(),
                                if spans.len() == 1 { "" } else { "es" }
                            );
                            self.find.matches = spans;
                            self.find.match_previews = previews;
                            self.find.active_match_idx = self
                                .find
                                .active_match_idx
                                .filter(|&i| i < self.find.matches.len());
                            sync_highlights =
                                Some((self.find.matches.clone(), self.find.active_match_idx));
                        }
                        Err(_) => {
                            self.find_cached_info = "Invalid regex".to_owned();
                            self.find.matches.clear();
                            self.find.match_previews.clear();
                            self.find.active_match_idx = None;
                            sync_highlights = Some((Vec::new(), None));
                        }
                    }
                    self.find_cache_key = Some(key);
                }
            }
            if !self.find.last_status.is_empty() {
                self.find.last_status.clone()
            } else {
                self.find_cached_info.clone()
            }
        } else {
            if !self.find.matches.is_empty() || self.find.active_match_idx.is_some() {
                self.find.matches.clear();
                self.find.match_previews.clear();
                self.find.active_match_idx = None;
                self.find.show_matches_dropdown = false;
                self.find_cache_key = None;
                sync_highlights = Some((Vec::new(), None));
            }
            self.find.last_status.clone()
        };
        if let Some((spans, active_match)) = sync_highlights {
            self.editor.update(cx, |ed, cx| {
                ed.set_search_highlights(spans, active_match, cx)
            });
        }

        let show_matches_dropdown = self.find.open
            && self.find.show_matches_dropdown
            && !self.find.match_previews.is_empty();
        let match_previews = if show_matches_dropdown {
            self.find.match_previews.clone()
        } else {
            Vec::new()
        };
        let active_match_idx = self.find.active_match_idx;
        let has_find_matches = !self.find.matches.is_empty();

        let main_pane: AnyElement = match self.mode {
            WorkspaceMode::Editor => self.editor.clone().into_any_element(),
            WorkspaceMode::SplitDiff => self
                .render_split_diff(palette, window, cx)
                .into_any_element(),
            WorkspaceMode::JsonTree => self
                .render_json_tree(palette, window, cx)
                .into_any_element(),
            WorkspaceMode::Hex => self.render_hex_view(palette, cx).into_any_element(),
            WorkspaceMode::Settings => self
                .render_settings_view(palette, window, cx)
                .into_any_element(),
        };

        let top_menu_btn =
            |id: &'static str, label: &'static str, menu: TopMenu, open_menu: TopMenu| {
                let active = open_menu == menu;
                div()
                    .id(id)
                    .px(px(8.))
                    .py(px(3.5))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .bg(if active {
                        rgba(palette.active_pill)
                    } else {
                        rgba(0x00000000)
                    })
                    .text_color(if active {
                        rgba(palette.text_primary)
                    } else {
                        rgba(palette.text_secondary)
                    })
                    .hover(|h| {
                        h.bg(rgba(palette.surface_hover))
                            .text_color(rgba(palette.text_primary))
                    })
                    .child(label)
            };

        let (palette_open, palette_query, palette_selected, palette_error, palette_cmds) = (
            self.palette.open,
            self.palette.query.clone(),
            self.palette.selected_idx,
            self.palette.last_error.clone(),
            self.palette.filtered_commands(),
        );
        let (
            find_open,
            find_show_replace,
            find_query,
            find_qcur,
            find_repl,
            find_rcur,
            find_regex,
            find_case,
            find_field,
        ) = (
            self.find.open,
            self.find.show_replace,
            self.find.query.clone(),
            self.find.query_cursor,
            self.find.replacement.clone(),
            self.find.replace_cursor,
            self.find.use_regex,
            self.find.case_sensitive,
            self.find.active_field.unwrap_or(FindField::Query),
        );
        let (goto_open, goto_input, goto_cursor) =
            (self.goto_open, self.goto_input.clone(), self.goto_cursor);
        let open_menu = self.open_menu;
        let menu_overlay =
            (open_menu != TopMenu::None).then(|| self.render_top_menu_dropdown(palette, cx));
        let md_menu_overlay = (self.md_menu != MdMenu::None && md_bar_visible)
            .then(|| self.render_md_menu_overlay(palette, cx));

        div()
            .id("openpad-plus-root")
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .font_family(UI_FONT)
            .bg(rgba(palette.canvas))
            .text_color(rgba(palette.text_primary))
            .on_key_down(cx.listener(Self::handle_root_key_down))
            .when(self.rail_open, |root| {
                root.child(
                    div().w(px(220.)).h_full().flex().flex_col().bg(rgba(palette.chrome)).border_r_1().border_color(rgba(palette.hairline))
                        .child(
                            div().p(px(12.)).flex().flex_col().gap(px(6.))
                                .child(
                                    div().id("rail-new-tab").px(px(12.)).py(px(7.)).rounded(px(999.)).cursor_pointer().bg(rgba(palette.surface)).border_1().border_color(rgba(palette.active_border)).hover(|h| h.bg(rgba(palette.surface_hover))).flex().flex_row().items_center().justify_between()
                                        .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| t.new_tab(w, cx)))
                                        .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(rgba(palette.text_primary)).child("+ New Tab"))
                                        .child(div().text_size(px(10.5)).text_color(rgba(palette.text_muted)).child("Ctrl+N")),
                                )
                                .child(
                                    div().id("rail-open-file").px(px(12.)).py(px(7.)).rounded(px(999.)).cursor_pointer().bg(rgba(palette.surface)).border_1().border_color(rgba(palette.hairline)).hover(|h| h.bg(rgba(palette.surface_hover))).flex().flex_row().items_center().justify_between()
                                        .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| t.open_file_dialog(w, cx)))
                                        .child(div().text_size(px(13.)).text_color(rgba(palette.text_primary)).child("Open File"))
                                        .child(div().text_size(px(10.5)).text_color(rgba(palette.text_muted)).child("Ctrl+O")),
                                ),
                        )
                        .child(
                            div().flex_1().overflow_hidden().px(px(10.)).flex().flex_col().gap(px(14.))
                                .child(div().flex().flex_col().gap(px(4.)).child(div().px(px(8.)).pb(px(2.)).text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(rgba(palette.lavender)).child("OPEN TABS")).children(tab_rows))
                                .when(!recent_rows.is_empty(), |col| {
                                    col.child(div().flex().flex_col().gap(px(3.)).child(div().px(px(8.)).pb(px(2.)).text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(rgba(palette.text_muted)).child("RECENT FILES")).children(recent_rows))
                                }),
                        )
                        .child(
                            div().p(px(12.)).border_t_1().border_color(rgba(palette.hairline)).child(
                                div().id("rail-settings").px(px(11.)).py(px(6.)).rounded(px(999.)).cursor_pointer()
                                    .bg(if self.mode == WorkspaceMode::Settings { rgba(palette.active_pill) } else { rgba(palette.surface) })
                                    .border_1().border_color(if self.mode == WorkspaceMode::Settings { rgba(palette.active_border) } else { rgba(palette.hairline) })
                                    .hover(|h| h.bg(rgba(palette.surface_hover))).flex().flex_row().items_center().justify_between()
                                    .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| t.set_mode(WorkspaceMode::Settings, w, cx)))
                                    .child(div().text_size(px(12.5)).text_color(rgba(palette.text_primary)).child("Settings"))
                                    .child(div().text_size(px(10.5)).text_color(rgba(palette.text_muted)).child("Ctrl+,")),
                            ),
                        ),
                )
            })
            .child(
                div().relative().flex_1().h_full().flex().flex_col().overflow_hidden()
                    // Top Bar — sits outside the dropdown backdrop so toggles never race.
                    .child(
                        div().w_full().h(px(44.)).px(px(12.)).flex().flex_row().items_center().justify_between().bg(rgba(palette.chrome)).border_b_1().border_color(rgba(palette.hairline))
                            .child(
                                div().flex().flex_row().items_center().gap(px(4.))
                                    .child(
                                        div().id("toggle-rail").px(px(8.)).py(px(4.)).rounded(px(6.)).cursor_pointer().border_1().border_color(rgba(palette.hairline)).bg(rgba(palette.surface)).hover(|h| h.bg(rgba(palette.surface_hover))).text_size(px(12.)).text_color(rgba(palette.text_primary))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|t, _, _, cx| {
                                                cx.stop_propagation();
                                                t.rail_open = !t.rail_open;
                                                cx.notify();
                                            }))
                                            .child(if self.rail_open { "◧" } else { "☰" }),
                                    )
                                    .child(top_menu_btn("menu-file", "File", TopMenu::File, open_menu).on_mouse_down(MouseButton::Left, cx.listener(|t, _, _, cx| { cx.stop_propagation(); t.toggle_top_menu(TopMenu::File, cx); })))
                                    .child(top_menu_btn("menu-edit", "Edit", TopMenu::Edit, open_menu).on_mouse_down(MouseButton::Left, cx.listener(|t, _, _, cx| { cx.stop_propagation(); t.toggle_top_menu(TopMenu::Edit, cx); })))
                                    .child(top_menu_btn("menu-view", "View", TopMenu::View, open_menu).on_mouse_down(MouseButton::Left, cx.listener(|t, _, _, cx| { cx.stop_propagation(); t.toggle_top_menu(TopMenu::View, cx); })))
                                    .child(div().w(px(1.)).h(px(18.)).mx(px(4.)).bg(rgba(palette.hairline)))
                                    .child(
                                        div().id("btn-undo").px(px(7.)).py(px(3.)).rounded(px(6.)).cursor_pointer().hover(|h| h.bg(rgba(palette.surface_hover))).text_size(px(14.)).text_color(rgba(palette.text_secondary))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| { cx.stop_propagation(); t.undo_active(w, cx); }))
                                            .child("↶"),
                                    )
                                    .child(
                                        div().id("btn-redo").px(px(7.)).py(px(3.)).rounded(px(6.)).cursor_pointer().hover(|h| h.bg(rgba(palette.surface_hover))).text_size(px(14.)).text_color(rgba(palette.text_secondary))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| { cx.stop_propagation(); t.redo_active(w, cx); }))
                                            .child("↷"),
                                    ),
                            )
                            .child(
                                div().p(px(3.)).flex().flex_row().items_center().gap(px(2.)).rounded(px(999.)).bg(rgba(palette.surface)).border_1().border_color(rgba(palette.hairline))
                                    .child(self.render_mode_pill(WorkspaceMode::Editor, "Editor", "mode-editor", palette, cx))
                                    .child(self.render_mode_pill(WorkspaceMode::SplitDiff, "Split Diff", "mode-diff", palette, cx))
                                    .child(self.render_mode_pill(WorkspaceMode::JsonTree, "JSON Tree", "mode-json", palette, cx))
                                    .child(self.render_mode_pill(WorkspaceMode::Hex, "Hex", "mode-hex", palette, cx)),
                            )
                            .child(
                                div().flex().flex_row().items_center().gap(px(6.))
                                    .when(has_macro, |grp| {
                                        grp.child(
                                            div().id("hdr-play-macro").px(px(10.)).py(px(4.)).rounded(px(999.)).cursor_pointer().bg(rgba(palette.surface)).border_1().border_color(rgba(palette.active_border)).hover(|h| h.bg(rgba(palette.surface_hover))).text_size(px(11.5)).text_color(rgba(palette.mint))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| { cx.stop_propagation(); t.editor.update(cx, |ed, cx| { ed.replay_macro(1, cx); ed.focus(w, cx); }); }))
                                                .child("Play 1×"),
                                        )
                                    })
                                    .child(
                                        div().id("hdr-find").px(px(10.)).py(px(4.)).rounded(px(999.)).cursor_pointer().bg(rgba(palette.surface)).border_1().border_color(rgba(palette.hairline)).hover(|h| h.bg(rgba(palette.surface_hover))).text_size(px(11.5)).text_color(rgba(palette.text_secondary))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| { cx.stop_propagation(); t.toggle_find(false, w, cx); }))
                                            .child("Find"),
                                    )
                                    .child(
                                        div().id("hdr-palette").px(px(10.)).py(px(4.)).rounded(px(999.)).cursor_pointer().bg(rgba(palette.surface)).border_1().border_color(rgba(palette.hairline)).hover(|h| h.bg(rgba(palette.surface_hover))).text_size(px(11.5)).text_color(rgba(palette.text_secondary))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| { cx.stop_propagation(); t.toggle_palette(w, cx); }))
                                            .child("Ctrl+Shift+P"),
                                    ),
                            ),
                    )
                    // Workspace body below top bar — holds dropdown backdrop safely below top-bar buttons.
                    .child(
                        div().relative().flex_1().w_full().flex().flex_col().overflow_hidden()
                            .when(md_bar_visible, |col| col.child(self.render_markdown_toolbar(palette, cx)))
                            .when(find_open, |col| {
                                col.child(
                                    div().id("find-bar").w_full().px(px(12.)).py(px(8.)).bg(rgba(palette.chrome)).border_b_1().border_color(rgba(palette.hairline)).flex().flex_row().items_center().gap(px(8.)).track_focus(&self.find_focus).on_key_down(cx.listener(Self::handle_find_key))
                                        .child(
                                            div().id("find-input").w(px(220.)).px(px(10.)).py(px(5.)).rounded(px(6.)).cursor_text().bg(rgba(palette.canvas)).border_1()
                                                .border_color(if find_field == FindField::Query && find_is_focused { rgba(palette.accent) } else { rgba(palette.hairline) })
                                                .text_size(px(12.5))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| { t.find.active_field = Some(FindField::Query); w.focus(&t.find_focus, cx); cx.notify(); }))
                                                .child(render_input_with_caret(find_query, find_qcur, "Find...", find_field == FindField::Query && find_is_focused, palette, UI_FONT.into())),
                                        )
                                        .when(find_show_replace, |bar| {
                                            bar.child(
                                                div().id("replace-input").w(px(200.)).px(px(10.)).py(px(5.)).rounded(px(6.)).cursor_text().bg(rgba(palette.canvas)).border_1()
                                                    .border_color(if find_field == FindField::Replace && find_is_focused { rgba(palette.accent) } else { rgba(palette.hairline) })
                                                    .text_size(px(12.5))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| { t.find.active_field = Some(FindField::Replace); w.focus(&t.find_focus, cx); cx.notify(); }))
                                                    .child(render_input_with_caret(find_repl, find_rcur, "Replace with...", find_field == FindField::Replace && find_is_focused, palette, UI_FONT.into())),
                                            )
                                        })
                                        .child(
                                            div().p(px(2.)).flex().flex_row().gap(px(2.)).rounded(px(999.)).bg(rgba(palette.surface)).border_1().border_color(rgba(palette.hairline))
                                                .child(div().id("toggle-exact").px(px(8.)).py(px(2.)).rounded(px(999.)).cursor_pointer().text_size(px(11.)).text_color(if !find_regex { rgba(palette.text_primary) } else { rgba(palette.text_secondary) }).when(!find_regex, |el| el.bg(rgba(palette.active_pill)).border_1().border_color(rgba(palette.active_border))).on_mouse_down(MouseButton::Left, cx.listener(|t, _, _, cx| { t.find.use_regex = false; cx.notify(); })).child("Exact"))
                                                .child(div().id("toggle-regex").px(px(8.)).py(px(2.)).rounded(px(999.)).cursor_pointer().text_size(px(11.)).text_color(if find_regex { rgba(palette.text_primary) } else { rgba(palette.text_secondary) }).when(find_regex, |el| el.bg(rgba(palette.active_pill)).border_1().border_color(rgba(palette.active_border))).on_mouse_down(MouseButton::Left, cx.listener(|t, _, _, cx| { t.find.use_regex = true; cx.notify(); })).child("Regex"))
                                                .child(div().id("toggle-case").px(px(8.)).py(px(2.)).rounded(px(999.)).cursor_pointer().text_size(px(11.)).text_color(if find_case { rgba(palette.text_primary) } else { rgba(palette.text_secondary) }).when(find_case, |el| el.bg(rgba(palette.active_pill)).border_1().border_color(rgba(palette.active_border))).on_mouse_down(MouseButton::Left, cx.listener(|t, _, _, cx| { t.find.case_sensitive = !t.find.case_sensitive; cx.notify(); })).child("Case")),
                                        )
                                        .when(!match_info.is_empty(), |bar| {
                                            bar.child(
                                                div().flex().flex_row().items_center().gap(px(6.))
                                                    .child(div().text_size(px(11.5)).text_color(rgba(palette.text_secondary)).child(match_info))
                                                    .when(has_find_matches, |grp| {
                                                        grp.child(
                                                            div().id("find-view-matches").px(px(9.)).py(px(2.5)).rounded(px(999.)).cursor_pointer()
                                                                .bg(if show_matches_dropdown { rgba(palette.active_pill) } else { rgba(palette.surface) })
                                                                .border_1().border_color(if show_matches_dropdown { rgba(palette.active_border) } else { rgba(palette.hairline) })
                                                                .hover(|h| h.bg(rgba(palette.surface_hover))).text_size(px(11.)).text_color(rgba(palette.text_primary))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|t, _, _, cx| { t.find.show_matches_dropdown = !t.find.show_matches_dropdown; cx.notify(); }))
                                                                .child("View"),
                                                        )
                                                    }),
                                            )
                                        })
                                        .child(div().flex_1())
                                        .when(find_show_replace, |bar| {
                                            bar.child(
                                                div().id("replace-all-btn").px(px(10.)).py(px(4.)).rounded(px(999.)).cursor_pointer()
                                                    .bg(rgba((palette.accent & 0xFFFF_FF00) | 0x26)).border_1().border_color(rgba((palette.accent & 0xFFFF_FF00) | 0x66))
                                                    .text_size(px(11.5)).text_color(rgba(palette.accent))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|t, _, _, cx| t.run_replace_all(cx)))
                                                    .child("Replace All"),
                                            )
                                        })
                                        .child(
                                            div().id("find-close").min_w(px(22.)).h(px(22.)).flex().items_center().justify_center().rounded(px(5.)).cursor_pointer().text_size(px(14.)).text_color(rgba(palette.text_secondary))
                                                .hover(|h| h.bg(rgba(palette.danger_bg)).text_color(rgba(palette.danger)))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| t.close_find(w, cx)))
                                                .child("×"),
                                        ),
                                )
                            })
                            .when(goto_open, |col| {
                                col.child(
                                    div().id("goto-bar").w_full().px(px(12.)).py(px(8.)).bg(rgba(palette.chrome)).border_b_1().border_color(rgba(palette.hairline)).flex().flex_row().items_center().gap(px(8.)).track_focus(&self.goto_focus).on_key_down(cx.listener(Self::handle_goto_key))
                                        .child(div().text_size(px(12.)).text_color(rgba(palette.text_secondary)).child("Go to Line"))
                                        .child(
                                            div().id("goto-input").w(px(140.)).px(px(10.)).py(px(5.)).rounded(px(6.)).cursor_text().bg(rgba(palette.canvas)).border_1()
                                                .border_color(if goto_is_focused { rgba(palette.accent) } else { rgba(palette.hairline) })
                                                .text_size(px(12.5))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| { w.focus(&t.goto_focus, cx); cx.notify(); }))
                                                .child(render_input_with_caret(goto_input, goto_cursor, "Line #", goto_is_focused, palette, UI_FONT.into())),
                                        )
                                        .child(
                                            div().id("goto-go").px(px(10.)).py(px(4.)).rounded(px(999.)).cursor_pointer().bg(rgba((palette.accent & 0xFFFF_FF00) | 0x26)).border_1().border_color(rgba((palette.accent & 0xFFFF_FF00) | 0x66)).text_size(px(11.5)).text_color(rgba(palette.accent))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| t.submit_goto(w, cx)))
                                                .child("Go"),
                                        )
                                        .child(div().flex_1())
                                        .child(
                                            div().id("goto-close").min_w(px(22.)).h(px(22.)).flex().items_center().justify_center().rounded(px(5.)).cursor_pointer().text_size(px(14.)).text_color(rgba(palette.text_secondary))
                                                .hover(|h| h.bg(rgba(palette.danger_bg)).text_color(rgba(palette.danger)))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| t.close_goto(w, cx)))
                                                .child("×"),
                                        ),
                                )
                            })
                            .child(
                                div().relative().flex_1().w_full().overflow_hidden().child(main_pane)
                                    .when_some(md_menu_overlay, |p, ov| p.child(ov))
                                    .when(show_matches_dropdown, |pane| {
                                        pane.child(
                                            div().id("find-matches-dropdown").absolute().top(px(6.)).left(px(12.)).w(px(460.)).max_h(px(280.)).overflow_y_scroll().bg(rgba(palette.surface)).border_1().border_color(rgba(palette.active_border)).rounded(px(10.)).p(px(6.)).flex().flex_col().gap(px(2.))
                                                .children(match_previews.into_iter().enumerate().map(|(i, (line_no, _, preview))| {
                                                    let selected = active_match_idx == Some(i);
                                                    div().id(("match-item", i)).px(px(10.)).py(px(6.)).rounded(px(6.)).cursor_pointer().flex().flex_row().items_center().gap(px(10.))
                                                        .bg(if selected { rgba(palette.active_pill) } else { rgba(0x00000000) })
                                                        .border_1().border_color(if selected { rgba(palette.active_border) } else { rgba(0x00000000) })
                                                        .hover(|h| h.bg(rgba(palette.surface_hover)))
                                                        .on_mouse_down(MouseButton::Left, cx.listener(move |t, _, w, cx| t.jump_to_match(i, w, cx)))
                                                        .child(div().w(px(26.)).text_size(px(11.5)).text_color(rgba(palette.text_muted)).child(format!("{}.", i + 1)))
                                                        .child(div().px(px(6.)).py(px(1.)).rounded(px(4.)).bg(rgba((palette.coral & 0xFFFF_FF00) | 0x22)).text_size(px(11.)).text_color(rgba(palette.coral)).child(format!("Ln {line_no}")))
                                                        .child(div().flex_1().min_w_0().overflow_hidden().font_family(self.settings.font_family.clone()).text_size(px(12.)).text_color(rgba(palette.text_primary)).child(preview))
                                                })),
                                        )
                                    }),
                            )
                            .when_some(menu_overlay, |col, overlay| col.child(overlay)),
                    )
                    .when_some(self.status_notice.clone(), |col, (msg, is_err)| {
                        col.child(
                            div()
                                .id("status-notice")
                                .w_full()
                                .px(px(14.))
                                .py(px(6.))
                                .bg(if is_err {
                                    rgba(palette.danger_bg)
                                } else {
                                    rgba(palette.surface)
                                })
                                .border_t_1()
                                .border_color(if is_err {
                                    rgba(palette.danger_border)
                                } else {
                                    rgba(palette.hairline)
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_size(px(12.))
                                        .text_color(if is_err {
                                            rgba(palette.danger)
                                        } else {
                                            rgba(palette.text_primary)
                                        })
                                        .child(msg),
                                )
                                .child(
                                    div()
                                        .id("dismiss-notice")
                                        .min_w(px(20.))
                                        .h(px(20.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(5.))
                                        .cursor_pointer()
                                        .text_size(px(13.))
                                        .text_color(rgba(palette.text_secondary))
                                        .hover(|h| {
                                            h.bg(rgba(palette.surface_hover))
                                                .text_color(rgba(palette.text_primary))
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|t, _, _, cx| {
                                                cx.stop_propagation();
                                                t.status_notice = None;
                                                cx.notify();
                                            }),
                                        )
                                        .child("×"),
                                ),
                        )
                    })
                    .child(status_bar),
            )
            .when(palette_open, |root| {
                root.child(
                    div().id("palette-backdrop").absolute().inset_0().bg(rgba(palette.backdrop)).flex().justify_center().pt(px(64.)).track_focus(&self.palette_focus)
                        .on_key_down(cx.listener(Self::handle_palette_key))
                        .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| { cx.stop_propagation(); t.close_palette(w, cx); }))
                        .child(
                            div().id("palette-card").w(px(500.)).bg(rgba(palette.surface)).border_1().border_color(rgba(palette.active_border)).rounded(px(12.)).overflow_hidden().flex().flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    div().w_full().px(px(16.)).py(px(10.)).border_b_1().border_color(rgba(palette.hairline)).flex().flex_row().items_center().justify_between().gap(px(8.))
                                        .child(
                                            div().flex_1().text_size(px(13.5))
                                                .text_color(if palette_query.is_empty() { rgba(palette.text_muted) } else { rgba(palette.text_primary) })
                                                .child(if palette_query.is_empty() { "Type a command...".to_owned() } else { palette_query }),
                                        )
                                        .child(
                                            div().id("palette-close").min_w(px(22.)).h(px(22.)).flex().items_center().justify_center().rounded(px(5.)).cursor_pointer().text_size(px(14.)).text_color(rgba(palette.text_secondary))
                                                .hover(|h| h.bg(rgba(palette.danger_bg)).text_color(rgba(palette.danger)))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|t, _, w, cx| { cx.stop_propagation(); t.close_palette(w, cx); }))
                                                .child("×"),
                                        ),
                                )
                                .when_some(palette_error, |box_el, err| {
                                    box_el.child(div().px(px(16.)).py(px(8.)).bg(rgba(palette.danger_bg)).text_size(px(11.5)).text_color(rgba(palette.danger)).child(err))
                                })
                                .child(
                                    div().p(px(6.)).flex().flex_col().gap(px(2.))
                                        .children(palette_cmds.into_iter().enumerate().map(|(i, cmd)| {
                                            let selected = i == palette_selected;
                                            div().id(("palette-cmd", i)).px(px(12.)).py(px(8.)).rounded(px(8.)).cursor_pointer().flex().flex_row().items_center().justify_between()
                                                .when(selected, |el| el.bg(rgba(palette.active_pill)).border_1().border_color(rgba(palette.active_border)))
                                                .when(!selected, |el| el.border_1().border_color(rgba(0x00000000)).hover(|h| h.bg(rgba(palette.surface_hover))))
                                                .on_mouse_down(MouseButton::Left, cx.listener(move |t, _, w, cx| { cx.stop_propagation(); t.execute_palette_command(cmd, w, cx); }))
                                                .child(div().text_size(px(13.)).text_color(rgba(palette.text_primary)).child(cmd.label()))
                                                .child(div().px(px(7.)).py(px(1.)).rounded(px(999.)).bg(rgba(palette.canvas)).text_size(px(10.5)).text_color(rgba(palette.lavender)).child(cmd.category()))
                                        })),
                                ),
                        ),
                )
            })
    }
}
