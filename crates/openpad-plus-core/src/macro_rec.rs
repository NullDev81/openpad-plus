/// Hard cap on recorded actions to bound memory and prevent runaway macros.
pub const MAX_MACRO_ACTIONS: usize = 2_000;
/// Hard cap on a single `InsertText` action payload recorded in a macro (64 KB).
pub const MAX_MACRO_TEXT_BYTES: usize = 64 * 1024;
/// Hard cap on total actions emitted by `replay_steps` to prevent UI freezes/OOM.
pub const MAX_REPLAY_STEPS: usize = 10_000;
/// Hard cap on total inserted text bytes emitted by `replay_steps` (1 MB).
pub const MAX_REPLAY_BYTES: usize = 1024 * 1024;

/// Lightweight editor actions captured by `MacroRecorder` and replayed on demand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacroAction {
    InsertText(String),
    DeleteBackward,
    DeleteForward,
    MoveLeft,
    MoveRight,
    MoveUp,
    MoveDown,
    MoveHome,
    MoveEnd,
    DuplicateLine,
    MoveLineUp,
    MoveLineDown,
    ToggleComment,
}

/// Records and replays sequences of `MacroAction` items for Notepad++-style automation.
#[derive(Debug, Clone, Default)]
pub struct MacroRecorder {
    recording: bool,
    actions: Vec<MacroAction>,
}

impl MacroRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_recording(&mut self) {
        self.actions.clear();
        self.recording = true;
    }

    pub fn stop_recording(&mut self) {
        self.recording = false;
    }

    /// Toggles recording state and returns the new `is_recording()` value.
    pub fn toggle_recording(&mut self) -> bool {
        if self.recording {
            self.stop_recording();
        } else {
            self.start_recording();
        }
        self.recording
    }

    pub fn is_recording(&self) -> bool {
        self.recording
    }

    pub fn len(&self) -> usize {
        self.actions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    pub fn clear(&mut self) {
        self.actions.clear();
    }

    pub fn record(&mut self, action: MacroAction) {
        if !self.recording || self.actions.len() >= MAX_MACRO_ACTIONS {
            return;
        }
        if let MacroAction::InsertText(ref s) = action
            && s.len() > MAX_MACRO_TEXT_BYTES
        {
            return;
        }
        self.actions.push(action);
    }

    /// Returns the recorded action sequence repeated `times` times, capped at
    /// `MAX_REPLAY_STEPS` actions and `MAX_REPLAY_BYTES` of inserted text.
    pub fn replay_steps(&self, times: usize) -> Vec<MacroAction> {
        if times == 0 || self.actions.is_empty() {
            return Vec::new();
        }
        let max_total = self
            .actions
            .len()
            .saturating_mul(times)
            .min(MAX_REPLAY_STEPS);
        let mut out = Vec::with_capacity(max_total.min(256));
        let mut emitted_bytes = 0usize;
        'outer: for _ in 0..times {
            for action in &self.actions {
                if out.len() >= max_total {
                    break 'outer;
                }
                if let MacroAction::InsertText(s) = action {
                    let next_bytes = emitted_bytes.saturating_add(s.len());
                    if next_bytes > MAX_REPLAY_BYTES {
                        break 'outer;
                    }
                    emitted_bytes = next_bytes;
                }
                out.push(action.clone());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_stop_and_replay() {
        let mut rec = MacroRecorder::new();
        assert!(!rec.is_recording());
        assert!(rec.is_empty());

        // Ignored when not recording.
        rec.record(MacroAction::DeleteBackward);
        assert!(rec.is_empty());

        rec.start_recording();
        assert!(rec.is_recording());
        rec.record(MacroAction::InsertText("hi".to_owned()));
        rec.record(MacroAction::DuplicateLine);
        rec.stop_recording();
        assert!(!rec.is_recording());
        assert_eq!(rec.len(), 2);

        // Ignored after stopping.
        rec.record(MacroAction::MoveEnd);
        assert_eq!(rec.len(), 2);

        let once = rec.replay_steps(1);
        assert_eq!(once.len(), 2);
        assert_eq!(once[0], MacroAction::InsertText("hi".to_owned()));
        assert_eq!(once[1], MacroAction::DuplicateLine);

        let five = rec.replay_steps(5);
        assert_eq!(five.len(), 10);
        assert!(rec.replay_steps(0).is_empty());
    }

    #[test]
    fn toggle_resets_and_records_new_macro() {
        let mut rec = MacroRecorder::new();
        assert!(rec.toggle_recording());
        rec.record(MacroAction::MoveLeft);
        assert!(!rec.toggle_recording());
        assert_eq!(rec.len(), 1);

        assert!(rec.toggle_recording());
        assert!(rec.is_empty());
        rec.record(MacroAction::ToggleComment);
        assert!(!rec.toggle_recording());
        assert_eq!(rec.replay_steps(1), vec![MacroAction::ToggleComment]);
    }

    #[test]
    fn enforces_record_text_and_replay_bounds() {
        let mut rec = MacroRecorder::new();
        rec.start_recording();
        rec.record(MacroAction::InsertText(
            "x".repeat(MAX_MACRO_TEXT_BYTES + 1),
        ));
        assert!(rec.is_empty());

        for _ in 0..(MAX_MACRO_ACTIONS + 500) {
            rec.record(MacroAction::MoveRight);
        }
        assert_eq!(rec.len(), MAX_MACRO_ACTIONS);
        rec.stop_recording();

        // Extreme replay multiplier cannot OOM or hang.
        let steps = rec.replay_steps(usize::MAX);
        assert_eq!(steps.len(), MAX_REPLAY_STEPS);
    }

    #[test]
    fn replay_respects_byte_budget() {
        let mut rec = MacroRecorder::new();
        rec.start_recording();
        rec.record(MacroAction::InsertText("z".repeat(MAX_MACRO_TEXT_BYTES)));
        rec.stop_recording();

        let steps = rec.replay_steps(100);
        let total_bytes: usize = steps
            .iter()
            .map(|a| match a {
                MacroAction::InsertText(s) => s.len(),
                _ => 0,
            })
            .sum();
        assert!(total_bytes > 0 && total_bytes <= MAX_REPLAY_BYTES);
    }
}
