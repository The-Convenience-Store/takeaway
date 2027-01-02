use gpui::{Context, MouseButton, Render, Window, canvas, div, prelude::*, px};

use super::{
    navigation::Route,
    shell::{WorkspaceAction, WorkspaceView},
};
use crate::ui::a11y::Accessible;
use crate::ui::ask_room::above_ask_box as note_page;
use crate::ui::theme::{system_font, theme};

impl WorkspaceView {
    /// The confirmation dialog for deleting one note or a multi-selection.
    fn delete_confirmation(
        &self,
        ids: &[desktop_runtime::SessionId],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use super::resource_list::{dialog_button, glass_dialog};
        let colors = theme(window);
        let title = match ids {
            [id] => self.note_title(id),
            _ => None,
        };
        let (title, title_locale) =
            delete_title(crate::i18n::current_locale(cx), ids.len(), title.as_deref());
        let description =
            crate::i18n::t_resolved("Its transcript, recording and chat are deleted too.", cx);
        let cancel = crate::i18n::t_resolved("Cancel", cx);
        let delete = crate::i18n::t_resolved("Delete", cx);
        crate::i18n::locale_scope(
            "delete-confirmation-locale",
            title_locale,
            glass_dialog(colors)
                .a11y_dialog(title.clone())
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_delete_confirmation(cx)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .text_center()
                        .text_size(px(13.))
                        .child(
                            div()
                                .line_height(px(20.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(
                            div()
                                .id("delete-description")
                                .a11y_text(description.text)
                                .a11y_language(description.locale)
                                .w_full()
                                .line_height(px(17.7))
                                .child(description.text),
                        ),
                )
                .child(
                    div()
                        .grid()
                        .grid_cols(2)
                        .gap_2()
                        .child(
                            dialog_button("dialog-cancel", cancel.text, false, colors)
                                .a11y_language(cancel.locale)
                                .on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.close_delete_confirmation(cx)
                                    }),
                                ),
                        )
                        .child(
                            dialog_button("dialog-confirm", delete.text, true, colors)
                                .a11y_language(delete.locale)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.confirm_delete_selected(cx)),
                                ),
                        ),
                ),
        )
        .into_any_element()
    }
}
/// The delete confirmation's title: one note by name, or how many.
fn delete_title(locale: &str, count: usize, title: Option<&str>) -> (String, &'static str) {
    match title.map(str::trim).filter(|title| !title.is_empty()) {
        Some(title) if count == 1 => {
            // Long imported meeting titles would push the buttons down the fixed-width dialog.
            let title = super::open_note::brief::truncate(title, 60, "…");
            crate::i18n::tf_resolved_for(locale, "Delete “{title}”?", &[("title", &title)])
        }
        _ if count == 1 => {
            let resolved = crate::i18n::t_resolved_for(locale, "Delete this note?");
            (resolved.text.to_owned(), resolved.locale)
        }
        _ => {
            let count = count.to_string();
            crate::i18n::tf_resolved_for(
                locale,
                "Delete {pendingDeleteCount} notes?",
                &[("pendingDeleteCount", count.as_str())],
            )
        }
    }
}

impl WorkspaceView {
    /// Leaves room in the note's header for the window buttons. The note's own side padding is
    /// part of it, and beside a chat panel the buttons are over the panel.
    fn fit_note_header(&mut self, chat_width: f32, cx: &mut Context<Self>) {
        let expanded = self.sidebar.expanded;
        let padding = px(if expanded { 16. } else { 24. });
        let end = crate::zoom::window_buttons_gutter(cx)
            .filter(|_| chat_width == 0.)
            .map_or(px(8.), |gutter| gutter - padding);
        self.note
            .update(cx, |note, _| note.set_header_room(expanded, end));
    }

    fn edit_review(
        &mut self,
        id: std::sync::Arc<str>,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<super::edit_review::EditReview> {
        if let Some(review) = self
            .edit_review
            .as_ref()
            .filter(|review| review.read(cx).id == id)
        {
            return review.clone();
        }
        let (runtime, workspace) = (self.runtime.clone(), cx.weak_entity());
        let review = cx.new(|cx| super::edit_review::EditReview::new(id, runtime, workspace, cx));
        self.edit_review = Some(review.clone());
        review
    }
}
impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let route = self
            .navigation
            .current()
            .map(|tab| tab.route.clone())
            .unwrap_or(Route::Empty);
        let layout_route = route.clone();
        let layout_sidebar = self.sidebar.clone();
        let chat_width = crate::chat::reserved_width(&self.chat, window, cx);
        let entity = cx.entity().downgrade();
        let resource_nav = match route {
            Route::Templates => Some(
                self.templates
                    .update(cx, |templates, cx| templates.render_nav(window, cx)),
            ),
            Route::Folders | Route::Folder(_) => Some(
                self.folders
                    .update(cx, |folders, cx| folders.render_nav(window, cx)),
            ),
            _ => None,
        };
        // The app keeps the chrome row clear of the traffic lights at any zoom.
        let sidebar_width = self
            .sidebar
            .width()
            .max(f32::from(crate::zoom::sidebar_min_width(cx)));
        let home = (route == Route::Empty).then(|| self.home(window, cx));
        let sidebar = if route == Route::Calendar {
            div()
                .w(px(sidebar_width))
                .h_full()
                .flex_shrink_0()
                .child(self.calendar_sidebar.clone())
        } else if let Some(nav) = resource_nav {
            // The custom sidebars end in a 4px gutter (`pr-1`); the row gap supplies it.
            div()
                .w(px(sidebar_width - 4.))
                .h_full()
                .flex_shrink_0()
                .child(nav)
        } else {
            div()
                .w(px(sidebar_width))
                .h_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(self.sidebar_header(window, cx))
                .child(super::sidebar::brand_bar(theme(window)))
                .child(self.sidebar_nav(window, cx))
                .child(div().flex_1())
                .child(self.sidebar_footer(window, cx))
        };
        let surface = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.library
                        .update(cx, |library, cx| library.clear_selection(cx));
                }),
            )
            .overflow_hidden()
            .bg(colors.card)
            // The "left" surface chrome: left border only.
            .when(self.sidebar.expanded, |surface| {
                surface.border_l_1().border_color(colors.border)
            })
            .child(crate::ui::motion::enter(
                gpui::SharedString::from(format!("page-{route:?}")),
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .when_some(
                        self.route_content
                            .as_ref()
                            .filter(|(target, _)| target == &route)
                            .map(|(_, view)| view.clone()),
                        |view, content| view.child(content),
                    )
                    .when(self.route_content.is_none(), |view| match &route {
                        Route::Session(_) => {
                            self.fit_note_header(chat_width, cx);
                            view.child(note_page(&self.chat, self.note.clone(), window, cx))
                        }
                        Route::Calendar => view.child(self.calendar.clone()),
                        Route::ActionItems => view.child(self.action_items.clone()),
                        Route::Templates => view.child(self.templates.clone()),
                        Route::Folders | Route::Folder(_) => view.child(self.folders.clone()),
                        // The app renders nothing for a daily summary tab.
                        Route::DailySummary(_) => view,
                        Route::Edit(id) => view.child(self.edit_review(id.clone(), cx)),
                        Route::Changelog => view.child(self.changelog(window, cx)),
                        Route::Empty => view.children(home),
                        Route::Settings(_) => view.child(
                            div()
                                .p_6()
                                .text_sm()
                                .text_color(colors.muted_foreground)
                                .child("Loading settings…"),
                        ),
                        _ => view.child(div().p_6().text_sm().child(format!(
                            "{} content has not been connected to the workspace.",
                            route.localized_label(cx).text
                        ))),
                    }),
            ))
            .children(crate::chat::overlay(&self.chat, &route, window, cx))
            .children(self.invite.as_ref().map(|(dialog, _)| dialog.clone()));
        div()
            .id("workspace")
            .size_full()
            .relative()
            .flex()
            .when(self.sidebar.expanded, |view| view.pl(px(4.)))
            .gap(px(4.))
            .overflow_hidden()
            .font_family(system_font(cx))
            .text_color(colors.foreground)
            .bg(colors.background)
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::shortcuts))
            .on_key_down(cx.listener(Self::dismiss_overlay))
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    this.resizing = false;
                } else if this.resizing {
                    this.sidebar.resize(f32::from(event.position.x) - 4.);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.resizing = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.resizing = false),
            )
            .when(self.sidebar.expanded, |view| {
                view.child(sidebar).when(self.sidebar.can_resize(), |view| {
                    view.child(
                        div()
                            .id("sidebar-resizer")
                            .absolute()
                            .left(px(sidebar_width + 4.))
                            .w(px(4.))
                            .h_full()
                            .cursor_col_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.resizing = true;
                                    cx.stop_propagation();
                                }),
                            ),
                    )
                })
            })
            .child(surface)
            .children(crate::chat::right_panel(&self.chat, window, cx))
            .when(!self.sidebar.expanded, |view| {
                view.child(self.collapsed_sidebar_chrome(window, cx))
            })
            .child(
                canvas(
                    move |bounds, window, cx| {
                        // The chat right panel takes its width from the note surface.
                        let width = f32::from(bounds.size.width) - chat_width;
                        let mut sidebar = layout_sidebar.clone();
                        sidebar.layout(width, &layout_route);
                        if sidebar != layout_sidebar {
                            window.defer(cx, move |window, cx| {
                                let _ = entity.update(cx, |this, cx| {
                                    let route = this
                                        .navigation
                                        .current()
                                        .map(|tab| tab.route.clone())
                                        .unwrap_or(Route::Empty);
                                    let old_width = this.sidebar.width();
                                    let was_expanded = this.sidebar.expanded;
                                    if let Some(expansion) = this.sidebar.layout(width, &route) {
                                        let mut size = window.viewport_size();
                                        size.width += px(expansion);
                                        window.resize(size);
                                    }
                                    if was_expanded != this.sidebar.expanded {
                                        this.resizing = false;
                                        cx.emit(WorkspaceAction::SidebarChanged);
                                    }
                                    if old_width != this.sidebar.width()
                                        || was_expanded != this.sidebar.expanded
                                    {
                                        cx.notify();
                                    }
                                });
                            });
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .when_some(self.confirm_delete.clone(), |view, ids| {
                view.child(super::resource_list::modal(
                    window,
                    self.delete_confirmation(&ids, window, cx),
                ))
            })
            // Deferred so the dialog's backdrop also covers application toasts.
            .when(self.picker_open, |view| {
                view.child(gpui::deferred(self.picker.clone()))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::delete_title;

    #[test]
    fn the_delete_confirm_names_a_single_note() {
        let title = |count, name| delete_title("en", count, name).0;
        assert_eq!(
            title(1, Some("Weekly product sync")),
            "Delete “Weekly product sync”?"
        );
        assert_eq!(title(1, Some("  ")), "Delete this note?");
        assert_eq!(title(1, None), "Delete this note?");
        // A title with braces is shown as typed.
        assert_eq!(title(1, Some("Plan {q1}")), "Delete “Plan {q1}”?");
        assert_eq!(title(3, Some("ignored")), "Delete 3 notes?");
        let long = title(1, Some(&"Quarterly planning ".repeat(10)));
        assert!(long.ends_with("…”?") && long.chars().count() < 75, "{long}");
    }
}
