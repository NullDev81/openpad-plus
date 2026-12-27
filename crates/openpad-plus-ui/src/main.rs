mod app;
mod editor_view;
mod palette;
mod status_bar;
mod tabs;

use app::OpenPadPlusApp;
use gpui::*;

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1200.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Blurred,
                titlebar: Some(TitlebarOptions {
                    title: Some("OpenPad+".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| OpenPadPlusApp::new(window, cx)),
        )
        .detach();
    });
}
