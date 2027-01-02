use gpui::{
    AnyElement, App, Context, FocusHandle, KeyDownEvent, Keystroke, MouseButton, Pixels, Window,
    WindowControlArea, anchored, deferred, div, point, prelude::*, px, svg,
};

use super::ApplicationView;
use crate::{
    ui::{
        a11y::Accessible,
        theme::{radius, system_font, theme},
    },
    workspace::navigation::Route,
};

#[derive(Default)]
pub(super) struct Chrome {
    open: bool,
    /// The menu whose entries show beside the list.
    menu: Option<usize>,
    /// The highlighted entry of that menu. None while the highlight is still in the list.
    item: Option<usize>,
    return_focus: Option<FocusHandle>,
}

const MENU_BUTTON_LEFT: Pixels = px(12.);
const MENU_LIST_WIDTH: Pixels = px(152.);
const MENU_WIDTH: Pixels = px(224.);
const MENU_ROW: Pixels = px(32.);

#[derive(Clone, Copy)]
enum Command {
    NewNote,
    Settings(&'static str),
    Close,
    Quit,
    Edit(&'static str),
    Zoom(crate::zoom::Step),
    Sidebar,
    Fullscreen,
    Link(&'static str),
    EmailSupport,
    WhatsNew,
    CheckForUpdates,
    About,
}

struct Entry {
    label: &'static str,
    shortcut: &'static str,
    command: Command,
}

const MENUS: [(&str, &[Option<Entry>]); 4] = [
    (
        "File",
        &[
            Some(Entry {
                label: "New note",
                shortcut: "Ctrl+N",
                command: Command::NewNote,
            }),
            Some(Entry {
                label: "Settings",
                shortcut: "Ctrl+,",
                command: Command::Settings("app"),
            }),
            None,
            Some(Entry {
                label: "Close",
                shortcut: "Alt+F4",
                command: Command::Close,
            }),
            Some(Entry {
                label: "Quit",
                shortcut: "Ctrl+Q",
                command: Command::Quit,
            }),
        ],
    ),
    (
        "Edit",
        &[
            Some(Entry {
                label: "Undo",
                shortcut: "Ctrl+Z",
                command: Command::Edit("ctrl-z"),
            }),
            Some(Entry {
                label: "Redo",
                shortcut: "Ctrl+Y",
                command: Command::Edit("ctrl-y"),
            }),
            None,
            Some(Entry {
                label: "Cut",
                shortcut: "Ctrl+X",
                command: Command::Edit("ctrl-x"),
            }),
            Some(Entry {
                label: "Copy",
                shortcut: "Ctrl+C",
                command: Command::Edit("ctrl-c"),
            }),
            Some(Entry {
                label: "Paste",
                shortcut: "Ctrl+V",
                command: Command::Edit("ctrl-v"),
            }),
            Some(Entry {
                label: "Select all",
                shortcut: "Ctrl+A",
                command: Command::Edit("ctrl-a"),
            }),
        ],
    ),
    (
        "View",
        &[
            Some(Entry {
                label: "Actual Size",
                shortcut: "Ctrl+0",
                command: Command::Zoom(crate::zoom::Step::Reset),
            }),
            Some(Entry {
                label: "Zoom In",
                shortcut: "Ctrl++",
                command: Command::Zoom(crate::zoom::Step::In),
            }),
            Some(Entry {
                label: "Zoom Out",
                shortcut: "Ctrl+-",
                command: Command::Zoom(crate::zoom::Step::Out),
            }),
            None,
            Some(Entry {
                label: "Hide sidebar",
                shortcut: "Ctrl+\\",
                command: Command::Sidebar,
            }),
            Some(Entry {
                label: "Full screen",
                shortcut: "F11",
                command: Command::Fullscreen,
            }),
        ],
    ),
    (
        "Help",
        &[
            Some(Entry {
                label: "Documentation",
                shortcut: "",
                command: Command::Link(crate::platform::package::DOCS_URL),
            }),
            Some(Entry {
                label: "What's new",
                shortcut: "",
                command: Command::WhatsNew,
            }),
            None,
            Some(Entry {
                label: "Report a problem",
                shortcut: "",
                command: Command::Settings("privacy"),
            }),
            Some(Entry {
                label: "Email support",
                shortcut: "",
                command: Command::EmailSupport,
            }),
            Some(Entry {
                label: "Suggest a feature",
                shortcut: "",
                command: Command::Link("https://github.com/The-Convenience-Store/takeaway/issues"),
            }),
            None,
            Some(Entry {
                label: "Check for Updates",
                shortcut: "",
                command: Command::CheckForUpdates,
            }),
            Some(Entry {
                label: "About Takeaway",
                shortcut: "",
                command: Command::About,
            }),
        ],
    ),
];

impl ApplicationView {
    fn open_menu(
        &mut self,
        menu: Option<usize>,
        item: Option<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing || self.writers_paused {
            return;
        }
        if !self.chrome.open {
            self.chrome.return_focus = window.focused(cx);
        }
        self.chrome.open = true;
        self.chrome.menu = menu;
        self.chrome.item = item;
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chrome.open = false;
        self.chrome.menu = None;
        self.chrome.item = None;
        if let Some(focus) = self.chrome.return_focus.take() {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn menu_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        if self.closing || self.writers_paused {
            return;
        }
        match command {
            Command::NewNote => self.new_note(cx),
            Command::Settings(page) => self.leave_product(Route::settings(page), cx),
            Command::Close => self.close_main(window, cx),
            Command::Quit => self.quit_now(window, cx),
            Command::Edit(key) => window.defer(cx, move |window, cx| {
                window.dispatch_keystroke(Keystroke::parse(key).expect("menu shortcut"), cx);
            }),
            Command::Zoom(step) => crate::zoom::apply(step, cx),
            Command::Sidebar => self
                .workspace
                .update(cx, |view, cx| view.toggle_sidebar(cx)),
            Command::Fullscreen => window.toggle_fullscreen(),
            Command::Link(url) => cx.open_url(url),
            Command::EmailSupport => cx.open_url(&crate::telemetry::support_mailto("")),
            Command::WhatsNew => super::release_notes::open_changelog_route(self, cx),
            Command::CheckForUpdates => self.check_for_updates(cx),
            Command::About => self.show_about(cx),
        }
    }

    pub(super) fn chrome_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.has_window_chrome() {
            return false;
        }
        let key = &event.keystroke;
        if key.key == "f11" {
            window.toggle_fullscreen();
            return true;
        }
        if key.modifiers.alt && key.key == "f4" {
            self.close_main(window, cx);
            return true;
        }
        if key.modifiers.alt
            && let Some(index) = ["f", "e", "v", "h"]
                .iter()
                .position(|letter| *letter == key.key)
        {
            self.open_menu(Some(index), Some(0), window, cx);
            return true;
        }
        if !self.chrome.open {
            return false;
        }
        if key.modifiers.control || key.modifiers.platform {
            self.close_menu(window, cx);
            return false;
        }
        let (menu, item) = (self.chrome.menu, self.chrome.item);
        let next = |from: Option<usize>, len: usize| match (from, key.key.as_str()) {
            (Some(from), "down") => (from + 1) % len,
            (Some(from), _) => (from + len - 1) % len,
            (None, "down") => 0,
            (None, _) => len - 1,
        };
        match (key.key.as_str(), menu, item) {
            ("escape" | "tab", ..) => self.close_menu(window, cx),
            ("up" | "down", Some(menu), Some(item)) => {
                let entries = MENUS[menu].1;
                let mut item = next(Some(item), entries.len());
                while entries[item].is_none() {
                    item = next(Some(item), entries.len());
                }
                self.open_menu(Some(menu), Some(item), window, cx);
            }
            ("up" | "down", menu, _) => {
                self.open_menu(Some(next(menu, MENUS.len())), None, window, cx)
            }
            ("left", Some(_), Some(_)) => self.open_menu(menu, None, window, cx),
            ("right" | "enter" | "space", Some(_), None) => {
                self.open_menu(menu, Some(0), window, cx)
            }
            ("enter" | "space", Some(menu), Some(item)) => {
                if let Some(entry) = &MENUS[menu].1[item] {
                    self.menu_command(entry.command, window, cx);
                }
            }
            _ => {}
        }
        true
    }

    /// The menu and window buttons, drawn over every screen's own top bar.
    pub(super) fn title_bar(&self, window: &Window, cx: &Context<Self>) -> [AnyElement; 3] {
        [
            // Above the controls of every top bar, where nothing else can be pressed.
            drag_strip(crate::zoom::window_controls_top(cx)),
            self.menu_button(window, cx),
            self.window_buttons(window, cx),
        ]
    }

    /// A startup or lock screen, which takes the whole window, with the window buttons over it.
    pub(super) fn gate_with_chrome(
        &self,
        gate: gpui::Div,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        if !self.has_window_chrome() {
            return gate.into_any_element();
        }
        div()
            .size_full()
            .relative()
            .child(gate)
            .child(drag_strip(crate::zoom::top_bar_height(cx)))
            .child(self.window_buttons(window, cx))
            .into_any_element()
    }

    fn menu_button(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let colors = theme(window);
        let label = crate::i18n::t_resolved("Menu", cx);
        let line = || div().w(px(14.)).h(px(1.)).bg(colors.muted_foreground);
        div()
            .id("application-menu")
            .debug_selector(|| "application-menu".into())
            .a11y_button(label.text)
            .a11y_language(label.locale)
            .aria_expanded(self.chrome.open)
            .absolute()
            .top(crate::zoom::window_controls_top(cx))
            .left(MENU_BUTTON_LEFT)
            .size(px(28.))
            .rounded(radius::CONTROL)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .cursor_pointer()
            .occlude()
            .when(self.chrome.open, |view| view.bg(colors.accent))
            .hover(|style| style.bg(colors.accent))
            // Keeps the editor's focus, so Cut, Copy and Paste still reach it.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(|this, _, window, cx| {
                if this.chrome.open {
                    this.close_menu(window, cx);
                } else {
                    this.open_menu(None, None, window, cx);
                }
            }))
            .children([line(), line(), line()])
            .into_any_element()
    }

    fn window_buttons(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let app = cx.weak_entity();
        window_buttons(
            move |window, cx| {
                let _ = app.update(cx, |app, cx| app.close_main(window, cx));
            },
            window,
            cx,
        )
    }

    pub(super) fn title_menu(&self, window: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.chrome.open {
            return None;
        }
        let top = crate::zoom::window_controls_top(cx) + MENU_ROW;
        let list = point(MENU_BUTTON_LEFT, top);
        Some(
            deferred(
                div()
                    .id("application-menu-backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.close_menu(window, cx);
                        }),
                    )
                    .child(popup(list, self.menu_list(window, cx)))
                    .when_some(self.chrome.menu, |view, menu| {
                        let beside = point(
                            MENU_BUTTON_LEFT + MENU_LIST_WIDTH + px(3.),
                            top + MENU_ROW * menu as f32,
                        );
                        view.child(popup(beside, self.menu_entries(menu, window, cx)))
                    }),
            )
            .into_any_element(),
        )
    }

    fn menu_list(&self, window: &Window, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let colors = theme(window);
        let title = crate::i18n::t_resolved("Menu", cx);
        panel("application-menu-list", window, cx)
            .a11y_group(gpui::Role::Menu, title.text)
            .a11y_language(title.locale)
            .w(MENU_LIST_WIDTH)
            .children(MENUS.iter().enumerate().map(|(index, (label, _))| {
                let label = crate::i18n::t_resolved(label, cx);
                row(("application-menu", index))
                    .a11y_menu_item(label.text)
                    .a11y_language(label.locale)
                    .aria_expanded(self.chrome.menu == Some(index))
                    .when(self.chrome.menu == Some(index), |view| {
                        view.bg(colors.accent)
                    })
                    .on_hover(cx.listener(move |this, hovered, window, cx| {
                        if *hovered {
                            this.open_menu(Some(index), None, window, cx);
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_menu(Some(index), None, window, cx);
                    }))
                    .child(label.text)
                    .child(
                        svg()
                            .path("workspace/ArrowRight01Icon.svg")
                            .size(px(14.))
                            .text_color(colors.foreground),
                    )
            }))
    }

    fn menu_entries(
        &self,
        menu: usize,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let colors = theme(window);
        let title = crate::i18n::t_resolved(MENUS[menu].0, cx);
        let update = self.update_menu();
        panel("application-menu-popup", window, cx)
            .debug_selector(move || {
                format!("application-menu-{}", MENUS[menu].0.to_ascii_lowercase())
            })
            .a11y_group(gpui::Role::Menu, title.text)
            .a11y_language(title.locale)
            .w(MENU_WIDTH)
            .children(MENUS[menu].1.iter().enumerate().map(|(index, entry)| {
                let Some(entry) = entry else {
                    return div().h(px(1.)).my_1().bg(colors.border).into_any_element();
                };
                let command = entry.command;
                let label = crate::i18n::t_resolved(
                    match command {
                        Command::Sidebar if !self.workspace.read(cx).sidebar_expanded() => {
                            "Show sidebar"
                        }
                        Command::CheckForUpdates => update.msgid(),
                        _ => entry.label,
                    },
                    cx,
                );
                let disabled = matches!(command, Command::CheckForUpdates) && !update.enabled();
                row(("application-menu-entry", index))
                    .a11y_menu_item(label.text)
                    .a11y_language(label.locale)
                    .a11y_disabled(disabled)
                    .when(disabled, |view| view.opacity(0.5))
                    .when(self.chrome.item == Some(index), |view| {
                        view.bg(colors.accent)
                    })
                    .on_hover(cx.listener(move |this, hovered, window, cx| {
                        if *hovered {
                            this.open_menu(Some(menu), Some(index), window, cx);
                        }
                    }))
                    .when(!disabled, |view| {
                        view.on_click(cx.listener(move |this, _, window, cx| {
                            this.menu_command(command, window, cx)
                        }))
                    })
                    .child(label.text)
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(entry.shortcut),
                    )
                    .into_any_element()
            }))
    }
}

/// Minimise, maximise and close, in a window's top right corner.
fn window_buttons(
    close: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let close = std::rc::Rc::new(close);
    let colors = theme(window);
    let button = crate::zoom::window_button(cx);
    let point = px(1. / crate::zoom::factor(cx));
    let maximized = window.is_maximized();
    div()
        .absolute()
        .top_0()
        .right_0()
        .flex()
        .children(
            [
                ("Minimize", WindowControlArea::Min),
                (
                    if maximized { "Restore" } else { "Maximize" },
                    WindowControlArea::Max,
                ),
                ("Close", WindowControlArea::Close),
            ]
            .into_iter()
            .map(|(name, area)| {
                let label = crate::i18n::t_resolved(name, cx);
                let is_close = area == WindowControlArea::Close;
                let close = close.clone();
                let square = || {
                    div()
                        .absolute()
                        .border(point)
                        .border_color(colors.foreground)
                };
                let glyph = match area {
                    WindowControlArea::Min => div()
                        .w(point * 10.)
                        .h(point)
                        .bg(colors.foreground)
                        .into_any_element(),
                    WindowControlArea::Max => div()
                        .relative()
                        .size(point * 10.)
                        .map(|view| {
                            if maximized {
                                view.child(square().top_0().right_0().size(point * 8.))
                                    .child(
                                        square()
                                            .bottom_0()
                                            .left_0()
                                            .size(point * 8.)
                                            .bg(colors.background),
                                    )
                            } else {
                                view.child(square().size_full())
                            }
                        })
                        .into_any_element(),
                    _ => svg()
                        .path("product/XIcon.svg")
                        .size(point * 18.)
                        .text_color(colors.foreground)
                        .group_hover(name, |style| {
                            style.text_color(colors.destructive_foreground)
                        })
                        .into_any_element(),
                };
                div()
                    .id(name)
                    .group(name)
                    .debug_selector(move || {
                        format!("window-{}", format!("{area:?}").to_ascii_lowercase())
                    })
                    .a11y_button(label.text)
                    .a11y_language(label.locale)
                    .w(button.width)
                    .h(button.height)
                    .flex()
                    .items_end()
                    .justify_center()
                    .occlude()
                    // Tells Windows which button this is, for its snap layouts.
                    .window_control_area(area)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(move |_, window, cx| {
                        // Windows presses the button itself when a click goes on to it.
                        cx.stop_propagation();
                        match area {
                            WindowControlArea::Min => window.minimize_window(),
                            WindowControlArea::Max => {
                                crate::platform::windows::toggle_maximize(window)
                            }
                            _ => close(window, cx),
                        }
                    })
                    .child(
                        div()
                            .size(point * 28.)
                            .rounded(radius::CONTROL)
                            .flex()
                            .items_center()
                            .justify_center()
                            .group_hover(name, |style| {
                                style.bg(if is_close {
                                    colors.destructive
                                } else {
                                    colors.accent
                                })
                            })
                            .child(glyph),
                    )
            }),
        )
        .into_any_element()
}

/// A note window's top bar: what moves the window, and its buttons. Locked, it has no controls of
/// its own, so all of the bar moves the window.
pub(crate) fn note_title_bar(
    locked: bool,
    close: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
    cx: &App,
) -> [AnyElement; 2] {
    let drag = if locked {
        crate::zoom::top_bar_height(cx)
    } else {
        crate::zoom::window_controls_top(cx)
    };
    [drag_strip(drag), window_buttons(close, window, cx)]
}

/// Moves the window. Windows does it from the named area, double-click and snapping included;
/// Linux needs asking.
fn drag_strip(height: Pixels) -> AnyElement {
    div()
        .id("window-drag")
        .debug_selector(|| "window-drag".into())
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(height)
        .occlude()
        .window_control_area(WindowControlArea::Drag)
        .when(!cfg!(target_os = "windows"), |view| {
            view.on_mouse_down(MouseButton::Left, |event, window, _| {
                if event.click_count == 2 {
                    crate::platform::windows::toggle_maximize(window);
                } else {
                    #[cfg(not(test))]
                    window.start_window_move();
                }
            })
        })
        .into_any_element()
}

fn popup(position: gpui::Point<Pixels>, panel: gpui::Stateful<gpui::Div>) -> gpui::Anchored {
    anchored()
        .position(position)
        .snap_to_window_with_margin(px(8.))
        .child(panel)
}

fn panel(id: &'static str, window: &Window, cx: &gpui::App) -> gpui::Stateful<gpui::Div> {
    let colors = theme(window);
    div()
        .id(id)
        .p_1()
        .rounded(radius::LG)
        .border_1()
        .border_color(colors.border)
        .bg(colors.card)
        .text_color(colors.foreground)
        .font_family(system_font(cx))
        .text_sm()
        .line_height(px(20.))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
}

fn row(id: impl Into<gpui::ElementId>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(MENU_ROW)
        .px_3()
        .rounded(radius::CONTROL)
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{about::About, lifecycle::tests::open_app_with_detached_note};

    #[gpui::test]
    fn the_menu_opens_about_and_a_refused_startup_keeps_the_window_buttons(
        cx: &mut gpui::TestAppContext,
    ) {
        let fixture = open_app_with_detached_note(cx);
        cx.update(|cx| {
            fixture.app_entity.update(cx, |app, cx| {
                app.force_window_chrome = true;
                cx.notify();
            })
        });
        let shown = |selector: &'static str, cx: &mut gpui::TestAppContext| {
            let mut visual = gpui::VisualTestContext::from_window(fixture.main_window, cx);
            visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            visual.debug_bounds(selector).is_some()
        };
        let press = |key: &'static str, cx: &mut gpui::TestAppContext| {
            cx.update_window(fixture.main_window, |_, window, cx| {
                window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let about_open = |cx: &mut gpui::TestAppContext| {
            cx.windows()
                .iter()
                .any(|window| window.downcast::<About>().is_some())
        };

        assert!(shown("window-close", cx));
        assert!(shown("application-menu", cx));
        press("alt-h", cx);
        assert!(shown("application-menu-help", cx));
        // Left leaves the entries for the list, and the next menu up is View.
        press("left", cx);
        press("up", cx);
        assert!(shown("application-menu-view", cx));
        press("down", cx);
        press("right", cx);
        // Up from the first entry wraps to the last, About.
        press("up", cx);
        assert!(!about_open(cx));
        press("enter", cx);
        assert!(!shown("application-menu-help", cx));
        assert!(about_open(cx));

        cx.update(super::super::startup::refuse);
        assert!(shown("window-min", cx) && shown("window-max", cx) && shown("window-close", cx));
        assert!(!shown("application-menu", cx));
        let _ = futures::executor::block_on(fixture.runtime.shutdown());
    }

    #[gpui::test]
    fn a_note_window_keeps_its_controls_clear_of_its_window_buttons(cx: &mut gpui::TestAppContext) {
        let fixture = open_app_with_detached_note(cx);
        let note = cx.read(|cx| {
            let app = fixture.app_entity.read(cx);
            *app.note_windows.values().next().unwrap()
        });
        note.update(cx, |note, _, cx| {
            note.force_window_chrome = true;
            cx.notify();
        })
        .unwrap();
        let mut visual = gpui::VisualTestContext::from_window(note.into(), cx);
        let (width, height) = crate::zoom::NOTE_MIN;
        visual.simulate_resize(gpui::size(px(width), px(height)));
        for _ in 0..3 {
            visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            visual.run_until_parked();
        }
        let minimize = visual.debug_bounds("window-min").unwrap();
        let close = visual.debug_bounds("window-close").unwrap();
        assert!(close.right() <= px(width));
        // On the Mac the system's own buttons are on the other side.
        if !cfg!(target_os = "macos") {
            let more = visual.debug_bounds("note-more").unwrap();
            assert!(more.right() <= minimize.left(), "{more:?} {minimize:?}");
        }
        visual.simulate_click(close.center(), gpui::Modifiers::default());
        for _ in 0..2_000 {
            visual.run_until_parked();
            if note.read_with(cx, |_, _| ()).is_err() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(note.read_with(cx, |_, _| ()).is_err(), "Close left it open");
        let _ = futures::executor::block_on(fixture.runtime.shutdown());
    }
}
