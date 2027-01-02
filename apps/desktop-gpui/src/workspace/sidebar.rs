//! Sidebar chrome: the header row (toggle, search and new note), the navigation, Home's sort
//! menu and the toggle that stays visible while the sidebar is collapsed.

use gpui::{
    AnyElement, Context, KeyDownEvent, Window, anchored, deferred, div, prelude::*, px, svg,
};

use super::{
    navigation::Route,
    shell::WorkspaceView,
    timeline::{Grouping, Ordering, View},
};
use crate::ui::a11y::Accessible;
use crate::ui::theme::{Theme, radius, theme};

const MENU_WIDTH: f32 = 224.;
const SUBMENU_WIDTH: f32 = 176.;
const MENU_ITEM_HEIGHT: f32 = 32.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SortMenu {
    /// Highlighted row of the open menu (Grouping or Ordering); none until pointed at.
    row: Option<usize>,
    /// Whether that row's submenu is open.
    submenu: bool,
    /// The keyboard-highlighted submenu option; pointer-opened submenus start without one.
    option: Option<usize>,
}

impl SortMenu {
    fn options(row: usize) -> [(&'static str, &'static str); 2] {
        if row == 0 {
            [
                ("Date", "workspace/Calendar04Icon.svg"),
                ("Folder", "workspace/Folder01Icon.svg"),
            ]
        } else {
            [
                ("Newest", "workspace/SortDescendingIcon.svg"),
                ("Oldest", "workspace/SortByUp01Icon.svg"),
            ]
        }
    }

    fn selected(row: usize, view: View) -> usize {
        if row == 0 {
            usize::from(view.grouping == Grouping::Folder)
        } else {
            usize::from(view.ordering == Ordering::Oldest)
        }
    }

    fn apply(row: usize, option: usize, view: View) -> View {
        let mut view = view;
        if row == 0 {
            view.grouping = if option == 0 {
                Grouping::Date
            } else {
                Grouping::Folder
            };
        } else {
            view.ordering = if option == 0 {
                Ordering::Newest
            } else {
                Ordering::Oldest
            };
        }
        view
    }

    /// Keyboard navigation; returns the view to apply when an option is chosen, or `None` with
    /// `self` set to `None` when the menu should close.
    fn key(menu: &mut Option<Self>, key: &str, view: View) -> Option<View> {
        let state = menu.as_mut()?;
        let submenu = state.submenu.then_some(state.option);
        match (key, submenu, state.row) {
            ("escape", None, _) | ("tab", _, _) => *menu = None,
            ("escape" | "left", Some(_), _) => {
                state.submenu = false;
                state.option = None;
            }
            ("up" | "down", None, row) => state.row = Some(row.map_or(0, |row| 1 - row)),
            ("up" | "down", Some(option), _) => {
                state.option = Some(option.map_or(0, |option| 1 - option))
            }
            ("right" | "enter" | "space", None, Some(row)) => {
                state.submenu = true;
                state.option = Some(Self::selected(row, view));
            }
            ("enter" | "space", Some(Some(option)), Some(row)) => {
                let view = Self::apply(row, option, view);
                *menu = None;
                return Some(view);
            }
            _ => {}
        }
        None
    }
}

fn chrome_button(
    id: &'static str,
    icon: &'static str,
    icon_size: f32,
    active: bool,
    colors: Theme,
    window: &mut Window,
    cx: &mut gpui::App,
) -> gpui::Stateful<gpui::Div> {
    let color = if active {
        colors.foreground
    } else {
        colors.muted_foreground
    };
    div()
        .id(id)
        .group(id)
        .relative()
        .size(px(28.))
        .rounded(radius::CONTROL)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|style| style.bg(colors.accent))
        .keyboard_stop(id, false, window, cx)
        .child(
            svg()
                .path(icon)
                .size(px(icon_size))
                .text_color(color)
                .group_hover(id, |style| style.text_color(colors.foreground)),
        )
}

fn menu_item(
    id: impl Into<gpui::ElementId>,
    highlighted: bool,
    colors: Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(MENU_ITEM_HEIGHT))
        .px_3()
        .rounded(radius::CONTROL)
        .flex()
        .items_center()
        .gap_2()
        .text_sm()
        .line_height(px(20.))
        .text_color(colors.popover_foreground)
        .cursor_pointer()
        .when(highlighted, |view| view.bg(colors.accent))
        .hover(|style| style.bg(colors.accent))
}

/// The brand kit's brand bar: the Takeaway mark in the accent, then the name.
pub(super) fn brand_bar(colors: Theme) -> gpui::Div {
    div()
        .h(px(40.))
        .flex_shrink_0()
        .px_3()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            svg()
                .path("product/TakeawayMark.svg")
                .size(px(20.))
                .flex_shrink_0()
                .text_color(colors.primary),
        )
        .child(
            div()
                .text_size(px(17.))
                .font_weight(crate::ui::theme::MEDIUM)
                .text_color(colors.foreground)
                .child("Takeaway"),
        )
}

pub(super) fn floating_panel(width: f32) -> gpui::Div {
    div().w(px(width))
}

pub(super) fn floating_panel_body(colors: Theme) -> gpui::Div {
    div()
        .p(px(6.))
        .rounded(radius::LG)
        .border_1()
        .border_color(colors.app_floating_border)
        .bg(colors.app_floating_panel)
        .flex()
        .flex_col()
}

/// Every part of the app is one click from the sidebar: sections at the top, settings below.
const NAV: [(&str, &str, &str); 5] = [
    ("home", "Home", "workspace/Home01Icon.svg"),
    ("calendar", "Calendar", "workspace/Calendar04Icon.svg"),
    (
        "action-items",
        "Action items",
        "product/CheckmarkCircle02Icon.svg",
    ),
    ("folders", "Folders", "workspace/Folder01Icon.svg"),
    ("templates", "Templates", "workspace/FileTextIcon.svg"),
];
const FOOTER: [(&str, &str, &str); 2] = [
    ("developers", "Coding agents", "product/CodeIcon.svg"),
    ("app", "Settings", "product/Settings02Icon.svg"),
];

/// What the upgrade card says: a trial's hours left, that its hours are gone, or that it ended.
/// Paid plans and people who aren't signed in see nothing.
fn upgrade_message(
    claims: &crate::product::account::Claims,
    now: i64,
    locale: &str,
) -> Option<(String, &'static str)> {
    let t = |msgid| crate::i18n::t_for(locale, msgid).into_owned();
    if claims.trial_days_left(now).is_some() {
        let line = if !claims.has(crate::product::account::TRANSCRIPTION) {
            t("Free hours used up")
        } else {
            crate::product::account_view::trial_hours_line(claims, locale)
                .unwrap_or_else(|| t("Free trial"))
        };
        return Some((line, "Choose a plan"));
    }
    // A canceled plan still names the old plan, so once it's over it says so. While it's still
    // paid up there's no card: checkout then could start a second subscription, and Billing
    // shows the end date with the portal to resume it.
    if claims.standing(now) == Some(crate::product::account::Standing::Ended) {
        return Some((t("Your plan has ended."), "Choose a plan"));
    }
    // A refused or disposable-email trial never started, so it uses the same neutral
    // account-level wording as its dialog and Billing instead of pretending a trial ended.
    if claims.plan == crate::product::account::NO_PLAN && claims.trial_available == Some(false) {
        let line = if claims.no_trial().is_some() {
            t("A free trial isn't available for this account")
        } else {
            t("Your trial has ended")
        };
        return Some((line, "Choose a plan"));
    }
    None
}

/// The trial's end date, only while its hosted hours remain. Once the hours are spent the
/// sidebar must not suggest more is coming, matching Billing's plan card.
fn upgrade_ends(
    claims: &crate::product::account::Claims,
    now: i64,
    locale: &str,
) -> Option<String> {
    let end = claims.period_end.filter(|_| {
        claims.trial_days_left(now).is_some() && claims.has(crate::product::account::TRANSCRIPTION)
    })?;
    Some(crate::product::trial::ends_line_for(locale, end, now))
}

/// The sidebar's plan card is showing.
pub(crate) fn upgrade_card_shown(cx: &gpui::App) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64);
    crate::product::account::current(cx)
        .claims
        .is_some_and(|claims| upgrade_message(&claims, now, "en").is_some())
}

use crate::product::account::PlanNotice;

fn upgrade_card(
    colors: Theme,
    window: &mut Window,
    cx: &mut Context<WorkspaceView>,
) -> Option<gpui::Div> {
    let account = crate::product::account::current(cx);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64);
    let claims = account.claims.as_ref()?;
    let locale = crate::i18n::current_locale(cx);
    let (line, action) = upgrade_message(claims, now, locale)?;
    let ends = upgrade_ends(claims, now, locale);
    let opening = crate::product::account::opening_plans(cx);
    let action = if opening { "Opening plans…" } else { action };
    let notice = crate::product::account::plan_notice(cx);
    let t = |msgid| crate::i18n::t_for(locale, msgid).into_owned();
    let (line, ends, action) = match notice {
        Some(PlanNotice::Updating) => (
            t("Updating your plan…"),
            Some(t("This can take a moment.")),
            None,
        ),
        Some(PlanNotice::Unchanged) => (
            t("Your plan hasn’t changed yet"),
            Some(t("If you paid, it can take a few minutes.")),
            Some("Check again"),
        ),
        None => (line, ends, Some(action)),
    };
    let action = action.map(|action| crate::i18n::t_resolved(action, cx));
    let unchanged = notice == Some(PlanNotice::Unchanged);
    Some(
        div().px_2().pb_2().child(
            div()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .rounded(radius::LG)
                .border_1()
                .border_color(colors.border)
                .bg(colors.muted)
                .child(
                    div()
                        .child(
                            div()
                                .text_sm()
                                .line_height(px(20.))
                                .font_weight(crate::ui::theme::MEDIUM)
                                .text_color(colors.foreground)
                                .child(line),
                        )
                        .children(ends.map(|ends| {
                            div()
                                .text_xs()
                                .line_height(px(16.))
                                .text_color(colors.muted_foreground)
                                .child(ends)
                        })),
                )
                .children(action.map(|action| {
                    div()
                        .id("sidebar-upgrade")
                        .a11y_button(action.text)
                        .a11y_language(action.locale)
                        .a11y_disabled(opening)
                        .h(px(30.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(radius::CONTROL)
                        .bg(colors.primary)
                        .text_color(colors.primary_foreground)
                        .text_sm()
                        .font_weight(crate::ui::theme::MEDIUM)
                        .gap_2()
                        .keyboard_stop("sidebar-upgrade", true, window, cx)
                        .when(opening, |button| {
                            button.opacity(0.85).child(crate::chat::spinner(
                                "sidebar-upgrade-spinner",
                                14.,
                                colors.primary_foreground,
                            ))
                        })
                        .when(!opening, |button| {
                            button.cursor_pointer().on_click(move |_, _, cx| {
                                if unchanged {
                                    crate::product::account::check_plan_again(cx)
                                } else {
                                    crate::product::account::open_checkout(cx)
                                }
                            })
                        })
                        .child(action.text)
                })),
        ),
    )
}

fn nav_route(section: &str) -> Route {
    match section {
        "home" => Route::Empty,
        "calendar" => Route::Calendar,
        "action-items" => Route::ActionItems,
        "folders" => Route::Folders,
        "templates" => Route::Templates,
        other => Route::settings(other),
    }
}

fn nav_row(
    id: String,
    icon: &'static str,
    colors: Theme,
    window: &mut Window,
    cx: &mut gpui::App,
) -> gpui::Stateful<gpui::Div> {
    let id = gpui::ElementId::Name(id.into());
    div()
        .id(id.clone())
        .h(px(30.))
        .mx_1()
        .px_2()
        .rounded(radius::CONTROL)
        .flex()
        .items_center()
        .gap_2()
        .text_sm()
        .line_height(px(20.))
        .text_color(colors.foreground)
        .cursor_pointer()
        .hover(|style| style.bg(colors.accent))
        .keyboard_stop(id, false, window, cx)
        .child(
            svg()
                .path(icon)
                .size(px(15.))
                .flex_shrink_0()
                .text_color(colors.muted_foreground),
        )
}

impl WorkspaceView {
    fn nav_rows(
        &self,
        rows: &[(&'static str, &'static str, &'static str)],
        colors: Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .py_1()
            .children(rows.iter().map(|&(section, label, icon)| {
                let label = crate::i18n::t_resolved(label, cx);
                nav_row(format!("sidebar-nav-{section}"), icon, colors, window, cx)
                    .a11y_button(label.text)
                    .a11y_language(label.locale)
                    .child(label.text)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_route(nav_route(section), false, cx)
                    }))
            }))
    }

    pub(super) fn sidebar_nav(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let colors = theme(window);
        self.nav_rows(&NAV, colors, window, cx)
    }

    pub(super) fn sidebar_footer(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let colors = theme(window);
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .children(upgrade_card(colors, window, cx))
            .child(
                self.nav_rows(&FOOTER, colors, window, cx)
                    .border_t_1()
                    .border_color(colors.border),
            )
    }

    pub(super) fn sidebar_header(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let colors = theme(window);
        let hide_sidebar = crate::i18n::t_resolved("Hide sidebar", cx);
        let search = crate::i18n::t_resolved("Search", cx);
        let new_note = crate::i18n::t_resolved("New note", cx);
        let new_note_label = if new_note.locale == crate::i18n::SOURCE_LOCALE {
            "New note"
        } else {
            new_note.text
        };
        div()
            .min_h(px(36.))
            .flex_shrink_0()
            .pt(crate::zoom::window_controls_top(cx))
            // The brand below stays where it was, 6 window points above the row's new foot.
            .mb(px(-6. / crate::zoom::factor(cx)))
            .pl(crate::zoom::window_controls_gutter(cx))
            .pr_1()
            .flex()
            .items_start()
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        chrome_button(
                            "hide-sidebar",
                            "workspace/SidebarLeftIcon.svg",
                            16.,
                            false,
                            colors,
                            window,
                            cx,
                        )
                        .a11y_button(hide_sidebar.text)
                        .a11y_language(hide_sidebar.locale)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                    )
                    .child(
                        chrome_button(
                            "open-picker",
                            "Search01Icon.svg",
                            15.,
                            false,
                            colors,
                            window,
                            cx,
                        )
                        .a11y_button(search.text)
                        .a11y_language(search.locale)
                        .on_click(cx.listener(|this, _, window, cx| this.show_picker(window, cx))),
                    )
                    .child(
                        chrome_button(
                            "new-note",
                            "NoteEditIcon.svg",
                            15.,
                            false,
                            colors,
                            window,
                            cx,
                        )
                        .a11y_button(new_note_label)
                        .a11y_language(new_note.locale)
                        .on_click(cx.listener(|this, _, _, cx| this.create(false, cx))),
                    ),
            )
            .child(crate::zoom::drag_space())
    }

    /// The sort and filter control of Home's meetings list, with its menu.
    pub(super) fn sort_button(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let colors = theme(window);
        let view = self.library.read(cx).view();
        let filtered = view != View::default();
        let sort_notes = crate::i18n::t_resolved("Sort notes", cx);
        chrome_button(
            "sort-notes",
            if filtered {
                "workspace/FilterIconFilled.svg"
            } else {
                "workspace/FilterIcon.svg"
            },
            15.,
            filtered,
            colors,
            window,
            cx,
        )
        .a11y_button(sort_notes.text)
        .a11y_language(sort_notes.locale)
        .aria_expanded(self.sort_menu.is_some())
        .on_click(cx.listener(|this, _, _, cx| {
            this.sort_menu = match this.sort_menu {
                Some(_) => None,
                None => Some(SortMenu::default()),
            };
            cx.notify();
        }))
        .when_some(self.sort_menu, |button, menu| {
            button.child(div().absolute().top(px(32.)).left_0().child(
                deferred(anchored().snap_to_window_with_margin(px(8.)).child(
                    crate::ui::motion::fade(
                        "sort-menu-fade",
                        div().child(self.sort_menu(menu, view, colors, cx)),
                    ),
                )),
            ))
        })
    }

    fn sort_menu(
        &self,
        menu: SortMenu,
        view: View,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sort_notes = crate::i18n::t_resolved("Sort notes", cx);
        let row = |index: usize, label_msgid: &'static str, cx: &mut Context<Self>| {
            let label = crate::i18n::t_resolved(label_msgid, cx);
            let value = crate::i18n::t_resolved(Self::sort_value(index, view), cx);
            let (a11y_label, a11y_locale) = if index == 0 {
                crate::i18n::tf_resolved(
                    "Grouping, {groupingLabel}",
                    &[("groupingLabel", value.text)],
                    cx,
                )
            } else {
                crate::i18n::tf_resolved(
                    "Ordering, {orderingLabel}",
                    &[("orderingLabel", value.text)],
                    cx,
                )
            };
            let open = move |this: &mut Self, cx: &mut Context<Self>| {
                if let Some(menu) = this.sort_menu.as_mut()
                    && (menu.row, menu.submenu) != (Some(index), true)
                {
                    *menu = SortMenu {
                        row: Some(index),
                        submenu: true,
                        option: None,
                    };
                    cx.notify();
                }
            };
            menu_item(("sort-row", index), menu.row == Some(index), colors)
                .a11y_menu_item(a11y_label)
                .a11y_language(a11y_locale)
                .aria_expanded(menu.row == Some(index) && menu.submenu)
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        open(this, cx);
                    }
                }))
                .on_click(cx.listener(move |this, _, _, cx| open(this, cx)))
                .child(div().flex_1().child(label.text))
                .child(div().text_color(colors.muted_foreground).child(value.text))
                .child(
                    svg()
                        .path("workspace/ArrowRight01Icon.svg")
                        .size(px(16.))
                        .text_color(colors.popover_foreground),
                )
        };
        let grouping_row = row(0, "Grouping", cx);
        let ordering_row = row(1, "Ordering", cx);
        // Both panels sit in one row so a click in the submenu is not a click outside the menu.
        div()
            .id("sort-menu")
            .a11y_group(gpui::Role::Menu, sort_notes.text)
            .a11y_language(sort_notes.locale)
            .flex()
            .items_start()
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.sort_menu = None;
                cx.notify();
            }))
            .child(
                floating_panel(MENU_WIDTH).child(
                    floating_panel_body(colors)
                        .child(grouping_row)
                        .child(ordering_row),
                ),
            )
            .when_some(menu.row.filter(|_| menu.submenu), |root, row| {
                let selected = SortMenu::selected(row, view);
                let submenu_label =
                    crate::i18n::t_resolved(if row == 0 { "Grouping" } else { "Ordering" }, cx);
                root.child(
                    div()
                        .id("sort-submenu")
                        .a11y_group(gpui::Role::Menu, submenu_label.text)
                        .a11y_language(submenu_label.locale)
                        .ml(px(-9.))
                        .mt(px(9. + MENU_ITEM_HEIGHT * row as f32))
                        .child(floating_panel(SUBMENU_WIDTH).child(
                            floating_panel_body(colors).children(
                                SortMenu::options(row).into_iter().enumerate().map(
                                    |(option, (label_msgid, icon))| {
                                        let label = crate::i18n::t_resolved(label_msgid, cx);
                                        menu_item(
                                            ("sort-option", option),
                                            menu.option == Some(option),
                                            colors,
                                        )
                                        .a11y_menu_radio(label.text, option == selected)
                                        .a11y_language(label.locale)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.choose_sort(row, option, cx);
                                        }))
                                        .child(
                                            svg()
                                                .path(icon)
                                                .size(px(16.))
                                                .flex_shrink_0()
                                                .text_color(colors.popover_foreground.opacity(0.7)),
                                        )
                                        .child(div().flex_1().child(label.text))
                                        .when(
                                            option == selected,
                                            |item| {
                                                item.child(
                                                    svg()
                                                        .path("workspace/CheckIcon.svg")
                                                        .size(px(16.))
                                                        .text_color(colors.popover_foreground),
                                                )
                                            },
                                        )
                                    },
                                ),
                            ),
                        )),
                )
            })
            .into_any_element()
    }

    fn sort_value(row: usize, view: View) -> &'static str {
        SortMenu::options(row)[SortMenu::selected(row, view)].0
    }

    fn choose_sort(&mut self, row: usize, option: usize, cx: &mut Context<Self>) {
        let view = SortMenu::apply(row, option, self.library.read(cx).view());
        self.sort_menu = None;
        self.set_timeline_view(view, cx);
        cx.notify();
    }

    /// Oldest-first orders the whole library, so the order is part of the library query.
    fn set_timeline_view(&mut self, view: View, cx: &mut Context<Self>) {
        self.library
            .update(cx, |library, cx| library.set_view(view, cx));
        let oldest = view.ordering == Ordering::Oldest;
        if self.query.oldest != oldest {
            self.query.oldest = oldest;
            self.reload(cx);
        }
    }

    /// Routes keys to the open sort menu; returns whether the menu consumed them.
    pub(super) fn sort_menu_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if self.sort_menu.is_none() {
            return false;
        }
        let view = self.library.read(cx).view();
        if let Some(view) = SortMenu::key(&mut self.sort_menu, event.keystroke.key.as_str(), view) {
            self.set_timeline_view(view, cx);
        }
        cx.notify();
        true
    }

    /// The sidebar toggle shown over the main surface while the sidebar is collapsed.
    pub(super) fn collapsed_sidebar_chrome(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let colors = theme(window);
        let show_sidebar = crate::i18n::t_resolved("Show sidebar", cx);
        crate::zoom::top_bar(div(), cx)
            .absolute()
            .top_0()
            .left_1()
            .pt(crate::zoom::window_controls_top(cx))
            .pl(crate::zoom::window_controls_gutter(cx))
            .child(
                chrome_button(
                    "show-sidebar",
                    "workspace/ViewSidebarLeftIcon.svg",
                    16.,
                    false,
                    colors,
                    window,
                    cx,
                )
                .a11y_button(show_sidebar.text)
                .a11y_language(show_sidebar.locale)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
    }
}

#[cfg(test)]
mod upgrade_tests {
    use crate::product::account::{Claims, NO_PLAN};

    #[test]
    fn the_upgrade_card_follows_the_trial() {
        let now = 1_000_000;
        let used_up = Claims {
            plan: "trial".into(),
            status: "trialing".into(),
            period_end: Some(now + 12 * 86_400),
            ..Default::default()
        };
        assert_eq!(
            super::upgrade_message(&used_up, now, "en"),
            Some(("Free hours used up".into(), "Choose a plan"))
        );
        assert_eq!(super::upgrade_ends(&used_up, now, "en"), None);
        let trial = Claims {
            remaining: [(crate::product::account::TRANSCRIPTION.to_owned(), 17_760.)].into(),
            ..used_up
        };
        assert_eq!(
            super::upgrade_message(&trial, now, "en"),
            Some(("Free trial".into(), "Choose a plan"))
        );
        assert!(
            super::upgrade_ends(&trial, now, "en")
                .is_some_and(|ends| ends.starts_with("Trial ends"))
        );
        let trial = Claims {
            limits: [(crate::product::account::TRANSCRIPTION.to_owned(), 18_000.)].into(),
            ..trial
        };
        assert_eq!(
            super::upgrade_message(&trial, now, "en"),
            Some(("4 h 56 min of 5 h free".into(), "Choose a plan"))
        );
        let ended = Claims {
            plan: NO_PLAN.into(),
            trial_available: Some(false),
            ..Default::default()
        };
        assert_eq!(
            super::upgrade_message(&ended, now, "en"),
            Some(("Your trial has ended".into(), "Choose a plan"))
        );
        let refused = Claims {
            tier: Some(crate::product::account::TrialTier {
                tier: "none".into(),
                grow_url: None,
                why: Some("used".into()),
            }),
            ..ended
        };
        assert_eq!(
            super::upgrade_message(&refused, now, "en"),
            Some((
                "A free trial isn't available for this account".into(),
                "Choose a plan"
            ))
        );
        assert_eq!(super::upgrade_ends(&refused, now, "en"), None);
        let paid = Claims {
            plan: "medium".into(),
            status: "active".into(),
            ..Default::default()
        };
        assert_eq!(super::upgrade_message(&paid, now, "en"), None);
        // Platform's cancel names the old plan with status canceled: never an active Light.
        let canceled = Claims {
            plan: "light".into(),
            status: "canceled".into(),
            period_end: Some(now + 86_400),
            ..Default::default()
        };
        assert_eq!(super::upgrade_message(&canceled, now, "en"), None);
        let over = Claims {
            period_end: Some(now - 1),
            ..canceled
        };
        assert_eq!(
            super::upgrade_message(&over, now, "en"),
            Some(("Your plan has ended.".into(), "Choose a plan"))
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sidebar_row_opens_the_section_it_names() {
        for (section, label, _) in NAV.iter().chain(FOOTER.iter()) {
            let route = nav_route(section);
            match *section {
                "home" => assert_eq!(route, Route::Empty),
                "developers" => assert_eq!(route, Route::Settings("developers".into())),
                "app" => assert_eq!(route, Route::Settings("app".into())),
                _ => assert_eq!(route.label(), *label),
            }
        }
    }

    #[test]
    fn sort_menu_keys_open_submenus_choose_options_and_close() {
        let view = View::default();
        let mut menu = Some(SortMenu::default());
        assert_eq!(SortMenu::key(&mut menu, "down", view), None);
        assert_eq!(menu.unwrap().row, Some(0));
        SortMenu::key(&mut menu, "down", view);
        assert_eq!(menu.unwrap().row, Some(1));
        SortMenu::key(&mut menu, "right", view);
        assert_eq!(
            menu.unwrap().option,
            Some(0),
            "opens on the current ordering"
        );
        SortMenu::key(&mut menu, "down", view);
        assert_eq!(
            SortMenu::key(&mut menu, "enter", view),
            Some(View {
                grouping: Grouping::Date,
                ordering: Ordering::Oldest,
            })
        );
        assert_eq!(menu, None);

        let mut menu = Some(SortMenu::default());
        SortMenu::key(&mut menu, "enter", view);
        assert!(!menu.unwrap().submenu, "nothing is highlighted yet");
        SortMenu::key(&mut menu, "down", view);
        SortMenu::key(&mut menu, "enter", view);
        assert!(menu.unwrap().submenu);
        SortMenu::key(&mut menu, "left", view);
        assert!(!menu.unwrap().submenu);
        SortMenu::key(&mut menu, "escape", view);
        assert_eq!(menu, None);
    }
}
