use crate::tabs::TabState;
use openpad_plus_engines::{json_engine, line_ops};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommand {
    FormatJson,
    MinifyJson,
    SortLines,
    DeduplicateLines,
    RemoveEmptyLines,
    TrimTrailingWhitespace,
    GoToLine,
    ClearAll,
    ToggleMacroRecord,
    PlayMacro1x,
    PlayMacro5x,
    OpenSettings,
}

impl PaletteCommand {
    pub const ALL: &'static [PaletteCommand] = &[
        PaletteCommand::FormatJson,
        PaletteCommand::MinifyJson,
        PaletteCommand::SortLines,
        PaletteCommand::DeduplicateLines,
        PaletteCommand::RemoveEmptyLines,
        PaletteCommand::TrimTrailingWhitespace,
        PaletteCommand::GoToLine,
        PaletteCommand::ClearAll,
        PaletteCommand::ToggleMacroRecord,
        PaletteCommand::PlayMacro1x,
        PaletteCommand::PlayMacro5x,
        PaletteCommand::OpenSettings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PaletteCommand::FormatJson => "Format JSON",
            PaletteCommand::MinifyJson => "Minify JSON",
            PaletteCommand::SortLines => "Sort Lines",
            PaletteCommand::DeduplicateLines => "Deduplicate Lines",
            PaletteCommand::RemoveEmptyLines => "Remove Empty Lines",
            PaletteCommand::TrimTrailingWhitespace => "Trim Trailing Whitespace",
            PaletteCommand::GoToLine => "Go to Line (Ctrl+G)",
            PaletteCommand::ClearAll => "Clear All",
            PaletteCommand::ToggleMacroRecord => "Toggle Macro Recording (Ctrl+Shift+R)",
            PaletteCommand::PlayMacro1x => "Play Macro (1×)",
            PaletteCommand::PlayMacro5x => "Play Macro (5×)",
            PaletteCommand::OpenSettings => "Open Settings (Ctrl+,)",
        }
    }

    pub fn category(self) -> &'static str {
        match self {
            PaletteCommand::FormatJson | PaletteCommand::MinifyJson => "JSON",
            PaletteCommand::ToggleMacroRecord
            | PaletteCommand::PlayMacro1x
            | PaletteCommand::PlayMacro5x => "Macro",
            PaletteCommand::GoToLine | PaletteCommand::ClearAll => "Edit",
            PaletteCommand::OpenSettings => "App",
            _ => "Lines",
        }
    }

    pub fn execute(self, tab: &mut TabState) -> Result<(), String> {
        if matches!(
            self,
            PaletteCommand::FormatJson | PaletteCommand::MinifyJson
        ) && tab.document.text.len_bytes() > json_engine::MAX_JSON_BYTES
        {
            return Err("Invalid JSON: exceeds 16 MB safety limit".to_owned());
        }
        let src = tab.document.as_string();
        let out = match self {
            PaletteCommand::FormatJson => {
                json_engine::format_pretty(&src).map_err(|e| format!("Invalid JSON: {e}"))?
            }
            PaletteCommand::MinifyJson => {
                json_engine::minify(&src).map_err(|e| format!("Invalid JSON: {e}"))?
            }
            PaletteCommand::SortLines => line_ops::sort_lines(&src, false),
            PaletteCommand::DeduplicateLines => line_ops::deduplicate_lines(&src),
            PaletteCommand::RemoveEmptyLines => line_ops::remove_empty_lines(&src),
            PaletteCommand::TrimTrailingWhitespace => line_ops::trim_trailing_whitespace(&src),
            PaletteCommand::ClearAll => {
                tab.clear_all()
                    .map_err(|e| format!("WAL write failed: {e}"))?;
                return Ok(());
            }
            PaletteCommand::GoToLine
            | PaletteCommand::ToggleMacroRecord
            | PaletteCommand::PlayMacro1x
            | PaletteCommand::PlayMacro5x
            | PaletteCommand::OpenSettings => return Ok(()),
        };
        if out != src {
            tab.replace_all_text(&out)
                .map_err(|e| format!("WAL write failed: {e}"))?;
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct CommandPalette {
    pub open: bool,
    pub query: String,
    pub selected_idx: usize,
    pub last_error: Option<String>,
}

impl CommandPalette {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open = true;
            self.query.clear();
            self.selected_idx = 0;
            self.last_error = None;
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected_idx = 0;
        self.last_error = None;
    }

    pub fn filtered_commands(&self) -> Vec<PaletteCommand> {
        if self.query.is_empty() {
            return PaletteCommand::ALL.to_vec();
        }
        let q = self.query.to_ascii_lowercase();
        PaletteCommand::ALL
            .iter()
            .copied()
            .filter(|cmd| cmd.label().to_ascii_lowercase().contains(&q))
            .collect()
    }

    pub fn move_up(&mut self) {
        let len = self.filtered_commands().len();
        if len > 0 {
            self.selected_idx = if self.selected_idx == 0 {
                len - 1
            } else {
                self.selected_idx - 1
            };
        }
    }

    pub fn move_down(&mut self) {
        let len = self.filtered_commands().len();
        if len > 0 {
            self.selected_idx = (self.selected_idx + 1) % len;
        }
    }

    pub fn push_str(&mut self, s: &str) {
        self.query.push_str(s);
        self.selected_idx = 0;
        self.last_error = None;
    }

    pub fn pop_char(&mut self) {
        self.query.pop();
        self.selected_idx = 0;
        self.last_error = None;
    }

    pub fn selected_command(&self) -> Option<PaletteCommand> {
        let cmds = self.filtered_commands();
        cmds.get(self.selected_idx).copied()
    }
}
