//! About Takeaway: a painting band above the name, the version and the art credits. A window
//! rather than the native alert, so it can carry the art.

use gpui::{
    App, Bounds, ClipboardItem, Context, IntoElement, ParentElement, Render, Styled,
    TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions, div, point, prelude::*, px,
    size,
};

use crate::product::art;
use crate::ui::a11y::Accessible;
use crate::ui::theme::{radius, serif_font, system_font, theme};

pub struct About {
    copied: bool,
}

/// Opens About, or brings the open one forward.
pub fn open(cx: &mut App) -> anyhow::Result<WindowHandle<About>> {
    if let Some(open) = cx
        .windows()
        .iter()
        .find_map(|window| window.downcast::<About>())
    {
        open.update(cx, |_, window, _| window.activate_window())?;
        return Ok(open);
    }
    let height = if art::ABOUT.is_some() { 540. } else { 190. };
    let bounds = Bounds::centered(None, size(px(440.), px(height)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            is_resizable: false,
            is_minimizable: false,
            titlebar: Some(TitlebarOptions {
                title: Some(crate::i18n::t_shared("About Takeaway", cx)),
                appears_transparent: cfg!(target_os = "macos"),
                traffic_light_position: Some(point(px(12.), px(16.))),
            }),
            app_id: crate::platform::package::window_app_id(),
            ..Default::default()
        },
        |_, cx| cx.new(|_| About { copied: false }),
    )
}

fn version_details() -> String {
    format!(
        "- App Name: Takeaway\n- App Version: {}\n- SHA:\n  {}",
        crate::platform::package::VERSION,
        env!("TAKEAWAY_GIT_SHA")
    )
}

impl Render for About {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let t = |msgid| crate::i18n::t(msgid, cx);
        let copy = if self.copied { t("Copied") } else { t("Copy") };
        let sha = env!("TAKEAWAY_GIT_SHA");
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .font_family(system_font(cx))
            .when_some(art::ABOUT.as_ref(), |about, art| {
                about.child(
                    div()
                        .w_full()
                        .h(px(200.))
                        .flex_none()
                        .overflow_hidden()
                        .child(art::panel(art)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px_8()
                    // Without a band, clear the window controls.
                    .pt(px(if art::ABOUT.is_some() { 24. } else { 48. }))
                    .pb_6()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                gpui::svg()
                                    .path("product/TakeawayMark.svg")
                                    .size(px(22.))
                                    .text_color(colors.primary),
                            )
                            .child(
                                div()
                                    .font_family(serif_font(cx))
                                    .font_weight(crate::ui::theme::SERIF_WEIGHT)
                                    .text_size(px(28.))
                                    .line_height(px(32.))
                                    .child("Takeaway"),
                            ),
                    )
                    .child(
                        div()
                            .mt_3()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(colors.muted_foreground)
                                    .font_features(crate::ui::theme::tabular_figures())
                                    .child(format!(
                                        "{} {} · {}",
                                        t("Version"),
                                        crate::platform::package::VERSION,
                                        &sha[..sha.len().min(7)]
                                    )),
                            )
                            .child(
                                div()
                                    .id("about-copy")
                                    .a11y_button(copy)
                                    .h(px(28.))
                                    .px_3()
                                    .flex()
                                    .items_center()
                                    .rounded(radius::CONTROL)
                                    .border_1()
                                    .border_color(colors.border)
                                    .text_sm()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors.accent))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            version_details(),
                                        ));
                                        this.copied = true;
                                        cx.notify();
                                    }))
                                    .child(copy),
                            ),
                    )
                    .when(art::credits().next().is_some(), |about| {
                        about.child(
                            div()
                                .mt_auto()
                                .pt_4()
                                .border_t_1()
                                .border_color(colors.border)
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(crate::ui::theme::MEDIUM)
                                        .child(t("Art")),
                                )
                                .children(art::credits().map(|credit| {
                                    div()
                                        .text_xs()
                                        .line_height(px(16.))
                                        .text_color(colors.muted_foreground)
                                        .child(credit)
                                })),
                        )
                    }),
            )
    }
}
