use crate::tabs::{TabState, ThemePalette, UI_FONT, lang_badge_color};
use gpui::prelude::FluentBuilder;
use gpui::*;
use openpad_plus_engines::encoding::LineEnding;

pub fn render_status_bar<F>(
    tab: &TabState,
    palette: ThemePalette,
    zoom_percent: u32,
    is_recording_macro: bool,
    on_eol: F,
) -> impl IntoElement + use<F>
where
    F: Fn(LineEnding, &mut Window, &mut App) + 'static,
{
    let (line, col) = tab.cursor_line_col();
    let total_lines = tab.total_lines();
    let total_chars = tab.total_chars();
    let current_eol = tab.line_ending;
    let encoding = tab.encoding_name;
    let lang = tab.syntax_lang();
    let lang_color = lang_badge_color(lang, palette.is_light);
    let on_eol = std::rc::Rc::new(on_eol);

    let eol_pill = |target: LineEnding, label: &'static str, id: &'static str| {
        let active = current_eol == target;
        let cb = on_eol.clone();
        div()
            .id(id)
            .px(px(10.))
            .py(px(1.5))
            .rounded(px(999.))
            .cursor_pointer()
            .text_size(px(11.5))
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
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                cb(target, window, cx);
            })
            .child(label)
    };

    div()
        .w_full()
        .h(px(32.))
        .px(px(14.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .bg(rgba(palette.chrome))
        .border_t_1()
        .border_color(rgba(palette.hairline))
        .font_family(UI_FONT)
        .text_size(px(12.))
        .text_color(rgba(palette.text_secondary))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(14.))
                .child(
                    div()
                        .text_color(rgba(palette.text_primary))
                        .child(format!("Ln {line}, Col {col}")),
                )
                .child(format!("{total_lines} lines"))
                .child(format!("{total_chars} characters"))
                .child(
                    div()
                        .px(px(8.))
                        .py(px(1.))
                        .rounded(px(999.))
                        .bg(rgba(
                            (lang_color & 0xFFFF_FF00) | if palette.is_light { 0x1A } else { 0x22 },
                        ))
                        .border_1()
                        .border_color(rgba((lang_color & 0xFFFF_FF00) | 0x44))
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgba(lang_color))
                        .child(lang.label()),
                )
                .when(is_recording_macro, |el| {
                    el.child(
                        div()
                            .px(px(8.))
                            .py(px(1.))
                            .rounded(px(999.))
                            .bg(rgba(palette.danger_bg))
                            .border_1()
                            .border_color(rgba(palette.danger_border))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                div()
                                    .size(px(6.))
                                    .rounded(px(999.))
                                    .bg(rgba(palette.danger)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgba(palette.danger))
                                    .child("REC"),
                            ),
                    )
                })
                .when(tab.dirty, |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                div()
                                    .size(px(6.5))
                                    .rounded(px(999.))
                                    .bg(rgba(palette.coral)),
                            )
                            .child(div().text_color(rgba(palette.coral)).child("Unsaved")),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .text_color(rgba(palette.text_secondary))
                        .child(format!("{zoom_percent}%")),
                )
                .child(
                    div()
                        .text_color(rgba(palette.text_secondary))
                        .child(encoding),
                )
                .child(
                    div()
                        .p(px(2.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(2.))
                        .rounded(px(999.))
                        .bg(rgba(palette.surface))
                        .border_1()
                        .border_color(rgba(palette.hairline))
                        .child(eol_pill(LineEnding::Lf, "LF", "eol-lf"))
                        .child(eol_pill(LineEnding::Crlf, "CRLF", "eol-crlf")),
                ),
        )
}
