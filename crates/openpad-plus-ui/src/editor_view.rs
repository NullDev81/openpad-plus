use crate::tabs::{
    DEFAULT_EDITOR_FONT, DEFAULT_FONT_SIZE, MAX_FONT_SIZE, MIN_FONT_SIZE, SmoothScroller, TabState,
    ThemePalette, ThemeTone, UI_FONT, line_ending_str,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use openpad_plus_core::macro_rec::{MacroAction, MacroRecorder};
use openpad_plus_engines::autocomplete::AutocompleteEngine;
use openpad_plus_engines::highlighter::{
    MAX_HIGHLIGHT_BYTES, SyntaxHighlighter, SyntaxLang, TokenKind,
};
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

const TOP_PAD: f32 = 12.0;
const OVERSCAN_LINES: usize = 3;
const GUTTER_WIDTH: f32 = 60.0;
const CONTENT_LEFT_PAD: f32 = 12.0;
const DRAG_AUTOSCROLL_MARGIN: f32 = 28.0;
const MAX_DISPLAY_LINE_BYTES: usize = 16 * 1024;

/// Replaces NUL bytes with `.` (preserving 1:1 byte length) so binary files render cleanly
/// without altering the underlying `Rope` bytes shown in Hex view.
fn sanitize_line_for_display(mut line: String) -> String {
    if line.as_bytes().contains(&0) {
        // SAFETY: replacing single ASCII byte 0x00 with ASCII byte b'.' preserves UTF-8 validity.
        for b in unsafe { line.as_bytes_mut() } {
            if *b == 0 {
                *b = b'.';
            }
        }
    }
    line
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorEvent {
    StateChanged,
    NewTab,
    CloseTab,
    OpenFile,
    SaveFile { save_as: bool },
    ToggleFind { replace: bool },
    ToggleGoToLine,
    TogglePalette,
    OpenSettings,
    ToggleMarkdownBar,
    ZoomDelta(i32),
    ZoomReset,
}

pub struct EditorView {
    active_tab: Entity<TabState>,
    focus_handle: FocusHandle,
    autocomplete: AutocompleteEngine,
    suggestions: Vec<String>,
    highlighter: SyntaxHighlighter,
    cached_version: Option<u64>,
    cached_tab_id: Option<u64>,
    cached_lang: SyntaxLang,
    cached_line_segments: Vec<Vec<(usize, usize, TokenKind)>>,
    search_matches: Vec<(usize, usize)>,
    active_match_idx: Option<usize>,
    pub macro_rec: MacroRecorder,
    palette: ThemePalette,
    font_family: SharedString,
    font_size: f32,
    word_wrap: bool,
    tab_size: usize,
    show_line_numbers: bool,
    scroller: SmoothScroller,
    last_viewport_height: f32,
    reveal_cursor_pending: bool,
    center_line_pending: Option<usize>,
    viewport_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    is_selecting: bool,
    context_menu_pos: Option<(f32, f32)>,
}

impl EventEmitter<EditorEvent> for EditorView {}

impl Focusable for EditorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn token_color(kind: TokenKind, palette: &ThemePalette) -> Rgba {
    match kind {
        TokenKind::Tag => rgba(palette.tag_color),
        TokenKind::Attribute => rgba(palette.attr_color),
        TokenKind::Keyword | TokenKind::Type => rgba(palette.keyword_color),
        TokenKind::String => rgba(palette.string_color),
        TokenKind::Number => rgba(palette.number_color),
        TokenKind::Comment => rgba(palette.comment_color),
        TokenKind::Function => rgba(palette.func_color),
        TokenKind::Operator => rgba(palette.op_color),
        TokenKind::Plain => rgba(palette.text_primary),
    }
}

fn build_line_segments(
    text: &str,
    spans: &[(Range<usize>, TokenKind)],
) -> Vec<Vec<(usize, usize, TokenKind)>> {
    let mut all_lines = Vec::new();
    let mut span_idx = 0usize;
    let mut byte_offset = 0usize;

    for raw_line in text.split('\n') {
        let display_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let line_start = byte_offset;
        let line_end = line_start + display_line.len();

        while span_idx < spans.len() && spans[span_idx].0.end <= line_start {
            span_idx += 1;
        }

        let mut segments = Vec::new();
        if !display_line.is_empty() {
            let mut j = span_idx;
            while j < spans.len() {
                let (range, kind) = &spans[j];
                if range.start >= line_end {
                    break;
                }
                let mut s = range.start.saturating_sub(line_start);
                let mut e = range.end.min(line_end).saturating_sub(line_start);
                while s > 0 && !display_line.is_char_boundary(s) {
                    s -= 1;
                }
                while e < display_line.len() && !display_line.is_char_boundary(e) {
                    e += 1;
                }
                if s < e {
                    segments.push((s, e, *kind));
                }
                j += 1;
            }
            if segments.is_empty() {
                segments.push((0, display_line.len(), TokenKind::Plain));
            }
        }

        all_lines.push(segments);
        byte_offset = byte_offset.saturating_add(raw_line.len()).saturating_add(1);
    }

    if all_lines.is_empty() {
        all_lines.push(Vec::new());
    }
    all_lines
}

fn match_state_at(
    line_start: usize,
    local_pos: usize,
    matches: &[(usize, usize)],
    active_idx: Option<usize>,
) -> Option<bool> {
    let abs = line_start + local_pos;
    for (i, &(ms, me)) in matches.iter().enumerate() {
        if me <= abs {
            continue;
        }
        if ms > abs {
            break;
        }
        return Some(active_idx == Some(i));
    }
    None
}

fn next_boundary(
    line_start: usize,
    s: usize,
    e: usize,
    matches: &[(usize, usize)],
    selection: Option<(usize, usize)>,
) -> usize {
    let (abs_s, abs_e) = (line_start + s, line_start + e);
    let mut best = e;
    for &(ms, me) in matches {
        if me <= abs_s {
            continue;
        }
        if ms >= abs_e {
            break;
        }
        if ms > abs_s && ms < abs_e {
            best = best.min(ms - line_start);
        }
        if me > abs_s && me < abs_e {
            best = best.min(me - line_start);
        }
    }
    if let Some((ss, se)) = selection {
        if ss > abs_s && ss < abs_e {
            best = best.min(ss - line_start);
        }
        if se > abs_s && se < abs_e {
            best = best.min(se - line_start);
        }
    }
    best
}

fn caret_bar(accent: u32, height: f32) -> AnyElement {
    div()
        .w(px(2.))
        .h(px(height))
        .rounded(px(1.))
        .bg(rgba(accent))
        .into_any_element()
}

fn styled_chunk(
    text: String,
    color: Rgba,
    font_family: SharedString,
    font_size: f32,
    palette: &ThemePalette,
    selected: bool,
    match_hl: Option<bool>,
) -> AnyElement {
    if text.is_empty() {
        return div().into_any_element();
    }
    let run = TextRun {
        len: text.len(),
        font: gpui::font(font_family.clone()),
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let mut el = div()
        .font_family(font_family)
        .text_size(px(font_size))
        .text_color(color);

    if let Some(is_active) = match_hl {
        if is_active {
            el = el
                .text_color(rgba(palette.text_primary))
                .bg(rgba(palette.match_active_bg))
                .border_b_1()
                .border_color(rgba(palette.coral))
                .rounded(px(3.));
        } else {
            el = el.bg(rgba(palette.match_bg)).rounded(px(3.));
        }
    } else if selected {
        el = el.bg(rgba(palette.selection_bg));
    }

    el.child(StyledText::new(text).with_runs(vec![run]))
        .into_any_element()
}

impl EditorView {
    pub fn new(active_tab: Entity<TabState>, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            active_tab,
            focus_handle: cx.focus_handle(),
            autocomplete: AutocompleteEngine::new(),
            suggestions: Vec::new(),
            highlighter: SyntaxHighlighter::new(),
            cached_version: None,
            cached_tab_id: None,
            cached_lang: SyntaxLang::Plain,
            cached_line_segments: Vec::new(),
            search_matches: Vec::new(),
            active_match_idx: None,
            macro_rec: MacroRecorder::new(),
            palette: ThemePalette::for_tone(ThemeTone::Dark),
            font_family: DEFAULT_EDITOR_FONT.into(),
            font_size: DEFAULT_FONT_SIZE,
            word_wrap: false,
            tab_size: 4,
            show_line_numbers: true,
            scroller: SmoothScroller::new(),
            last_viewport_height: 640.0,
            reveal_cursor_pending: false,
            center_line_pending: None,
            viewport_bounds: Rc::new(Cell::new(None)),
            is_selecting: false,
            context_menu_pos: None,
        };
        view.refresh_caches(cx);
        view
    }

    pub fn apply_settings(
        &mut self,
        palette: ThemePalette,
        font_family: String,
        font_size: f32,
        word_wrap: bool,
        tab_size: usize,
        show_line_numbers: bool,
    ) {
        self.palette = palette;
        let next_font: SharedString = if font_family.trim().is_empty() {
            DEFAULT_EDITOR_FONT.into()
        } else {
            font_family.trim().to_owned().into()
        };
        let next_size = font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        if self.font_family != next_font || (self.font_size - next_size).abs() > f32::EPSILON {
            self.font_family = next_font;
            self.font_size = next_size;
            self.cached_tab_id = None;
        }
        self.word_wrap = word_wrap;
        self.tab_size = if tab_size == 2 { 2 } else { 4 };
        self.show_line_numbers = show_line_numbers;
    }

    fn line_height(&self) -> f32 {
        (self.font_size * 1.6).round()
    }

    fn gutter_width(&self) -> f32 {
        if self.show_line_numbers {
            GUTTER_WIDTH
        } else {
            0.0
        }
    }

    pub fn cancel_transient_interactions(&mut self) {
        self.is_selecting = false;
        self.context_menu_pos = None;
        self.suggestions.clear();
    }

    pub fn set_active_tab(&mut self, tab: Entity<TabState>, cx: &mut Context<Self>) {
        self.cancel_transient_interactions();
        self.active_tab = tab;
        self.scroller.reset();
        self.reveal_cursor_pending = true;
        self.refresh_caches(cx);
        cx.notify();
    }

    pub fn set_search_highlights(
        &mut self,
        matches: Vec<(usize, usize)>,
        active_idx: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.search_matches = matches;
        self.active_match_idx = active_idx;
        cx.notify();
    }

    pub fn clear_search_highlights(&mut self, cx: &mut Context<Self>) {
        if !self.search_matches.is_empty() || self.active_match_idx.is_some() {
            self.search_matches.clear();
            self.active_match_idx = None;
            cx.notify();
        }
    }

    pub fn reveal_cursor(&mut self, cx: &mut Context<Self>) {
        self.reveal_cursor_pending = true;
        cx.notify();
    }

    pub fn go_to_line(&mut self, line_1based: usize, cx: &mut Context<Self>) {
        let target_idx = line_1based.saturating_sub(1);
        self.active_tab.update(cx, |tab, cx| {
            tab.clear_selection();
            tab.preferred_col = None;
            tab.set_cursor_line_col(target_idx, 0);
            cx.notify();
        });
        let clamped_idx = {
            let total = self.active_tab.read(cx).total_lines();
            target_idx.min(total.saturating_sub(1))
        };
        self.center_line_pending = Some(clamped_idx);
        self.refresh_caches(cx);
        cx.emit(EditorEvent::StateChanged);
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    pub fn toggle_macro_recording(&mut self, cx: &mut Context<Self>) {
        self.macro_rec.toggle_recording();
        cx.emit(EditorEvent::StateChanged);
        cx.notify();
    }

    pub fn replay_macro(&mut self, times: usize, cx: &mut Context<Self>) {
        let steps = self.macro_rec.replay_steps(times);
        if steps.is_empty() {
            return;
        }
        if self.macro_rec.is_recording() {
            self.macro_rec.stop_recording();
        }
        for action in steps {
            self.execute_action(&action, false, cx);
        }
        self.reveal_cursor_pending = true;
        self.refresh_caches(cx);
        cx.emit(EditorEvent::StateChanged);
        cx.notify();
    }

    pub fn copy_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.active_tab.read(cx).selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub fn cut_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.active_tab.read(cx).selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.active_tab.update(cx, |tab, cx| {
                let _ = tab.delete_selection();
                cx.notify();
            });
            self.reveal_cursor_pending = true;
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.notify();
        }
    }

    pub fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            && !text.is_empty()
        {
            self.active_tab.update(cx, |tab, cx| {
                let _ = tab.paste_atomic(&text);
                cx.notify();
            });
            self.reveal_cursor_pending = true;
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.notify();
        }
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.active_tab.update(cx, |tab, cx| {
            tab.select_all();
            cx.notify();
        });
        cx.emit(EditorEvent::StateChanged);
        cx.notify();
    }

    fn execute_action(&mut self, action: &MacroAction, record: bool, cx: &mut Context<Self>) {
        if record {
            self.macro_rec.record(action.clone());
        }
        match action {
            MacroAction::InsertText(s) => {
                self.active_tab.update(cx, |tab, cx| {
                    let _ = tab.replace_selection_or_insert(s);
                    cx.notify();
                });
            }
            MacroAction::DeleteBackward => {
                self.active_tab.update(cx, |tab, cx| {
                    if tab.delete_backward().unwrap_or(false) {
                        cx.notify();
                    }
                });
            }
            MacroAction::DeleteForward => {
                self.active_tab.update(cx, |tab, cx| {
                    if tab.delete_forward().unwrap_or(false) {
                        cx.notify();
                    }
                });
            }
            MacroAction::MoveLeft => self.active_tab.update(cx, |tab, cx| {
                tab.move_left_sel(false);
                cx.notify();
            }),
            MacroAction::MoveRight => self.active_tab.update(cx, |tab, cx| {
                tab.move_right_sel(false);
                cx.notify();
            }),
            MacroAction::MoveUp => self.active_tab.update(cx, |tab, cx| {
                tab.move_up_sel(false);
                cx.notify();
            }),
            MacroAction::MoveDown => self.active_tab.update(cx, |tab, cx| {
                tab.move_down_sel(false);
                cx.notify();
            }),
            MacroAction::MoveHome => self.active_tab.update(cx, |tab, cx| {
                tab.move_home_sel(false);
                cx.notify();
            }),
            MacroAction::MoveEnd => self.active_tab.update(cx, |tab, cx| {
                tab.move_end_sel(false);
                cx.notify();
            }),
            MacroAction::DuplicateLine => self.active_tab.update(cx, |tab, cx| {
                let _ = tab.duplicate_line();
                cx.notify();
            }),
            MacroAction::MoveLineUp => self.active_tab.update(cx, |tab, cx| {
                let _ = tab.move_line_up();
                cx.notify();
            }),
            MacroAction::MoveLineDown => self.active_tab.update(cx, |tab, cx| {
                let _ = tab.move_line_down();
                cx.notify();
            }),
            MacroAction::ToggleComment => self.active_tab.update(cx, |tab, cx| {
                let _ = tab.toggle_line_comment();
                cx.notify();
            }),
        }
    }

    fn perform_action(&mut self, action: MacroAction, cx: &mut Context<Self>) {
        self.execute_action(&action, true, cx);
        self.reveal_cursor_pending = true;
        self.refresh_caches(cx);
        cx.emit(EditorEvent::StateChanged);
        cx.notify();
    }

    pub fn refresh_caches(&mut self, cx: &App) {
        let tab = self.active_tab.read(cx);
        let (tab_id, doc_ver, lang) = (tab.id, tab.document.version(), tab.syntax_lang());
        let (prefix, prev) = tab.current_word_context();

        if self.cached_tab_id != Some(tab_id)
            || self.cached_version != Some(doc_ver)
            || self.cached_lang != lang
        {
            let ac_key = (tab_id.wrapping_shl(32)) ^ doc_ver;
            if tab.document.text.len_bytes() > MAX_HIGHLIGHT_BYTES {
                self.cached_line_segments.clear();
                let slice = tab.read_byte_slice(0, MAX_HIGHLIGHT_BYTES);
                let valid_len = match std::str::from_utf8(&slice) {
                    Ok(s) => s.len(),
                    Err(e) => e.valid_up_to(),
                };
                if let Ok(window_text) = std::str::from_utf8(&slice[..valid_len]) {
                    self.autocomplete.index_if_changed(ac_key, window_text);
                }
            } else {
                let text = tab.document.as_string();
                let spans = self.highlighter.highlight_cached(doc_ver, lang, &text);
                self.cached_line_segments = build_line_segments(&text, spans);
                self.autocomplete.index_if_changed(ac_key, &text);
            }
            self.cached_tab_id = Some(tab_id);
            self.cached_version = Some(doc_ver);
            self.cached_lang = lang;
        }

        if prefix.is_empty() {
            self.suggestions.clear();
        } else {
            self.suggestions = self
                .autocomplete
                .suggest(&prefix, prev.as_deref(), 5)
                .into_iter()
                .filter(|s| s != &prefix)
                .collect();
        }
    }

    fn byte_offset_at_point(&self, pos: Point<Pixels>, window: &Window, cx: &App) -> usize {
        let tab = self.active_tab.read(cx);
        let total_lines = tab.total_lines();
        let lh = self.line_height().max(12.0);
        let origin = self
            .viewport_bounds
            .get()
            .map_or(point(px(0.), px(0.)), |b| b.origin);
        let py = f32::from(pos.y - origin.y);
        let scroll_y = if self.scroller.current_y.is_finite() {
            self.scroller.current_y
        } else {
            0.0
        };
        if !py.is_finite() {
            return tab.cursor_byte.min(tab.document.text.len_bytes());
        }
        let rel_y = py + scroll_y - TOP_PAD;
        if rel_y < 0.0 {
            return 0;
        }
        let line_f = (rel_y / lh).floor();
        if !line_f.is_finite() || line_f >= total_lines as f32 {
            return tab.document.text.len_bytes();
        }
        let line_idx = line_f.max(0.0) as usize;
        let line_start = tab.document.text.line_to_byte(line_idx);
        let (raw_display, _) = tab.line_display_prefix(line_idx, MAX_DISPLAY_LINE_BYTES);
        let display = sanitize_line_for_display(raw_display);
        if display.is_empty() {
            return line_start;
        }
        let rel_x = f32::from(pos.x - origin.x) - self.gutter_width() - CONTENT_LEFT_PAD;
        if !rel_x.is_finite() || rel_x <= 0.0 {
            return line_start;
        }
        let run = TextRun {
            len: display.len(),
            font: gpui::font(self.font_family.clone()),
            color: rgba(self.palette.text_primary).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window.text_system().shape_line(
            display.clone().into(),
            px(self.font_size),
            &[run],
            None,
        );
        let local_byte = shaped.closest_index_for_x(px(rel_x)).min(display.len());
        tab.clamp_byte(line_start.saturating_add(local_byte))
    }

    fn begin_pointer_selection(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu_pos = None;
        self.focus(window, cx);
        let target_byte = self.byte_offset_at_point(event.position, window, cx);
        self.is_selecting = true;
        let extend = event.modifiers.shift;
        self.active_tab.update(cx, |tab, cx| {
            tab.preferred_col = None;
            if extend {
                if tab.selection_anchor.is_none() {
                    tab.selection_anchor = Some(tab.cursor_byte);
                }
            } else {
                tab.selection_anchor = Some(target_byte);
            }
            tab.cursor_byte = target_byte;
            cx.notify();
        });
        self.refresh_caches(cx);
        cx.emit(EditorEvent::StateChanged);
        cx.notify();
    }

    fn update_pointer_selection(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_selecting {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.finish_pointer_selection(cx);
            return;
        }
        let target_byte = self.byte_offset_at_point(event.position, window, cx);
        if let Some(bounds) = self.viewport_bounds.get() {
            let local_y = f32::from(event.position.y - bounds.origin.y);
            let view_h = f32::from(bounds.size.height);
            let lh = self.line_height();
            let total = self.active_tab.read(cx).total_lines();
            self.scroller
                .set_bounds(total, lh, view_h.max(200.0), TOP_PAD);
            if local_y < DRAG_AUTOSCROLL_MARGIN {
                self.scroller.on_wheel(lh * 0.75);
            } else if local_y > view_h - DRAG_AUTOSCROLL_MARGIN {
                self.scroller.on_wheel(-lh * 0.75);
            }
        }
        self.active_tab.update(cx, |tab, cx| {
            tab.preferred_col = None;
            tab.cursor_byte = target_byte;
            cx.notify();
        });
        cx.emit(EditorEvent::StateChanged);
        cx.notify();
    }

    fn finish_pointer_selection(&mut self, cx: &mut Context<Self>) {
        if !self.is_selecting {
            return;
        }
        self.is_selecting = false;
        self.active_tab.update(cx, |tab, cx| {
            if tab.selection_anchor == Some(tab.cursor_byte) {
                tab.selection_anchor = None;
                cx.notify();
            }
        });
    }

    fn open_context_menu(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Right-clicking preserves any active text selection.
        self.is_selecting = false;
        self.focus(window, cx);
        let (rel_x, rel_y) = if let Some(bounds) = self.viewport_bounds.get() {
            let max_x = (f32::from(bounds.size.width) - 180.0).max(4.0);
            let max_y = (f32::from(bounds.size.height) - 150.0).max(4.0);
            let raw_x = f32::from(event.position.x - bounds.origin.x);
            let raw_y = f32::from(event.position.y - bounds.origin.y);
            (
                if raw_x.is_finite() {
                    raw_x.clamp(4.0, max_x)
                } else {
                    4.0
                },
                if raw_y.is_finite() {
                    raw_y.clamp(4.0, max_y)
                } else {
                    4.0
                },
            )
        } else {
            (24.0, 24.0)
        };
        self.context_menu_pos = Some((rel_x, rel_y));
        cx.notify();
    }

    fn accept_top_suggestion(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(top) = self.suggestions.first().cloned() else {
            return false;
        };
        self.active_tab.update(cx, |tab, cx| {
            tab.clamp_cursor();
            let (prefix, _) = tab.current_word_context();
            let start = tab.cursor_byte.saturating_sub(prefix.len());
            let _ = tab.document.replace_range(start, prefix.len(), &top);
            tab.cursor_byte = start + top.len();
            tab.selection_anchor = None;
            tab.refresh_dirty();
            cx.notify();
        });
        self.reveal_cursor_pending = true;
        self.refresh_caches(cx);
        cx.emit(EditorEvent::StateChanged);
        cx.notify();
        true
    }

    fn handle_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lh = self.line_height();
        let dy = match event.delta {
            ScrollDelta::Pixels(p) => f32::from(p.y),
            ScrollDelta::Lines(l) => l.y * lh * 3.0,
        };
        let total = self.active_tab.read(cx).total_lines();
        self.scroller
            .set_bounds(total, lh, self.last_viewport_height, TOP_PAD);
        self.scroller.on_wheel(dy);
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let mods = ks.modifiers;
        let key = ks.key.as_str();
        let ctrl = mods.control || mods.platform;

        if ctrl && mods.shift && key.eq_ignore_ascii_case("p") {
            cx.emit(EditorEvent::TogglePalette);
            cx.stop_propagation();
            return;
        }
        if ctrl && mods.shift && key.eq_ignore_ascii_case("r") {
            self.toggle_macro_recording(cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && mods.shift && key.eq_ignore_ascii_case("m") {
            cx.emit(EditorEvent::ToggleMarkdownBar);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key == "," {
            cx.emit(EditorEvent::OpenSettings);
            cx.stop_propagation();
            return;
        }
        if ctrl && (key == "=" || key == "+") {
            cx.emit(EditorEvent::ZoomDelta(1));
            cx.stop_propagation();
            return;
        }
        if ctrl && key == "-" {
            cx.emit(EditorEvent::ZoomDelta(-1));
            cx.stop_propagation();
            return;
        }
        if ctrl && key == "0" {
            cx.emit(EditorEvent::ZoomReset);
            cx.stop_propagation();
            return;
        }
        if ctrl && key.eq_ignore_ascii_case("s") {
            cx.emit(EditorEvent::SaveFile {
                save_as: mods.shift,
            });
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("o") {
            cx.emit(EditorEvent::OpenFile);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("n") {
            cx.emit(EditorEvent::NewTab);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("w") {
            cx.emit(EditorEvent::CloseTab);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("f") {
            cx.emit(EditorEvent::ToggleFind { replace: false });
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("h") {
            cx.emit(EditorEvent::ToggleFind { replace: true });
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("g") {
            cx.emit(EditorEvent::ToggleGoToLine);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("a") {
            self.select_all(cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("c") {
            self.copy_selection(cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("x") {
            self.cut_selection(cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("v") {
            self.paste_clipboard(cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("d") {
            self.perform_action(MacroAction::DuplicateLine, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key == "/" {
            self.perform_action(MacroAction::ToggleComment, cx);
            cx.stop_propagation();
            return;
        }
        if mods.alt && !ctrl && key == "up" {
            self.perform_action(MacroAction::MoveLineUp, cx);
            cx.stop_propagation();
            return;
        }
        if mods.alt && !ctrl && key == "down" {
            self.perform_action(MacroAction::MoveLineDown, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("b") {
            self.active_tab.update(cx, |tab, cx| {
                let _ = tab.insert_markdown_wrap("**", "**", "bold");
                cx.notify();
            });
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("i") {
            self.active_tab.update(cx, |tab, cx| {
                let _ = tab.insert_markdown_wrap("*", "*", "italic");
                cx.notify();
            });
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.stop_propagation();
            return;
        }
        if ctrl && mods.shift && key.eq_ignore_ascii_case("x") {
            self.active_tab.update(cx, |tab, cx| {
                let _ = tab.insert_markdown_wrap("~~", "~~", "strikethrough");
                cx.notify();
            });
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("k") {
            self.active_tab.update(cx, |tab, cx| {
                let _ = tab.insert_markdown_wrap("[", "](https://)", "link");
                cx.notify();
            });
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key == "space" {
            self.active_tab.update(cx, |tab, cx| {
                let _ = tab.clear_line_markdown_formatting();
                cx.notify();
            });
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.stop_propagation();
            return;
        }
        if ctrl && key == "left" {
            self.active_tab.update(cx, |tab, cx| {
                tab.move_word_left_sel(mods.shift);
                cx.notify();
            });
            self.reveal_cursor_pending = true;
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if ctrl && key == "right" {
            self.active_tab.update(cx, |tab, cx| {
                tab.move_word_right_sel(mods.shift);
                cx.notify();
            });
            self.reveal_cursor_pending = true;
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("z") {
            self.active_tab.update(cx, |tab, cx| {
                if tab.document.undo().unwrap_or(false) {
                    tab.clear_selection();
                    tab.clamp_cursor();
                    tab.refresh_dirty();
                    cx.notify();
                }
            });
            self.reveal_cursor_pending = true;
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if ctrl && !mods.shift && key.eq_ignore_ascii_case("y") {
            self.active_tab.update(cx, |tab, cx| {
                if tab.document.redo().unwrap_or(false) {
                    tab.clear_selection();
                    tab.clamp_cursor();
                    tab.refresh_dirty();
                    cx.notify();
                }
            });
            self.reveal_cursor_pending = true;
            self.refresh_caches(cx);
            cx.emit(EditorEvent::StateChanged);
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if mods.shift && !ctrl && !mods.alt {
            match key {
                "left" | "right" | "up" | "down" | "home" | "end" => {
                    self.active_tab.update(cx, |tab, cx| {
                        match key {
                            "left" => tab.move_left_sel(true),
                            "right" => tab.move_right_sel(true),
                            "up" => tab.move_up_sel(true),
                            "down" => tab.move_down_sel(true),
                            "home" => tab.move_home_sel(true),
                            _ => tab.move_end_sel(true),
                        }
                        cx.notify();
                    });
                    self.reveal_cursor_pending = true;
                    self.refresh_caches(cx);
                    cx.emit(EditorEvent::StateChanged);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "tab" => {
                    let ts = self.tab_size;
                    self.active_tab.update(cx, |tab, cx| {
                        let _ = tab.indent_line(true, ts);
                        cx.notify();
                    });
                    self.reveal_cursor_pending = true;
                    self.refresh_caches(cx);
                    cx.emit(EditorEvent::StateChanged);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        match key {
            "enter" => {
                // Respect active line_ending + preserve leading indentation.
                let payload = {
                    let tab = self.active_tab.read(cx);
                    let eol = line_ending_str(tab.line_ending);
                    let indent = tab.current_line_leading_indent();
                    format!("{eol}{indent}")
                };
                self.perform_action(MacroAction::InsertText(payload), cx);
            }
            "backspace" => self.perform_action(MacroAction::DeleteBackward, cx),
            "delete" => self.perform_action(MacroAction::DeleteForward, cx),
            "home" => self.perform_action(MacroAction::MoveHome, cx),
            "end" => self.perform_action(MacroAction::MoveEnd, cx),
            "up" => self.perform_action(MacroAction::MoveUp, cx),
            "down" => self.perform_action(MacroAction::MoveDown, cx),
            "left" => self.perform_action(MacroAction::MoveLeft, cx),
            "right" => self.perform_action(MacroAction::MoveRight, cx),
            "tab" => {
                if !self.accept_top_suggestion(cx) {
                    let spaces = " ".repeat(self.tab_size);
                    self.perform_action(MacroAction::InsertText(spaces), cx);
                }
            }
            "escape" => {
                self.is_selecting = false;
                if self.context_menu_pos.take().is_some() {
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                self.suggestions.clear();
                self.active_tab.update(cx, |tab, cx| {
                    tab.clear_selection();
                    cx.notify();
                });
                cx.notify();
            }
            _ => {
                if !ctrl && !mods.alt {
                    if let Some(ch) = ks.key_char.as_deref() {
                        if !ch.is_empty() && !ch.chars().any(char::is_control) {
                            self.perform_action(MacroAction::InsertText(ch.to_owned()), cx);
                        }
                    } else if key == "space" {
                        self.perform_action(MacroAction::InsertText(" ".to_owned()), cx);
                    }
                }
            }
        }
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lh = self.line_height().max(12.0);
        let raw_vh = f32::from(window.viewport_size().height);
        let viewport_h = if raw_vh.is_finite() {
            (raw_vh - 76.0).max(200.0)
        } else {
            640.0
        };
        self.last_viewport_height = viewport_h;

        let palette = self.palette;
        let word_wrap = self.word_wrap;
        let font_family = self.font_family.clone();
        let font_size = self.font_size;
        let caret_h = (font_size + 3.0).round();
        let is_editor_focused = self.focus_handle.is_focused(window);
        let show_line_numbers = self.show_line_numbers;
        let gutter_w = self.gutter_width();

        let tab = self.active_tab.read(cx);
        let total_lines = tab.total_lines();
        let (cursor_line_1, _) = tab.cursor_line_col();
        let cursor_line_idx = cursor_line_1.saturating_sub(1);
        let cursor_byte = tab.cursor_byte.min(tab.document.text.len_bytes());
        let selection = tab.selection_range();

        self.scroller
            .set_bounds(total_lines, lh, viewport_h, TOP_PAD);
        if let Some(target_line) = self.center_line_pending.take() {
            self.scroller.center_line(target_line, lh, viewport_h);
        } else if self.reveal_cursor_pending {
            self.reveal_cursor_pending = false;
            self.scroller
                .ensure_visible(cursor_line_idx, lh, viewport_h, TOP_PAD);
        }

        if self.scroller.animating && !self.scroller.frame_scheduled {
            self.scroller.frame_scheduled = true;
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.scroller.tick();
                    cx.notify();
                });
            });
        }

        let first_visible = ((self.scroller.current_y / lh).floor().max(0.0) as usize)
            .min(total_lines.saturating_sub(1));
        let end_visible =
            (first_visible + (viewport_h / lh).ceil() as usize + OVERSCAN_LINES).min(total_lines);
        let sub_pixel_offset = self.scroller.current_y - (first_visible as f32 * lh);

        let mut line_rows = Vec::with_capacity(end_visible - first_visible);
        let has_matches = !self.search_matches.is_empty();

        for idx in first_visible..end_visible {
            let (raw_display, line_truncated) =
                tab.line_display_prefix(idx, MAX_DISPLAY_LINE_BYTES);
            let display_line = sanitize_line_for_display(raw_display);
            let line_start_byte = tab.document.text.line_to_byte(idx);
            let is_cursor_line = idx == cursor_line_idx;
            let line_end_byte = line_start_byte + display_line.len();
            let line_has_sel =
                selection.is_some_and(|(ss, se)| ss < line_end_byte && se > line_start_byte);

            let caret_col = if is_cursor_line && is_editor_focused {
                let mut col = cursor_byte
                    .saturating_sub(line_start_byte)
                    .min(display_line.len());
                while col > 0 && !display_line.is_char_boundary(col) {
                    col -= 1;
                }
                Some(col)
            } else {
                None
            };

            let mut row_children: Vec<AnyElement> = Vec::new();
            let mut caret_drawn = false;

            if display_line.is_empty() {
                if caret_col.is_some() {
                    row_children.push(caret_bar(palette.accent, caret_h));
                } else {
                    row_children.push(
                        div()
                            .font_family(font_family.clone())
                            .text_size(px(font_size))
                            .when(
                                selection.is_some_and(|(ss, se)| {
                                    ss <= line_start_byte && se > line_start_byte
                                }),
                                |el| el.w(px(6.)).bg(rgba(palette.selection_bg)),
                            )
                            .child(" ")
                            .into_any_element(),
                    );
                }
            } else {
                let fallback = [(0usize, display_line.len(), TokenKind::Plain)];
                let segments: &[(usize, usize, TokenKind)] = self
                    .cached_line_segments
                    .get(idx)
                    .map(Vec::as_slice)
                    .unwrap_or(&fallback);

                for &(seg_s, seg_e, kind) in segments {
                    if seg_e > display_line.len() || seg_s >= seg_e {
                        continue;
                    }
                    let color = token_color(kind, &palette);
                    let mut pos = seg_s;
                    while pos < seg_e {
                        let mut end = if has_matches || line_has_sel {
                            next_boundary(
                                line_start_byte,
                                pos,
                                seg_e,
                                &self.search_matches,
                                selection,
                            )
                        } else {
                            seg_e
                        };
                        while end > pos && !display_line.is_char_boundary(end) {
                            end -= 1;
                        }
                        if end <= pos {
                            end = seg_e;
                        }
                        let abs_pos = line_start_byte + pos;
                        let selected =
                            selection.is_some_and(|(ss, se)| abs_pos >= ss && abs_pos < se);
                        let match_hl = if has_matches {
                            match_state_at(
                                line_start_byte,
                                pos,
                                &self.search_matches,
                                self.active_match_idx,
                            )
                        } else {
                            None
                        };

                        if let Some(col) = caret_col
                            && !caret_drawn
                            && col >= pos
                            && col < end
                            && display_line.is_char_boundary(pos)
                            && display_line.is_char_boundary(col)
                            && display_line.is_char_boundary(end)
                        {
                            if col > pos {
                                row_children.push(styled_chunk(
                                    display_line[pos..col].to_owned(),
                                    color,
                                    font_family.clone(),
                                    font_size,
                                    &palette,
                                    selected,
                                    match_hl,
                                ));
                            }
                            row_children.push(caret_bar(palette.accent, caret_h));
                            row_children.push(styled_chunk(
                                display_line[col..end].to_owned(),
                                color,
                                font_family.clone(),
                                font_size,
                                &palette,
                                selected,
                                match_hl,
                            ));
                            caret_drawn = true;
                            pos = end;
                            continue;
                        }

                        if display_line.is_char_boundary(pos)
                            && display_line.is_char_boundary(end)
                            && pos < end
                        {
                            row_children.push(styled_chunk(
                                display_line[pos..end].to_owned(),
                                color,
                                font_family.clone(),
                                font_size,
                                &palette,
                                selected,
                                match_hl,
                            ));
                        }
                        pos = end;
                    }
                }
                if caret_col.is_some() && !caret_drawn {
                    row_children.push(caret_bar(palette.accent, caret_h));
                }
                if line_truncated {
                    row_children.push(
                        div()
                            .ml(px(8.))
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(rgba(palette.surface))
                            .border_1()
                            .border_color(rgba(palette.hairline))
                            .font_family(UI_FONT)
                            .text_size(px(10.5))
                            .text_color(rgba(palette.text_muted))
                            .child("… truncated for display")
                            .into_any_element(),
                    );
                }
            }

            let content_row = div()
                .flex_1()
                .min_w_0()
                .font_family(font_family.clone())
                .text_size(px(font_size))
                .pl(px(CONTENT_LEFT_PAD))
                .pr(px(14.))
                .flex()
                .flex_row()
                .items_center()
                .when(word_wrap, |el| el.flex_wrap())
                .children(row_children);

            line_rows.push(
                div()
                    .id(("editor-line", idx))
                    .w_full()
                    .when(!word_wrap, |el| el.h(px(lh)))
                    .when(word_wrap, |el| el.min_h(px(lh)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .cursor_text()
                    .bg(if is_cursor_line {
                        rgba(palette.active_line)
                    } else {
                        rgba(0x00000000)
                    })
                    .when(show_line_numbers, |row| {
                        row.child(
                            div()
                                .w(px(GUTTER_WIDTH))
                                .h_full()
                                .pr(px(14.))
                                .flex()
                                .items_center()
                                .justify_end()
                                .font_family(font_family.clone())
                                .text_size(px((font_size - 1.5).max(11.0)))
                                .bg(rgba(palette.gutter))
                                .border_r_1()
                                .border_color(rgba(palette.hairline))
                                .text_color(if is_cursor_line {
                                    rgba(palette.text_primary)
                                } else {
                                    rgba(palette.text_muted)
                                })
                                .child(format!("{}", idx + 1)),
                        )
                    })
                    .child(content_row),
            );
        }

        let show_scrollbar = self.scroller.max_y > 1.0;
        let total_content_h = (total_lines as f32) * lh + TOP_PAD * 2.0;
        let thumb_h = ((viewport_h / total_content_h) * viewport_h)
            .clamp(28.0, viewport_h)
            .min(viewport_h);
        let thumb_top = if self.scroller.max_y > 0.0 {
            (self.scroller.current_y / self.scroller.max_y) * (viewport_h - thumb_h).max(0.0)
        } else {
            0.0
        };

        let suggestions = self.suggestions.clone();
        let has_selection = selection.is_some();
        let context_menu_pos = self.context_menu_pos;
        let bounds_cell = self.viewport_bounds.clone();
        let cursor_viewport_row = cursor_line_idx.saturating_sub(first_visible) as f32;
        let popup_top = TOP_PAD - sub_pixel_offset + (cursor_viewport_row + 1.0) * lh + 4.0;

        div()
            .id("editor-view")
            .relative()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .cursor_text()
            .bg(rgba(palette.canvas))
            .font_family(font_family.clone())
            .text_size(px(font_size))
            .line_height(px(lh))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_scroll(cx.listener(Self::handle_scroll_wheel))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(Self::begin_pointer_selection),
            )
            .on_mouse_move(cx.listener(Self::update_pointer_selection))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_pointer_selection(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_pointer_selection(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_context_menu(event, window, cx);
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_cell.set(Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .id("editor-lines")
                    .w_full()
                    .font_family(font_family.clone())
                    .text_size(px(font_size))
                    .mt(px(TOP_PAD - sub_pixel_offset))
                    .flex()
                    .flex_col()
                    .children(line_rows),
            )
            .when_some(context_menu_pos, |el, (mx, my)| {
                let item_fg = |enabled: bool| {
                    if enabled {
                        rgba(palette.text_primary)
                    } else {
                        rgba(palette.text_muted)
                    }
                };
                el.child(
                    div()
                        .id("editor-context-menu")
                        .absolute()
                        .top(px(my))
                        .left(px(mx))
                        .w(px(176.))
                        .p(px(5.))
                        .rounded(px(9.))
                        .cursor_default()
                        .bg(rgba(palette.surface))
                        .border_1()
                        .border_color(rgba(palette.active_border))
                        .font_family(UI_FONT)
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            if this.context_menu_pos.take().is_some() {
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .id("ctx-cut")
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .hover(|h| h.bg(rgba(palette.surface_hover)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.context_menu_pos = None;
                                        this.cut_selection(cx);
                                        this.focus(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(item_fg(has_selection))
                                        .child("Cut"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgba(palette.text_muted))
                                        .child("Ctrl+X"),
                                ),
                        )
                        .child(
                            div()
                                .id("ctx-copy")
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .hover(|h| h.bg(rgba(palette.surface_hover)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.context_menu_pos = None;
                                        this.copy_selection(cx);
                                        this.focus(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(item_fg(has_selection))
                                        .child("Copy"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgba(palette.text_muted))
                                        .child("Ctrl+C"),
                                ),
                        )
                        .child(
                            div()
                                .id("ctx-paste")
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .hover(|h| h.bg(rgba(palette.surface_hover)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.context_menu_pos = None;
                                        this.paste_clipboard(cx);
                                        this.focus(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(rgba(palette.text_primary))
                                        .child("Paste"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgba(palette.text_muted))
                                        .child("Ctrl+V"),
                                ),
                        )
                        .child(div().h(px(1.)).my(px(3.)).bg(rgba(palette.hairline)))
                        .child(
                            div()
                                .id("ctx-select-all")
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .hover(|h| h.bg(rgba(palette.surface_hover)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.context_menu_pos = None;
                                        this.select_all(cx);
                                        this.focus(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(rgba(palette.text_primary))
                                        .child("Select All"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgba(palette.text_muted))
                                        .child("Ctrl+A"),
                                ),
                        ),
                )
            })
            .when(show_scrollbar, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(thumb_top))
                        .right(px(4.))
                        .w(px(4.))
                        .h(px(thumb_h))
                        .rounded(px(999.))
                        .bg(rgba(palette.scrollbar_thumb)),
                )
            })
            .when(!suggestions.is_empty() && is_editor_focused, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(popup_top.clamp(12.0, (viewport_h - 140.0).max(12.0))))
                        .left(px(gutter_w + CONTENT_LEFT_PAD))
                        .min_w(px(230.))
                        .max_w(px(360.))
                        .bg(rgba(palette.surface))
                        .border_1()
                        .border_color(rgba(palette.active_border))
                        .rounded(px(8.))
                        .py(px(4.))
                        .flex()
                        .flex_col()
                        .children(suggestions.into_iter().enumerate().map(|(i, word)| {
                            div()
                                .px(px(10.))
                                .py(px(4.))
                                .mx(px(4.))
                                .rounded(px(5.))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .bg(if i == 0 {
                                    rgba(palette.active_pill)
                                } else {
                                    rgba(0x00000000)
                                })
                                .font_family(font_family.clone())
                                .text_size(px(13.))
                                .text_color(if i == 0 {
                                    rgba(palette.text_primary)
                                } else {
                                    rgba(palette.text_secondary)
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .size(px(5.))
                                                .rounded(px(999.))
                                                .bg(rgba(palette.mint)),
                                        )
                                        .child(word),
                                )
                                .when(i == 0, |row| {
                                    row.child(
                                        div()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(rgba(palette.keycap_bg))
                                            .font_family(UI_FONT)
                                            .text_size(px(10.5))
                                            .text_color(rgba(palette.text_secondary))
                                            .child("Tab"),
                                    )
                                })
                        })),
                )
            })
    }
}
