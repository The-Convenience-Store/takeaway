//! Each kind of window, and the options it opens with.

use desktop_runtime::{Result, ServiceError, SessionId};
use gpui::{
    App, Bounds, Pixels, Size, TitlebarOptions, WindowBounds, WindowDecorations, WindowKind,
    WindowOptions, point, px, size,
};

use super::Frame;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WindowIdentity {
    Main,
    Note(SessionId),
    Composer,
    FloatingBar,
}

/// A new window's size on a screen with `screen` free. Off the Mac the system adds the resize
/// border around the size it is given, so a full-height window would start above the screen.
fn inside(wanted: Size<Pixels>, screen: Option<Size<Pixels>>) -> Size<Pixels> {
    const MARGIN: f32 = 8.;
    match screen {
        Some(screen) if !cfg!(target_os = "macos") => {
            wanted.min(&screen.map(|length| length - px(2. * MARGIN)))
        }
        _ => wanted,
    }
}

impl WindowIdentity {
    pub fn label(&self) -> String {
        match self {
            Self::Main => "main".into(),
            Self::Note(id) => format!("note-{}", id.0),
            Self::Composer => "composer".into(),
            Self::FloatingBar => "floating-bar".into(),
        }
    }

    pub fn options(&self, restored_logical: Option<Frame>, cx: &App) -> Result<WindowOptions> {
        let (width, height, minimum, kind) = match self {
            Self::Main => (1080.0, 720.0, crate::zoom::MAIN_MIN, WindowKind::Normal),
            Self::Note(_) => (720.0, 820.0, crate::zoom::NOTE_MIN, WindowKind::Normal),
            Self::Composer => (640.0, 180.0, (400.0, 120.0), WindowKind::Floating),
            Self::FloatingBar => (320.0, 64.0, (280.0, 64.0), WindowKind::PopUp),
        };
        let bounds = match restored_logical {
            Some(frame) if frame.valid() => frame.bounds(),
            Some(_) => return Err(ServiceError::Failed("Invalid window bounds".into())),
            None => {
                let wanted = size(px(width), px(height));
                let screen = cx.primary_display().map(|display| display.visible_bounds());
                Bounds::centered(None, inside(wanted, screen.map(|area| area.size)), cx)
            }
        };
        // Off the Mac these draw their own window buttons, so the system's title bar is hidden.
        let draws_buttons =
            matches!(self, Self::Main | Self::Note(_)) && !cfg!(target_os = "macos");
        Ok(WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(minimum.0), px(minimum.1))),
            window_decorations: (draws_buttons || matches!(self, Self::Main))
                .then_some(WindowDecorations::Client),
            kind,
            focus: !matches!(self, Self::FloatingBar),
            is_resizable: !matches!(self, Self::FloatingBar),
            is_minimizable: matches!(self, Self::Main | Self::Note(_)),
            titlebar: Some(TitlebarOptions {
                // The taskbar, Alt+Tab and screen readers read it. A note window sets its own.
                title: draws_buttons.then(|| "Takeaway".into()),
                appears_transparent: draws_buttons || cfg!(target_os = "macos"),
                // Centred on the top bar's middle line (`zoom::TOP_BAR`).
                traffic_light_position: matches!(self, Self::Main | Self::Note(_))
                    .then(|| point(px(12.), px(27.))),
            }),
            app_id: crate::platform::package::window_app_id(),
            ..Default::default()
        })
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;

    #[gpui::test]
    fn windows_have_a_name_one_title_bar_and_fit_a_small_screen(cx: &mut gpui::TestAppContext) {
        for identity in [
            WindowIdentity::Main,
            WindowIdentity::Note(SessionId("note".into())),
        ] {
            let titlebar = cx
                .update(|cx| identity.options(None, cx))
                .unwrap()
                .titlebar
                .unwrap();
            assert_eq!(titlebar.title.as_deref(), Some("Takeaway"));
            assert!(titlebar.appears_transparent);
        }
        // 1920 x 1080 at 125%, less the taskbar.
        let screen = size(px(1536.), px(816.));
        let note = inside(size(px(720.), px(820.)), Some(screen));
        assert_eq!(note.width, px(720.));
        assert!(note.height < screen.height);
    }
}
