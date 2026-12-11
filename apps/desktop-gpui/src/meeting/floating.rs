//! The floating meeting bar: the compact macOS panel shown while a meeting records.
//! It renders inside its own transparent window sized by [`container_size`].

use std::{cell::RefCell, rc::Rc};

use gpui::{
    Context, DispatchPhase, Entity, EventEmitter, FontWeight, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Render, Size, Subscription, Window, canvas, div, point,
    prelude::*, px, size, svg,
};

use super::live::LiveState;
use super::widgets::dancing_bars;
use crate::ui::{
    a11y::Accessible,
    theme::{Theme, radius, theme},
};

pub const INSET: f32 = 4.;
pub const COMPACT_HEIGHT: f32 = 38.;
pub(crate) const STOP_WIDTH: f32 = 62.;
const SOLO_STOP_WIDTH: f32 = 68.;
pub(crate) const ICON_SIZE: f32 = 30.;
const HORIZONTAL_PADDING: f32 = 4.;
const EXPANDED_WIDTH: f32 = 360.;
const EXPANDED_HEIGHT: f32 = 430.;
pub(crate) const EXPANDED_PADDING: f32 = 12.;
const HANDLE_TOP_PADDING: f32 = 7.;
const HANDLE_HEIGHT: f32 = 12.;
pub const HANDLE_RESERVED: f32 = HANDLE_TOP_PADDING + HANDLE_HEIGHT + 2.;
/// Movements past 4px drag the panel and
/// suppress the release click on buttons underneath.
const DRAG_CLICK_THRESHOLD: f32 = 4.;

/// Tracks whole-bar dragging across buttons and content areas.
#[derive(Default)]
pub(crate) struct FloatingDrag {
    press: Option<DragPress>,
    next_press_id: u64,
    suppress_click: bool,
    #[cfg(test)]
    test_anchor: Option<crate::platform::windows::FloatingDragAnchor>,
    #[cfg(test)]
    moved_origins: Vec<(f64, f64)>,
}

struct DragPress {
    id: u64,
    start: gpui::Point<gpui::Pixels>,
    anchor: Option<crate::platform::windows::FloatingDragAnchor>,
    dragging: bool,
    _poll: Option<gpui::Task<()>>,
}

impl FloatingDrag {
    fn begin(
        drag: &Rc<RefCell<Self>>,
        position: gpui::Point<gpui::Pixels>,
        window: &Window,
        cx: &gpui::App,
    ) {
        let anchor = {
            #[cfg(test)]
            {
                drag.borrow()
                    .test_anchor
                    .or_else(|| crate::platform::windows::floating_drag_anchor(window))
            }
            #[cfg(not(test))]
            {
                crate::platform::windows::floating_drag_anchor(window)
            }
        };
        let threshold_px =
            f64::from(DRAG_CLICK_THRESHOLD) * f64::from(window.scale_factor()).max(1.0);
        let id = {
            let mut this = drag.borrow_mut();
            this.suppress_click = false;
            this.next_press_id = this.next_press_id.wrapping_add(1);
            let id = this.next_press_id;
            this.press = Some(DragPress {
                id,
                start: position,
                anchor,
                dragging: false,
                _poll: None,
            });
            id
        };
        if anchor.is_some() {
            let weak = Rc::downgrade(drag);
            let poll = crate::platform::windows::start_floating_drag_poll(window, cx, move |ptr| {
                let Some(drag) = weak.upgrade() else {
                    return crate::platform::windows::FloatingDragPoll::Stop;
                };
                drag.borrow_mut().poll_pointer(id, ptr, threshold_px)
            });
            if let Some(press) = drag.borrow_mut().press.as_mut()
                && press.id == id
            {
                press._poll = poll;
            }
        }
    }

    fn poll_pointer(
        &mut self,
        press_id: u64,
        pointer: Option<(f64, f64)>,
        threshold_px: f64,
    ) -> crate::platform::windows::FloatingDragPoll {
        let Some(press) = self.press.as_mut() else {
            return crate::platform::windows::FloatingDragPoll::Stop;
        };
        if press.id != press_id {
            return crate::platform::windows::FloatingDragPoll::Stop;
        }
        let Some((pointer_x, pointer_y)) = pointer else {
            self.finish();
            return crate::platform::windows::FloatingDragPoll::Stop;
        };
        let Some(anchor) = press.anchor else {
            return crate::platform::windows::FloatingDragPoll::Stop;
        };
        if !press.dragging {
            let (start_x, start_y) = anchor.pointer();
            if (pointer_x - start_x).hypot(pointer_y - start_y) < threshold_px {
                return crate::platform::windows::FloatingDragPoll::Wait;
            }
            press.dragging = true;
            self.suppress_click = true;
        }
        let (x, y) = anchor.next_origin(pointer_x, pointer_y);
        #[cfg(test)]
        self.moved_origins.push((x, y));
        crate::platform::windows::FloatingDragPoll::Move(x.round() as i32, y.round() as i32)
    }

    fn update(&mut self, event: &MouseMoveEvent, window: &Window, cx: &gpui::App) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.finish();
            return;
        }
        let Some(press) = self.press.as_mut() else {
            return;
        };
        let was_dragging = press.dragging;
        if !was_dragging {
            let dx = f32::from(event.position.x - press.start.x);
            let dy = f32::from(event.position.y - press.start.y);
            if dx.hypot(dy) < DRAG_CLICK_THRESHOLD {
                return;
            }
            press.dragging = true;
            self.suppress_click = true;
        }
        if let Some(anchor) = press.anchor {
            #[cfg(test)]
            if self.test_anchor.is_some() {
                let (start_x, start_y) = anchor.pointer();
                let dx = f64::from(f32::from(event.position.x - press.start.x));
                let dy = f64::from(f32::from(event.position.y - press.start.y));
                self.moved_origins
                    .push(anchor.next_origin(start_x + dx, start_y + dy));
                return;
            }
            if !crate::platform::windows::move_floating_panel(window, anchor, cx) && !was_dragging {
                #[cfg(not(test))]
                window.start_window_move();
            }
        } else if !was_dragging {
            #[cfg(not(test))]
            window.start_window_move();
        }
    }

    fn finish(&mut self) {
        if let Some(press) = self.press.take()
            && press.dragging
        {
            self.suppress_click = true;
        }
    }

    fn clear_suppressed_click(&mut self) {
        self.suppress_click = false;
    }

    pub(crate) fn suppressing_click(&self) -> bool {
        self.suppress_click
    }
}

/// Registers window-wide capture/bubble mouse listeners so dragging anywhere on a floating bar
/// (including over buttons and expanded content) moves the panel without triggering clicks.
/// Must be mounted as the first child of the bar's root so its `Bubble` mouse-up runs after child
/// `on_click` handlers and clears click suppression cleanly.
pub(crate) fn floating_drag_canvas(drag: Rc<RefCell<FloatingDrag>>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let down = drag.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                    FloatingDrag::begin(&down, event.position, window, cx);
                }
            });
            let moved = drag.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    moved.borrow_mut().update(event, window, cx);
                }
            });
            let up = drag.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, _| {
                if event.button != MouseButton::Left {
                    return;
                }
                match phase {
                    DispatchPhase::Capture => up.borrow_mut().finish(),
                    DispatchPhase::Bubble => up.borrow_mut().clear_suppressed_click(),
                }
            });
        },
    )
    .absolute()
    .size_0()
}

pub enum FloatingEvent {
    Stop,
}

pub(crate) fn controls_width(shows_expand: bool) -> f32 {
    if shows_expand {
        STOP_WIDTH + ICON_SIZE
    } else {
        SOLO_STOP_WIDTH
    }
}

/// The panel's window size, the bar plus its inset and hover-handle reserve.
pub fn container_size(expanded: bool, shows_expand: bool) -> Size<gpui::Pixels> {
    let (width, height) = if expanded {
        (EXPANDED_WIDTH, EXPANDED_HEIGHT)
    } else {
        (
            controls_width(shows_expand) + HORIZONTAL_PADDING * 2.,
            COMPACT_HEIGHT,
        )
    };
    size(
        px(width + INSET * 2.),
        px(height + HANDLE_RESERVED + INSET * 2.),
    )
}

pub struct FloatingBar {
    live: Entity<LiveState>,
    hovered: bool,
    stop_hovered: bool,
    drag: Rc<RefCell<FloatingDrag>>,
    _observe: Subscription,
    _locale_observe: Subscription,
}

impl EventEmitter<FloatingEvent> for FloatingBar {}

impl FloatingBar {
    pub fn new(live: Entity<LiveState>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&live, |_, _, cx| cx.notify());
        let locale_observe = cx.observe_global::<crate::i18n::LocaleState>(|_, cx| cx.notify());
        Self {
            live,
            hovered: false,
            stop_hovered: false,
            drag: Rc::new(RefCell::new(FloatingDrag::default())),
            _observe: observe,
            _locale_observe: locale_observe,
        }
    }
}

pub(crate) struct Palette {
    pub content: Hsla,
    pub surface: Hsla,
    pub envelope: Hsla,
    pub control: Hsla,
    pub outer: Hsla,
    pub inner: Hsla,
    pub dots: Hsla,
    pub chip: Hsla,
    pub chip_stroke: Hsla,
}

/// The bar's colors, shared with the dictation panel.
pub(crate) fn palette_with(colors: Theme, dark: bool) -> Palette {
    let content = colors.foreground;
    // Painted only where there is no native glass: a paper sheet with hairlines, as the kit's one
    // floating card.
    let surface = colors.background;
    let pick = |dark_value: f32, light_value: f32| if dark { dark_value } else { light_value };
    Palette {
        content,
        // Nearly opaque, so the words stay readable over whatever is behind the bar.
        surface: surface.opacity(0.96),
        envelope: surface.opacity(0.98),
        control: content.opacity(pick(0.10, 0.07)),
        outer: colors.app_floating_border,
        inner: colors.border.opacity(0.5),
        dots: content.opacity(pick(0.48, 0.36)),
        chip: colors.card,
        chip_stroke: colors.border,
    }
}

pub(crate) fn icon(path: &'static str, size: f32, color: Hsla) -> gpui::Svg {
    svg()
        .path(path)
        .size(px(size))
        .flex_shrink_0()
        .text_color(color)
}

pub(crate) fn hover_handle(color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            const DOT: f32 = 1.6;
            let mut y = DOT / 2.;
            while y <= HANDLE_HEIGHT {
                let mut x = DOT / 2.;
                while px(x) <= bounds.size.width {
                    window.paint_quad(radius::pill_fill(
                        gpui::Bounds::new(
                            point(
                                bounds.left() + px(x - DOT / 2.),
                                bounds.top() + px(y - DOT / 2.),
                            ),
                            size(px(DOT), px(DOT)),
                        ),
                        color,
                    ));
                    x += 5.;
                }
                y += 7.;
            }
        },
    )
    .absolute()
    .top(px(HANDLE_TOP_PADDING))
    .left(px(8.))
    .right(px(8.))
    .h(px(HANDLE_HEIGHT))
}

impl Render for FloatingBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_locale = crate::i18n::current_locale(cx);
        let Some(live) = self.live.read(cx).current().cloned() else {
            crate::platform::windows::sync_floating_glass_backdrop(
                window,
                None,
                crate::zoom::factor(cx),
            );
            return crate::i18n::locale_scope(
                "floating-bar-locale-root",
                active_locale,
                div().id("floating-bar").size_full(),
            );
        };
        let colors = theme(window);
        let dark = crate::ui::theme::is_dark(window);
        let palette = palette_with(colors, dark);
        let container = container_size(false, false);
        // The bar owns its window's size.
        if window.viewport_size() != container {
            window.defer(cx, move |window, _| window.resize(container));
        }
        let width = container.width - px(INSET * 2.);
        let body = container.height - px(INSET * 2. + HANDLE_RESERVED);
        let handle = self.hovered;
        let error = live.warning.is_some();
        let accent = colors.destructive;
        let stop_listening = crate::i18n::t_resolved("Stop listening", cx);
        let stop_text = crate::i18n::t("Stop", cx);
        let stop = div()
            .id("floating-stop")
            .debug_selector(|| "floating-stop".into())
            .a11y_button(stop_listening.text)
            .a11y_language(stop_listening.locale)
            .w(px(SOLO_STOP_WIDTH))
            .h(px(ICON_SIZE))
            .rounded(radius::CONTROL)
            .flex()
            .items_center()
            .justify_center()
            .bg(if self.stop_hovered {
                accent.opacity(0.18)
            } else {
                palette.control
            })
            .cursor_pointer()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.stop_hovered = *hovered;
                cx.notify();
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                if this.drag.borrow().suppressing_click() {
                    return;
                }
                cx.emit(FloatingEvent::Stop);
            }))
            .map(|stop| {
                if self.stop_hovered {
                    stop.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_color(accent)
                            .child(div().size(px(9.)).rounded(radius::XS).bg(accent))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(stop_text),
                            ),
                    )
                } else if error {
                    stop.child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(1.5))
                            .child(
                                div()
                                    .w(px(3.2))
                                    .h(px(8.))
                                    .rounded(radius::CONTROL)
                                    .bg(accent),
                            )
                            .child(div().size(px(3.2)).rounded(radius::CONTROL).bg(accent)),
                    )
                } else {
                    stop.child(dancing_bars("floating-bars", live.amplitude, accent))
                }
            });
        let controls = div()
            .absolute()
            .left((width - px(controls_width(false))) / 2.)
            .top(body - px(COMPACT_HEIGHT))
            .w(px(controls_width(false)))
            .h(px(COMPACT_HEIGHT))
            .flex()
            .items_center()
            .child(stop);
        let bar_height = body + if handle { px(HANDLE_RESERVED) } else { px(0.) };
        let bar_radius = if handle {
            radius::XL
        } else {
            px(COMPACT_HEIGHT / 2.)
        };
        let native_glass = crate::platform::windows::sync_floating_glass_backdrop(
            window,
            Some(crate::platform::windows::FloatingGlassBackdrop {
                x: INSET,
                y: INSET,
                width: f32::from(width),
                height: f32::from(bar_height),
                corner_radius: f32::from(bar_radius),
                dark,
                tinted: false,
                interactive: true,
            }),
            crate::zoom::factor(cx),
        );
        let meeting_label = crate::i18n::t_resolved("Meeting", cx);
        crate::i18n::locale_scope(
            "floating-bar-locale-root",
            active_locale,
            div()
                .id("floating-bar")
                .a11y_group(gpui::Role::Toolbar, meeting_label.text)
                .a11y_language(meeting_label.locale)
                .size_full()
                .relative()
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.hovered = *hovered;
                    cx.notify();
                }))
                .child(floating_drag_canvas(self.drag.clone()))
                .child(
                    div()
                        .absolute()
                        .left(px(INSET))
                        .bottom(px(INSET))
                        .w(width)
                        .h(bar_height)
                        .overflow_hidden()
                        .rounded(bar_radius)
                        .when(!native_glass, |bar| {
                            bar.bg(if handle {
                                palette.envelope
                            } else {
                                palette.surface
                            })
                            .border(px(0.5))
                            .border_color(palette.outer)
                            .child(
                                div()
                                    .absolute()
                                    .top(px(1.))
                                    .left(px(1.))
                                    .right(px(1.))
                                    .bottom(px(1.))
                                    .rounded(bar_radius - px(1.))
                                    .border(px(0.5))
                                    .border_color(palette.inner),
                            )
                        })
                        .when(handle, |bar| bar.child(hover_handle(palette.dots)))
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .bottom_0()
                                .w(width)
                                .h(body)
                                .child(controls),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::live::LiveMeeting;
    use super::*;
    use desktop_runtime::SessionId;
    use std::sync::Arc;

    #[test]
    fn bar_sizes_follow_the_layout() {
        assert_eq!(container_size(false, true), size(px(108.), px(67.)));
        assert_eq!(container_size(false, false), size(px(84.), px(67.)));
        assert_eq!(container_size(true, true), size(px(368.), px(459.)));
    }

    #[test]
    fn floating_bar_keeps_english_language_and_controls_across_locale_switches() {
        use gpui::{Role, accesskit::TextDirection};

        let window = crate::ui::a11y::TestA11yWindow::open(
            container_size(false, false),
            |cx| cx.set_global(crate::i18n::LocaleState::default()),
            |_, cx| {
                let live = LiveState::install(cx);
                let meeting = LiveMeeting::new(
                    SessionId("live-1".into()),
                    super::super::live::SessionMode::Active,
                );
                live.update(cx, |state, cx| state.set(Some(meeting), cx));
                FloatingBar::new(live, cx)
            },
        );

        let assert_locale = |expected_locale: &str, expected_dir: TextDirection| {
            let tree = window.draw_tree();
            let scope = tree.root().items(Role::GenericContainer)[0];
            assert_eq!(scope.raw().language(), Some(expected_locale));
            assert_eq!(scope.raw().text_direction(), Some(expected_dir));

            let meeting = crate::i18n::t_resolved_for(expected_locale, "Meeting");
            let toolbar = tree.find(Role::Toolbar, meeting.text);
            assert_eq!(toolbar.effective_language(), Some(meeting.locale));
            assert_eq!(
                toolbar.effective_text_direction(),
                Some(if crate::i18n::is_rtl(meeting.locale) {
                    TextDirection::RightToLeft
                } else {
                    TextDirection::LeftToRight
                })
            );

            let stop_listening = crate::i18n::t_resolved_for(expected_locale, "Stop listening");
            let stop = tree.find(Role::Button, stop_listening.text);
            assert_eq!(stop.effective_language(), Some(stop_listening.locale));
        };

        assert_locale("en", TextDirection::LeftToRight);

        // Other locales resolve to English, so the bar stays left to right.
        for locale in ["ko", "es", "ar"] {
            window.app.update(|cx| {
                cx.set_global(crate::i18n::LocaleState::new(locale));
            });
            window.platform.dispatcher.run_until_parked();
            assert_locale("en", TextDirection::LeftToRight);
        }
    }

    #[gpui::test]
    fn dragging_anywhere_on_floating_bar_moves_panel_and_suppresses_button_clicks(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(crate::ui::theme::UiFonts::init);
        cx.update(|cx| cx.set_global(crate::i18n::LocaleState::default()));
        let (bar, cx) = cx.add_window_view(|_, cx| {
            let live = LiveState::install(cx);
            let meeting = LiveMeeting::new(
                SessionId("live-drag".into()),
                super::super::live::SessionMode::Active,
            );
            live.update(cx, |state, cx| state.set(Some(meeting), cx));
            FloatingBar::new(live, cx)
        });
        let stops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stops_counter = stops.clone();
        let _sub = cx.update(|_, cx| {
            cx.subscribe(&bar, move |_, FloatingEvent::Stop, _| {
                stops_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })
        });
        cx.simulate_resize(container_size(false, false));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();

        let stop_bounds = cx.debug_bounds("floating-stop").expect("stop bounds");
        bar.read_with(cx, |bar, _| {
            bar.drag.borrow_mut().test_anchor = Some(
                crate::platform::windows::FloatingDragAnchor::new(500., 300., 450., 280.),
            );
        });
        let moved_origins = |cx: &mut gpui::VisualTestContext| {
            bar.read_with(cx, |bar, _| bar.drag.borrow().moved_origins.clone())
        };

        // Dragging from the Stop button moves the panel to the expected origins and suppresses Stop.
        let start = stop_bounds.center();
        let dragged = point(start.x + px(20.), start.y + px(10.));
        cx.simulate_mouse_down(start, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(dragged, Some(MouseButton::Left), gpui::Modifiers::none());
        cx.simulate_mouse_move(start, Some(MouseButton::Left), gpui::Modifiers::none());
        cx.simulate_mouse_up(start, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(moved_origins(cx), vec![(470., 290.), (450., 280.)]);
        assert_eq!(stops.load(std::sync::atomic::Ordering::SeqCst), 0);

        // A normal click on Stop (< 4px movement) still stops listening.
        cx.simulate_click(start, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(stops.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn pointer_poll_continues_drag_past_panel_bounds_and_finishes_on_release() {
        use crate::platform::windows::{FloatingDragAnchor, FloatingDragPoll};

        let mut drag = FloatingDrag {
            press: Some(DragPress {
                id: 7,
                start: point(px(10.), px(10.)),
                anchor: Some(FloatingDragAnchor::new(500., 300., 450., 280.)),
                dragging: false,
                _poll: None,
            }),
            next_press_id: 7,
            suppress_click: false,
            test_anchor: None,
            moved_origins: Vec::new(),
        };

        // Small jitter below threshold keeps waiting and does not suppress clicks.
        assert_eq!(
            drag.poll_pointer(7, Some((502., 301.)), 4.0),
            FloatingDragPoll::Wait
        );
        assert!(!drag.suppressing_click());

        // Stale poll IDs from an earlier press stop without disturbing the active press.
        assert_eq!(
            drag.poll_pointer(6, Some((560., 320.)), 4.0),
            FloatingDragPoll::Stop
        );
        assert!(!drag.suppressing_click());

        // Moving past the threshold outside the panel drives native repositioning.
        assert_eq!(
            drag.poll_pointer(7, Some((560., 255.)), 4.0),
            FloatingDragPoll::Move(510, 235)
        );
        assert!(drag.suppressing_click());

        // Releasing the button finishes the press while keeping click suppression for mouse-up.
        assert_eq!(drag.poll_pointer(7, None, 4.0), FloatingDragPoll::Stop);
        assert!(drag.suppressing_click());
        drag.clear_suppressed_click();
        assert!(!drag.suppressing_click());
    }
}
