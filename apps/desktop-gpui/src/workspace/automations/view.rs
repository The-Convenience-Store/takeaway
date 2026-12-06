//! The automations route: the list in the left panel and the content (the overview, a
//! starter's details, or a workflow's builder) in the main surface.

use std::{collections::HashMap, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use desktop_runtime::{CancellationToken, Reply, RuntimeHandle};
use gpui::{
    AnyElement, Context, Div, ElementId, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    Hsla, KeyDownEvent, MouseButton, Pixels, Point, Render, SharedString, Stateful, Subscription,
    Transformation, Window, anchored, deferred, div, percentage, prelude::*, px, svg,
};

use super::{
    BRIEF_LEAD_OPTIONS, MarkdownOptions, STARTERS, Settings, StarterCommand, StarterId, Step,
    StepKind, StepType, Trigger, Workflow, assets, encode_brief_config,
};
use crate::ui::a11y::Accessible;
use crate::{
    ui::{
        input::{InputEvent, TextInput},
        theme::{Theme, is_dark, radius, theme},
    },
    workspace::{catalog_icons, resource_list as list},
};

const STARTER_MENU: &str = "starter";

pub enum AutomationsEvent {
    Back,
}

impl EventEmitter<AutomationsEvent> for AutomationsView {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Selection {
    Starter(StarterId),
    Chat(Arc<str>),
    Workflow(Arc<str>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Menu {
    Actions,
    Trigger,
    AddStep,
    StepType(Arc<str>),
    BriefLead(Arc<str>),
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Success,
    Error,
}

/// A success or error toast of the app toaster, with its auto-dismiss countdown.
struct Toast {
    tone: Tone,
    message: SharedString,
    remaining_ms: u64,
    total_ms: u64,
    paused: bool,
}

pub struct AutomationsView {
    runtime: RuntimeHandle,
    settings: Arc<Settings>,
    chats: Vec<super::ChatAutomation>,
    selection: Option<Selection>,
    search: Entity<TextInput>,
    menu: Option<Menu>,
    context: Option<(Point<Pixels>, Selection)>,
    show_preview: bool,
    pending: bool,
    filenames: HashMap<Arc<str>, (Entity<TextInput>, Subscription)>,
    notice: Option<(u64, Toast)>,
    notices: u64,
    cancel: CancellationToken,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl AutomationsView {
    pub fn new(runtime: RuntimeHandle, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| TextInput::new(crate::i18n::t("Search automations...", cx), cx).inline());
        let subscription = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Changed) {
                this.context = None;
                cx.notify();
            }
        });
        let locale_subscription = cx.observe_global::<crate::i18n::LocaleState>(|this, cx| {
            let search_placeholder = crate::i18n::t("Search automations...", cx);
            this.search.update(cx, |input, cx| {
                input.set_placeholder(search_placeholder);
                cx.notify();
            });
            cx.notify();
        });
        Self {
            runtime,
            settings: Arc::default(),
            chats: Vec::new(),
            selection: None,
            search,
            menu: None,
            context: None,
            show_preview: false,
            pending: false,
            filenames: HashMap::new(),
            notice: None,
            notices: 0,
            cancel: CancellationToken::new(),
            focus: cx.focus_handle(),
            _subscriptions: vec![subscription, locale_subscription],
        }
    }

    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        list::watch(
            &self.runtime,
            super::SETTINGS_SQL,
            self.cancel.clone(),
            cx,
            |this, rows, cx| {
                match rows {
                    Ok(rows) => this.settings = Arc::new(Settings::decode(&rows)),
                    Err(error) => this.toast(Tone::Error, error, cx),
                }
                cx.notify();
            },
        );
        list::watch(
            &self.runtime,
            super::CHATS_SQL,
            self.cancel.clone(),
            cx,
            |this, rows, cx| {
                if let Ok(rows) = rows {
                    this.chats = super::decode_chats(&rows);
                }
                cx.notify();
            },
        );
    }

    pub fn suspend(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.menu = None;
        self.context = None;
        cx.notify();
    }

    /// The stored starter draft when nothing is selected.
    fn current(&self) -> Option<Selection> {
        self.selection
            .clone()
            .or_else(|| self.settings.draft_template().map(Selection::Starter))
    }

    fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        if self.current().as_ref() != Some(&selection) {
            self.show_preview = false;
        }
        self.selection = Some(selection.clone());
        self.menu = None;
        if let Selection::Chat(group) = &selection {
            // A chat automation gets its workflow on first view.
            let title = self
                .chats
                .iter()
                .find(|chat| &chat.id == group)
                .map(|chat| chat.title.trim().to_owned())
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| crate::i18n::t("Untitled automation", cx).into());
            if !self
                .settings
                .workflows
                .iter()
                .any(|workflow| workflow.chat_group_id.as_ref() == Some(group))
            {
                let reply = super::ensure(
                    &self.runtime,
                    Workflow::empty(None, Some(group.clone()), &title),
                );
                self.write(reply, |_, _, _| {}, cx);
            }
        }
        cx.notify();
    }

    /// Clears the selection when it points at `removed`.
    fn clear(&mut self, removed: &Selection) {
        if self.current().as_ref() == Some(removed) {
            self.selection = None;
            self.show_preview = false;
        }
    }

    /// Runs a write; errors become an error toast.
    fn write<T: 'static>(
        &mut self,
        reply: desktop_runtime::Result<Reply<T>>,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        self.context = None;
        cx.spawn(async move |this, cx| {
            let result = async { reply?.receive().await }.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(value) => then(this, value, cx),
                    Err(_) => this.toast(
                        Tone::Error,
                        crate::i18n::t("Could not update the automation", cx),
                        cx,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Opens `menu`, or closes it when it is already open. Presses elsewhere close menus
    /// in the root's mouse-down handler, which this press must not reach.
    fn toggle(&mut self, menu: Menu, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.menu = (self.menu.as_ref() != Some(&menu)).then_some(menu);
        cx.notify();
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let workflow = Workflow::empty(None, None, crate::i18n::t("Untitled automation", cx));
        let id = workflow.id.clone();
        let reply = super::save(&self.runtime, workflow);
        self.write(
            reply,
            move |this, _, cx| this.select(Selection::Workflow(id), cx),
            cx,
        );
    }

    /// The change shows at once and persists in the background.
    fn persist(&mut self, workflow: Workflow, cx: &mut Context<Self>) {
        let settings = Arc::make_mut(&mut self.settings);
        match settings
            .workflows
            .iter_mut()
            .find(|item| item.id == workflow.id)
        {
            Some(item) => *item = workflow.clone(),
            None => settings.workflows.insert(0, workflow.clone()),
        }
        self.pending = true;
        let reply = super::save(&self.runtime, workflow);
        cx.spawn(async move |this, cx| {
            let result = async { reply?.receive().await }.await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if result.is_err() {
                    this.toast(
                        Tone::Error,
                        crate::i18n::t("Could not update the automation", cx),
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
        self.menu = None;
        cx.notify();
    }

    fn edit_workflow(
        &mut self,
        id: &Arc<str>,
        change: impl FnOnce(&mut Workflow),
        cx: &mut Context<Self>,
    ) {
        let Some(mut workflow) = self.workflow_for(id) else {
            return;
        };
        change(&mut workflow);
        self.persist(workflow, cx);
    }

    fn edit_step(
        &mut self,
        workflow: &Arc<str>,
        step: &Arc<str>,
        change: impl FnOnce(&mut Step),
        cx: &mut Context<Self>,
    ) {
        let step = step.clone();
        self.edit_workflow(
            workflow,
            move |workflow| {
                if let Some(item) = workflow.steps.iter_mut().find(|item| item.id() == &step) {
                    change(item);
                }
            },
            cx,
        );
    }

    fn workflow_for(&self, id: &Arc<str>) -> Option<Workflow> {
        self.settings.workflow(id).cloned()
    }

    fn selected_workflow(&self, selection: &Selection, cx: &gpui::App) -> Option<Workflow> {
        let untitled = crate::i18n::t("Untitled automation", cx);
        match selection {
            Selection::Workflow(id) => Some(
                self.settings
                    .workflow(id)
                    .cloned()
                    .unwrap_or_else(|| Workflow::empty(Some(id.clone()), None, untitled)),
            ),
            Selection::Chat(group) => Some(
                self.settings
                    .workflows
                    .iter()
                    .find(|workflow| workflow.chat_group_id.as_ref() == Some(group))
                    .cloned()
                    .unwrap_or_else(|| Workflow::empty(None, Some(group.clone()), untitled)),
            ),
            Selection::Starter(_) => None,
        }
    }

    fn set_enabled(&mut self, workflow: Workflow, enabled: bool, cx: &mut Context<Self>) {
        let mut workflow = workflow;
        workflow.enabled = enabled;
        self.persist(workflow, cx);
    }

    fn delete(&mut self, selection: Selection, cx: &mut Context<Self>) {
        let reply = match &selection {
            Selection::Workflow(id) => super::delete(&self.runtime, Some(id.clone()), None),
            Selection::Chat(group) => super::delete(&self.runtime, None, Some(group.clone())),
            Selection::Starter(id) => {
                super::starter_command(&self.runtime, *id, StarterCommand::Remove)
            }
        };
        let message = match selection {
            Selection::Starter(_) => "Automation removed",
            _ => "Automation deleted",
        };
        self.write(
            reply,
            move |this, _, cx| {
                this.clear(&selection);
                this.toast(Tone::Success, crate::i18n::t(message, cx), cx);
            },
            cx,
        );
    }

    fn starter(&mut self, id: StarterId, command: StarterCommand, cx: &mut Context<Self>) {
        let success = match &command {
            StarterCommand::SaveDraft => Some("Automation draft saved"),
            StarterCommand::SetEnabled(true) => Some("Automation enabled"),
            StarterCommand::SetEnabled(false) => Some("Automation disabled"),
            _ => None,
        };
        let failure = match &command {
            StarterCommand::SaveDraft => "Could not save the automation draft",
            StarterCommand::SetTarget(_) | StarterCommand::SetBriefLead(_) => {
                "Could not save the automation setting"
            }
            _ => "Could not update the automation",
        };
        // The local settings update at once, without waiting for the watch.
        match &command {
            StarterCommand::SetBriefLead(lead_minutes) => {
                Arc::make_mut(&mut self.settings).set_setting_value(
                    "automation_pre_meeting_brief_config",
                    serde_json::Value::String(encode_brief_config(*lead_minutes)),
                );
            }
            StarterCommand::SetTarget(target) => {
                Arc::make_mut(&mut self.settings)
                    .set_setting_value(id.keys()[1], serde_json::Value::String(target.clone()));
            }
            _ => {}
        }
        self.pending = true;
        self.menu = None;
        let reply = super::starter_command(&self.runtime, id, command);
        cx.spawn(async move |this, cx| {
            let result = async { reply?.receive().await }.await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match (result, success) {
                    (Ok(()), Some(message)) => {
                        this.toast(Tone::Success, crate::i18n::t(message, cx), cx)
                    }
                    (Ok(()), None) => {}
                    (Err(_), _) => this.toast(Tone::Error, crate::i18n::t(failure, cx), cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn choose_folder(&mut self, target: FolderTarget, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(crate::i18n::t("Choose export folder", cx).into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path = path.to_string_lossy().into_owned();
            let _ = this.update(cx, |this, cx| match target {
                FolderTarget::Starter => this.starter(
                    StarterId::MarkdownExport,
                    StarterCommand::SetTarget(path),
                    cx,
                ),
                FolderTarget::Step(workflow, step) => this.edit_step(
                    &workflow,
                    &step,
                    |step| {
                        if let Step::Markdown { directory, .. } = step {
                            *directory = path;
                        }
                    },
                    cx,
                ),
            });
        })
        .detach();
    }

    fn toast(&mut self, tone: Tone, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        let total = if tone == Tone::Success { 3_000 } else { 5_000 };
        self.show_notice(
            Toast {
                tone,
                message: message.into(),
                remaining_ms: total,
                total_ms: total,
                paused: false,
            },
            cx,
        );
    }

    fn show_notice(&mut self, notice: Toast, cx: &mut Context<Self>) {
        const TICK: u64 = 100;
        self.notices += 1;
        let id = self.notices;
        self.notice = Some((id, notice));
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(TICK))
                    .await;
                let open = this.update(cx, |this, cx| {
                    let Some((_, toast)) =
                        this.notice.as_mut().filter(|(current, _)| *current == id)
                    else {
                        return false;
                    };
                    let (remaining, paused) = (&mut toast.remaining_ms, toast.paused);
                    if !paused {
                        *remaining = remaining.saturating_sub(TICK);
                        if *remaining == 0 {
                            this.notice = None;
                        }
                        cx.notify();
                    }
                    this.notice.is_some()
                });
                if !matches!(open, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn filename_input(
        &mut self,
        workflow: &Arc<str>,
        step: &Arc<str>,
        value: &str,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        if let Some((input, _)) = self.filenames.get(step) {
            return input.clone();
        }
        let input = cx.new(|cx| {
            let mut input = TextInput::new("{date} {title}.md", cx).inline();
            input.set_text(value.into(), cx);
            input
        });
        let (workflow, id) = (workflow.clone(), step.clone());
        let subscription = cx.subscribe(&input, move |this, input, event, cx| {
            if matches!(event, InputEvent::Changed) {
                let text = input.read(cx).buffer.text.clone();
                this.edit_step(
                    &workflow,
                    &id,
                    |step| {
                        if let Step::Markdown { options, .. } = step {
                            options
                                .get_or_insert_with(MarkdownOptions::default)
                                .filename = text;
                        }
                    },
                    cx,
                );
            }
        });
        self.filenames
            .insert(step.clone(), (input.clone(), subscription));
        input
    }

    /// The sidebar's rows in order: starters, then workflows, then chat automations.
    fn visible_items(&self, search: &str, cx: &gpui::App) -> Vec<Selection> {
        let query = search.trim().to_lowercase();
        let matches = |text: &str| query.is_empty() || text.to_lowercase().contains(&query);
        let with_workflow = self
            .settings
            .workflows
            .iter()
            .filter_map(|workflow| workflow.chat_group_id.clone())
            .collect::<Vec<_>>();
        STARTERS
            .iter()
            .filter(|starter| {
                matches(starter.title)
                    || matches(crate::i18n::t(starter.title, cx))
                    || matches(starter.description)
                    || matches(crate::i18n::t(starter.description, cx))
            })
            .map(|starter| Selection::Starter(starter.id))
            .chain(
                self.settings
                    .workflows
                    .iter()
                    .filter(|workflow| matches(&workflow.title))
                    .map(|workflow| Selection::Workflow(workflow.id.clone())),
            )
            .chain(
                self.chats
                    .iter()
                    .filter(|chat| !with_workflow.contains(&chat.id) && matches(&chat.title))
                    .map(|chat| Selection::Chat(chat.id.clone())),
            )
            .collect()
    }

    pub fn render_nav(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = theme(window);
        let search = self.search.read(cx).buffer.text.clone();
        let searching = !search.is_empty();
        let items = self.visible_items(&search, cx);
        let current = self.current();
        let starters = items
            .iter()
            .filter(|item| matches!(item, Selection::Starter(_)))
            .cloned()
            .collect::<Vec<_>>();
        let mine = items
            .iter()
            .filter(|item| !matches!(item, Selection::Starter(_)))
            .cloned()
            .collect::<Vec<_>>();
        let focused = self.search.focus_handle(cx).is_focused(window);
        let section = |title: &'static str| {
            div()
                .px_3()
                .pt_1()
                .pb_1()
                .text_xs()
                .line_height(px(16.))
                .font_weight(crate::ui::theme::MEDIUM)
                .text_color(colors.muted_foreground)
                .child(title)
        };
        div()
            .id("automations-nav")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && this.search.focus_handle(cx).is_focused(window)
                {
                    this.search
                        .update(cx, |input, cx| input.set_text(String::new(), cx));
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .pb_2()
            .child(list::sidebar_header(
                "automations-back",
                colors,
                cx.listener(|_, _, _, cx| cx.emit(AutomationsEvent::Back)),
                [
                    list::ghost_icon_button("automations-new", "PlusIcon", colors)
                        .on_click(cx.listener(|this, _, _, cx| this.create(cx)))
                        .into_any_element(),
                ],
                cx,
            ))
            .child(list::search_field(
                &self.search,
                focused,
                searching,
                colors,
                cx.listener(|this, _, _, cx| {
                    this.search
                        .update(cx, |input, cx| input.set_text(String::new(), cx));
                }),
                cx,
            ))
            .child(
                div()
                    .id("automations-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pt_1()
                    .map(|view| {
                        if items.is_empty() {
                            view.child(list::empty_list(
                                "ZapIcon",
                                if searching {
                                    crate::i18n::t("No automations found", cx)
                                } else {
                                    crate::i18n::t("No automations yet", cx)
                                },
                                colors,
                            ))
                        } else {
                            view.when(!starters.is_empty(), |view| {
                                view.child(
                                    div()
                                        .pb_2()
                                        .child(section(crate::i18n::t("Get started", cx)))
                                        .children(starters.iter().map(|item| {
                                            self.list_item(
                                                item,
                                                current.as_ref() == Some(item),
                                                colors,
                                                cx,
                                            )
                                        })),
                                )
                            })
                            .when(!mine.is_empty(), |view| {
                                view.child(
                                    div()
                                        .child(section(crate::i18n::t("My automations", cx)))
                                        .children(mine.iter().map(|item| {
                                            self.list_item(
                                                item,
                                                current.as_ref() == Some(item),
                                                colors,
                                                cx,
                                            )
                                        })),
                                )
                            })
                        }
                    }),
            )
            .when_some(self.context.clone(), |view, (position, item)| {
                view.child(self.context_menu(position, item, colors, cx))
            })
            .into_any_element()
    }

    fn list_item(
        &self,
        item: &Selection,
        selected: bool,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (key, glyph, title, subtitle): (
            SharedString,
            AnyElement,
            SharedString,
            Option<SharedString>,
        ) = match item {
            Selection::Starter(id) => (
                format!("starter-{id:?}").into(),
                starter_icon(*id, 16., false, colors),
                crate::i18n::t_shared(super::starter(*id).title, cx),
                None,
            ),
            Selection::Workflow(id) => {
                let Some(workflow) = self.settings.workflow(id) else {
                    return div().into_any_element();
                };
                (
                    format!("workflow-{id}").into(),
                    list::icon("ZapIcon", 16., colors.primary).into_any_element(),
                    workflow.localized_display_title(cx).to_owned().into(),
                    Some(crate::i18n::t_shared(
                        if workflow.enabled { "Enabled" } else { "Draft" },
                        cx,
                    )),
                )
            }
            Selection::Chat(id) => {
                let Some(chat) = self.chats.iter().find(|chat| &chat.id == id) else {
                    return div().into_any_element();
                };
                (
                    format!("chat-{id}").into(),
                    list::icon("ZapIcon", 16., colors.primary).into_any_element(),
                    chat.title.clone().into(),
                    relative(&chat.created_at).map(SharedString::from),
                )
            }
        };
        let (click, menu) = (item.clone(), item.clone());
        list::list_row(key, selected, false, colors)
            .aria_label(match &subtitle {
                Some(subtitle) => SharedString::from(format!("{title}, {subtitle}")),
                None => title.clone(),
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.select(click.clone(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.select(menu.clone(), cx);
                    this.context = Some((event.position, menu.clone()));
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .size(px(16.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(glyph),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(crate::ui::theme::MEDIUM)
                                    .child(title),
                            )
                            .when_some(subtitle, |view, subtitle| {
                                view.child(
                                    div()
                                        .mt(px(2.))
                                        .truncate()
                                        .text_xs()
                                        .line_height(px(16.))
                                        .text_color(colors.muted_foreground)
                                        .child(subtitle),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn context_menu(
        &self,
        position: Point<Pixels>,
        item: Selection,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let edit = item.clone();
        let remove_label = crate::i18n::t(
            if matches!(item, Selection::Starter(_)) {
                "Remove"
            } else {
                "Delete"
            },
            cx,
        );
        deferred(
            anchored().position(position).snap_to_window().child(
                list::context_menu(colors)
                    .id("automation-context-menu")
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.context = None;
                        cx.notify();
                    }))
                    .child(
                        list::context_item("edit", crate::i18n::t("Edit", cx), colors).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.context = None;
                                this.select(edit.clone(), cx);
                            }),
                        ),
                    )
                    .child(div().mx(px(-4.)).my_1().h(px(1.)).bg(colors.border))
                    .child(list::context_item("remove", remove_label, colors).on_click(
                        cx.listener(move |this, _, _, cx| this.delete(item.clone(), cx)),
                    )),
            ),
        )
        .with_priority(1)
        .into_any_element()
    }

    fn render_overview(&self, colors: Theme, cx: &gpui::App) -> AnyElement {
        let column = column()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(page_title(crate::i18n::t("Automations", cx)))
                    .child(description(
                        crate::i18n::t(
                            "Automate what happens before, during, or after meetings based on the conditions you choose.",
                            cx,
                        ),
                        colors,
                    )),
            )
            .child(
                div()
                    .min_h(px(224.))
                    .px_6()
                    .py_10()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .rounded(radius::XL)
                    .border_1()
                    .border_dashed()
                    .border_color(colors.border)
                    .bg(colors.muted.opacity(0.2))
                    .child(
                        div()
                            .size(px(44.))
                            .rounded(radius::LG)
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.background)
                            .child(list::icon("ZapIcon", 20., colors.muted_foreground)),
                    )
                    .child(
                        div()
                            .mt_4()
                            .text_sm()
                            .line_height(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(crate::i18n::t("No automation draft yet", cx)),
                    )
                    .child(
                        div()
                            .mt_1()
                            .max_w(px(384.))
                            .text_center()
                            .text_xs()
                            .line_height(px(19.5))
                            .text_color(colors.muted_foreground)
                            .child(crate::i18n::t(
                                "Choose a starter from the sidebar, or create a workflow and add steps.",
                                cx,
                            )),
                    ),
            );
        scroll_area("automations-overview", column).into_any_element()
    }

    /// The 48px header, then the scrolling body.
    fn details(
        &self,
        icon: AnyElement,
        title: SharedString,
        description: Option<SharedString>,
        actions: AnyElement,
        body: AnyElement,
        colors: Theme,
    ) -> AnyElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(48.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .pr_1()
                    .pl_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .size(px(28.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .line_height(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            ),
                    )
                    .child(actions),
            )
            .child(scroll_area(
                "automation-details",
                column()
                    .when_some(description, |view, text| {
                        view.child(description_text(text, colors))
                    })
                    .child(body),
            ))
            .into_any_element()
    }

    fn actions_menu(
        &self,
        label: &'static str,
        selection: Selection,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.menu == Some(Menu::Actions);
        div()
            .relative()
            .child(
                list::ghost_icon_button("automation-actions", "MoreHorizontalIcon", colors)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.toggle(Menu::Actions, cx)),
                    ),
            )
            .when(open, |view| {
                view.child(
                    div().absolute().top(px(32.)).right_0().child(
                        deferred(
                            anchored()
                                .anchor(gpui::Anchor::TopRight)
                                .snap_to_window()
                                .child(
                                    list::floating_menu(128., colors)
                                        .w_auto()
                                        .min_w(px(128.))
                                        .id("automation-actions-menu")
                                        .occlude()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .child(
                                            list::floating_menu_body(colors).child(
                                                list::menu_item(
                                                    "automation-delete",
                                                    label,
                                                    false,
                                                    false,
                                                    colors,
                                                )
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.delete(selection.clone(), cx)
                                                })),
                                            ),
                                        ),
                                ),
                        )
                        .with_priority(1),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_workflow(
        &mut self,
        selection: &Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = theme(window);
        let Some(workflow) = self.selected_workflow(selection, cx) else {
            return div().into_any_element();
        };
        let (title, description): (SharedString, Option<SharedString>) = match selection {
            Selection::Chat(group) => {
                let chat = self.chats.iter().find(|chat| &chat.id == group);
                let title = chat
                    .map(|chat| chat.title.trim().to_owned())
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| workflow.localized_display_title(cx).to_owned());
                let created = chat
                    .and_then(|chat| relative(&chat.created_at))
                    .map(|created| {
                        crate::i18n::tf("Created {createdAt}", &[("createdAt", &created)], cx)
                            .into()
                    });
                (title.into(), created)
            }
            _ => (
                workflow.localized_display_title(cx).to_owned().into(),
                Some(crate::i18n::t_shared(
                    "Add a trigger and actions. Chat on the right can help you refine the workflow.",
                    cx,
                )),
            ),
        };
        let enabled = workflow.enabled;
        let toggle = workflow.clone();
        let enable_disabled = self.pending || !workflow.ready();
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .child(if enabled {
                button(
                    "automation-disable",
                    None,
                    crate::i18n::t("Disable", cx),
                    Variant::Outline,
                    !self.pending,
                    colors,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.pending {
                        this.set_enabled(toggle.clone(), false, cx)
                    }
                }))
            } else {
                button(
                    "automation-enable",
                    Some(catalog_icons::path("ZapIcon")),
                    crate::i18n::t("Save & enable", cx),
                    Variant::Primary,
                    !enable_disabled,
                    colors,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !enable_disabled {
                        this.set_enabled(toggle.clone(), true, cx)
                    }
                }))
            })
            .child(self.actions_menu(
                crate::i18n::t("Delete automation", cx),
                selection.clone(),
                colors,
                cx,
            ))
            .into_any_element();
        let body = self.render_builder(&workflow, window, cx);
        self.details(
            list::icon("ZapIcon", 16., colors.primary).into_any_element(),
            title,
            description,
            actions,
            body,
            colors,
        )
    }

    fn render_builder(
        &mut self,
        workflow: &Workflow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = theme(window);
        let id = workflow.id.clone();
        let trigger_open = self.menu == Some(Menu::Trigger);
        let trigger_id = id.clone();
        let trigger_select = div()
            .relative()
            .w_full()
            .max_w(px(320.))
            .child(
                select_trigger(
                    "workflow-trigger",
                    crate::i18n::t_shared(workflow.trigger.label(), cx),
                    false,
                    true,
                    colors,
                )
                .aria_label(crate::i18n::t("Trigger", cx))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.toggle(Menu::Trigger, cx)),
                ),
            )
            .when(trigger_open, |view| {
                let has_brief = workflow
                    .steps
                    .iter()
                    .any(|step| step.kind() == StepType::PreMeetingBrief);
                let has_post_meeting = workflow
                    .steps
                    .iter()
                    .any(|step| step.kind() != StepType::PreMeetingBrief);
                let options = [
                    Trigger::BeforeMeeting,
                    Trigger::NoteEnhanced,
                    Trigger::MeetingCompleted,
                ]
                .into_iter()
                .map(|trigger| {
                    let id = trigger_id.clone();
                    SelectOption {
                        key: trigger.key().into(),
                        label: crate::i18n::t_shared(trigger.label(), cx),
                        selected: workflow.trigger == trigger,
                        enabled: match trigger {
                            Trigger::BeforeMeeting => !has_post_meeting,
                            Trigger::NoteEnhanced => !has_brief,
                            Trigger::MeetingCompleted => !has_brief,
                        },
                        on_select: Box::new(cx.listener(move |this, _, _, cx| {
                            this.edit_workflow(&id, |workflow| workflow.trigger = trigger, cx)
                        })),
                    }
                })
                .collect();
                view.child(select_menu(options, Some(320.), colors))
            });
        let mut cards = vec![workflow_card(
            WorkflowCardKind::Trigger,
            crate::i18n::t_shared("When this happens", cx),
            crate::i18n::t("Trigger", cx),
            true,
            None,
            trigger_select.into_any_element(),
            colors,
            cx,
        )];
        for (index, step) in workflow.steps.iter().enumerate() {
            let remove = {
                let (id, step) = (id.clone(), step.id().clone());
                button_ghost_icon(&format!("remove-step-{index}"), colors).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let step = step.clone();
                        this.edit_workflow(
                            &id,
                            |workflow| workflow.steps.retain(|item| item.id() != &step),
                            cx,
                        )
                    },
                ))
            };
            let content = self.render_step(workflow, step, window, cx);
            cards.push(
                div()
                    .child(arrow(colors))
                    .child(workflow_card(
                        WorkflowCardKind::Action,
                        format!("Then {}", index + 1).into(),
                        crate::i18n::t("Action", cx),
                        step.ready(),
                        Some(remove.into_any_element()),
                        content,
                        colors,
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        cards.push(arrow(colors));
        cards.push(self.render_add_step(workflow, colors, cx));
        div()
            .rounded(radius::XL)
            .overflow_hidden()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .child(
                div()
                    .px_5()
                    .py_4()
                    .border_b_1()
                    .border_color(colors.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .line_height(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(crate::i18n::t("Workflow", cx)),
                            )
                            .child(badge(
                                crate::i18n::t(
                                    if workflow.enabled { "Enabled" } else { "Draft" },
                                    cx,
                                ),
                                false,
                                colors,
                            )),
                    )
                    .child(
                        div()
                            .mt_1()
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(colors.muted_foreground)
                            .child(crate::i18n::t("Add a trigger, then stack actions.", cx)),
                    ),
            )
            .child(div().p_5().flex().flex_col().gap_2().children(cards))
            .child(
                div()
                    .px_5()
                    .py_4()
                    .border_t_1()
                    .border_color(colors.border)
                    .when(!workflow.ready(), |view| {
                        view.child(
                            div()
                                .text_xs()
                                .line_height(px(16.))
                                .text_color(colors.muted_foreground)
                                .child(crate::i18n::t(
                                    "Add at least one configured action before enabling.",
                                    cx,
                                )),
                        )
                    })
                    .children(last_run_line(workflow.last_run.as_ref(), colors, cx)),
            )
            .into_any_element()
    }

    fn render_add_step(
        &self,
        workflow: &Workflow,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.menu == Some(Menu::AddStep);
        let id = workflow.id.clone();
        let before_meeting = workflow.trigger == Trigger::BeforeMeeting;
        let add_step = crate::i18n::t_resolved("Add step", cx);
        div()
            .p_4()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .rounded(radius::LG)
            .border_1()
            .border_dashed()
            .border_color(colors.border)
            .bg(colors.muted.opacity(0.2))
            .child(
                div()
                    .child(
                        div()
                            .text_sm()
                            .line_height(px(20.))
                            .font_weight(crate::ui::theme::MEDIUM)
                            .child(crate::i18n::t("Add an action", cx)),
                    )
                    .child(
                        div()
                            .mt_1()
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(colors.muted_foreground)
                            .child(crate::i18n::t(
                                "Stack another destination. Steps run top to bottom.",
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .relative()
                    .w(px(176.))
                    .flex_shrink_0()
                    .child(
                        div()
                            .id("add-step")
                            .a11y_button(add_step.text)
                            .a11y_language(add_step.locale)
                            .h(px(32.))
                            .w_full()
                            .px_3()
                            .rounded(radius::CONTROL)
                            .flex()
                            .items_center()
                            .justify_between()
                            .border_1()
                            .border_color(colors.input)
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .cursor_pointer()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(list::icon("PlusIcon", 12., colors.muted_foreground))
                                    .child(add_step.text),
                            )
                            .child(caret(colors))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.toggle(Menu::AddStep, cx)),
                            ),
                    )
                    .when(open, |view| {
                        let options = StepType::ALL
                            .into_iter()
                            .map(|kind| {
                                let id = id.clone();
                                SelectOption {
                                    key: format!("{kind:?}").into(),
                                    label: crate::i18n::t_shared(kind.short_label(), cx),
                                    selected: false,
                                    enabled: match kind {
                                        StepType::PreMeetingBrief => before_meeting,
                                        StepType::Markdown => !before_meeting,
                                    },
                                    on_select: Box::new(cx.listener(move |this, _, _, cx| {
                                        this.edit_workflow(
                                            &id,
                                            |workflow| workflow.steps.push(Step::new(kind)),
                                            cx,
                                        )
                                    })),
                                }
                            })
                            .collect();
                        view.child(select_menu(options, Some(176.), colors))
                    }),
            )
            .into_any_element()
    }

    fn render_step(
        &mut self,
        workflow: &Workflow,
        step: &Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = theme(window);
        let (workflow_id, step_id) = (workflow.id.clone(), step.id().clone());
        let open = self.menu == Some(Menu::StepType(step_id.clone()));
        let before_meeting = workflow.trigger == Trigger::BeforeMeeting;
        let kind_select = div()
            .relative()
            .w_full()
            .max_w(px(320.))
            .child(
                select_trigger(
                    ElementId::Name(format!("step-type-{step_id}").into()),
                    crate::i18n::t_shared(step.kind().label(), cx),
                    false,
                    true,
                    colors,
                )
                .aria_label("Step")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener({
                        let step_id = step_id.clone();
                        move |this, _, _, cx| this.toggle(Menu::StepType(step_id.clone()), cx)
                    }),
                ),
            )
            .when(open, |view| {
                let options = StepType::ALL
                    .into_iter()
                    .map(|kind| {
                        let (workflow_id, step_id) = (workflow_id.clone(), step_id.clone());
                        SelectOption {
                            key: format!("{kind:?}").into(),
                            label: crate::i18n::t_shared(kind.label(), cx),
                            selected: step.kind() == kind,
                            enabled: match kind {
                                StepType::PreMeetingBrief => before_meeting,
                                StepType::Markdown => !before_meeting,
                            },
                            on_select: Box::new(cx.listener(move |this, _, _, cx| {
                                this.filenames.remove(&step_id);
                                this.edit_step(
                                    &workflow_id,
                                    &step_id,
                                    |step| *step = Step::new(kind),
                                    cx,
                                )
                            })),
                        }
                    })
                    .collect();
                view.child(select_menu(options, Some(320.), colors))
            });
        let config = self.render_step_config(Some(workflow), step, window, cx);
        div()
            .child(kind_select)
            .child(div().mt_3().child(config))
            .into_any_element()
    }

    /// A workflow step's config, or a starter's config when `workflow` is `None`.
    fn render_step_config(
        &mut self,
        workflow: Option<&Workflow>,
        step: &Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = theme(window);
        let workflow_id = workflow.map(|workflow| workflow.id.clone());
        let step_id = step.id().clone();
        match step {
            Step::Brief { lead_minutes, .. } => {
                self.brief_config(*lead_minutes, workflow_id, step_id, window, cx)
            }
            Step::Markdown {
                directory, options, ..
            } => {
                let options = options.clone().unwrap_or_default();
                let target = match &workflow_id {
                    Some(workflow) => FolderTarget::Step(workflow.clone(), step_id.clone()),
                    None => FolderTarget::Starter,
                };
                let folder = self.folder_row(directory, target, colors, cx);
                let Some(workflow_id) = workflow_id else {
                    return folder;
                };
                let filename = self.filename_input(&workflow_id, &step_id, &options.filename, cx);
                div()
                    .child(folder)
                    .child(self.markdown_options(
                        &workflow_id,
                        &step_id,
                        &options,
                        filename,
                        colors,
                        cx,
                    ))
                    .into_any_element()
            }
        }
    }

    fn folder_row(
        &self,
        directory: &str,
        target: FolderTarget,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let directory = directory.trim();
        config_row(
            crate::i18n::t("Export folder", cx),
            if directory.is_empty() {
                crate::i18n::t_shared("No folder selected yet.", cx)
            } else {
                directory.to_owned().into()
            },
            Some(
                button(
                    "choose-folder",
                    Some(assets::path("FolderOpenIcon").into()),
                    crate::i18n::t("Choose folder", cx),
                    Variant::Outline,
                    true,
                    colors,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.choose_folder(target.clone(), cx)))
                .into_any_element(),
            ),
            colors,
        )
    }

    fn markdown_options(
        &self,
        workflow: &Arc<str>,
        step: &Arc<str>,
        options: &MarkdownOptions,
        filename: Entity<TextInput>,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let field = |label: &'static str,
                     checked: bool,
                     apply: fn(&mut MarkdownOptions, bool),
                     cx: &mut Context<Self>| {
            let (workflow, step) = (workflow.clone(), step.clone());
            div()
                .id(label)
                .flex()
                .items_center()
                .gap(px(6.))
                .text_xs()
                .line_height(px(16.))
                .cursor_pointer()
                .child(checkbox(checked, colors))
                .child(crate::i18n::t(label, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit_step(
                        &workflow,
                        &step,
                        |step| {
                            if let Step::Markdown { options, .. } = step {
                                apply(
                                    options.get_or_insert_with(MarkdownOptions::default),
                                    !checked,
                                );
                            }
                        },
                        cx,
                    )
                }))
        };
        let label = |text: &'static str| {
            div()
                .text_xs()
                .line_height(px(16.))
                .font_weight(crate::ui::theme::MEDIUM)
                .child(text)
        };
        let mono = crate::ui::theme::monospace_font(cx);
        let code = |text: &'static str| div().font_family(mono.clone()).child(text);
        div()
            .mt_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                // A fieldset's legend sits outside its flex gap.
                div()
                    .child(label(crate::i18n::t("Include", cx)).mb_2())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_x_4()
                                    .gap_y_2()
                                    .child(field("Memo", options.memo, |o, v| o.memo = v, cx))
                                    .child(field(
                                        "Summary",
                                        options.summary,
                                        |o, v| o.summary = v,
                                        cx,
                                    ))
                                    .child(field(
                                        "Transcript",
                                        options.transcript,
                                        |o, v| o.transcript = v,
                                        cx,
                                    ))
                                    .child(field(
                                        "Collect action items",
                                        options.action_items,
                                        |o, v| o.action_items = v,
                                        cx,
                                    )),
                            )
                            .when(!options.has_content(), |view| {
                                view.child(
                                    div()
                                        .text_xs()
                                        .line_height(px(16.))
                                        .text_color(colors.destructive)
                                        .child(crate::i18n::t(
                                            "Choose at least one section to export.",
                                            cx,
                                        )),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label(crate::i18n::t("Filename", cx)))
                    .child(
                        div()
                            .h(px(32.))
                            .w_full()
                            .px_3()
                            .rounded(radius::CONTROL)
                            .flex()
                            .items_center()
                            .border_1()
                            .border_color(colors.input)
                            .text_sm()
                            .child(filename),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(colors.muted_foreground)
                            .child(crate::i18n::t(
                                "Leave blank to use the meeting date and title.",
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x_4()
                            .gap_y_1()
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(colors.muted_foreground)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(code("{title}"))
                                    .child(crate::i18n::t("Session title", cx)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(code("{date}"))
                                    .child(crate::i18n::t("Date", cx)),
                            ),
                    ),
            )
            .child(
                div().flex().flex_col().gap_2().child(
                    field(
                        "Include meeting ID",
                        options.id_suffix,
                        |o, v| o.id_suffix = v,
                        cx,
                    )
                    .child(code("[a1b2c3d4]").text_color(colors.muted_foreground)),
                ),
            )
            .into_any_element()
    }

    fn brief_config(
        &mut self,
        lead_minutes: u32,
        workflow: Option<Arc<str>>,
        step: Arc<str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = theme(window);
        let menu_key: Arc<str> = workflow
            .as_ref()
            .map_or_else(|| STARTER_MENU.into(), |_| step.clone());
        let lead_open = self.menu == Some(Menu::BriefLead(menu_key.clone()));
        let apply_lead = Arc::new({
            let workflow = workflow.clone();
            let step = step.clone();
            move |this: &mut Self, next_lead: u32, cx: &mut Context<Self>| match &workflow {
                Some(workflow) => this.edit_step(
                    workflow,
                    &step,
                    |step| {
                        if let Step::Brief { lead_minutes, .. } = step {
                            *lead_minutes = next_lead;
                        }
                    },
                    cx,
                ),
                None => this.starter(
                    StarterId::PreMeetingBrief,
                    StarterCommand::SetBriefLead(next_lead),
                    cx,
                ),
            }
        });
        let lead_label: SharedString = crate::i18n::tf(
            "{0} minutes before start",
            &[("0", &lead_minutes.to_string())],
            cx,
        )
        .into();
        let when_label = crate::i18n::t("When to generate", cx);

        let lead_select = div()
            .relative()
            .w(px(208.))
            .child(
                select_trigger(
                    ElementId::Name(format!("brief-lead-{menu_key}").into()),
                    lead_label.clone(),
                    false,
                    true,
                    colors,
                )
                .aria_label(when_label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener({
                        let menu_key = menu_key.clone();
                        move |this, _, _, cx| this.toggle(Menu::BriefLead(menu_key.clone()), cx)
                    }),
                ),
            )
            .when(lead_open, |view| {
                let options = BRIEF_LEAD_OPTIONS
                    .into_iter()
                    .map(|minutes| {
                        let apply_lead = apply_lead.clone();
                        SelectOption {
                            key: format!("lead-{minutes}").into(),
                            label: crate::i18n::tf(
                                "{0} minutes before start",
                                &[("0", &minutes.to_string())],
                                cx,
                            )
                            .into(),
                            selected: lead_minutes == minutes,
                            enabled: true,
                            on_select: Box::new(
                                cx.listener(move |this, _, _, cx| apply_lead(this, minutes, cx)),
                            ),
                        }
                    })
                    .collect();
                view.child(select_menu(options, Some(208.), colors))
            })
            .into_any_element();

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(config_row(
                when_label,
                lead_label,
                Some(lead_select),
                colors,
            ))
            .into_any_element()
    }

    /// The details of a starter automation.
    fn render_starter(
        &mut self,
        id: StarterId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = theme(window);
        let starter = super::starter(id);
        let enabled = self.settings.starter_enabled(id);
        let ready = self.settings.starter_ready(id);
        let pending = self.pending;
        let enable_blocked = pending || !ready;
        let header = div()
            .px_5()
            .py_4()
            .flex()
            .flex_wrap()
            .items_start()
            .justify_between()
            .gap_3()
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(list::icon("ZapIcon", 17., colors.primary))
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .line_height(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(crate::i18n::t(starter.title, cx)),
                            )
                            .child(badge(
                                crate::i18n::t(if enabled { "Enabled" } else { "Draft" }, cx),
                                false,
                                colors,
                            )),
                    )
                    .child(
                        div()
                            .mt_1()
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(colors.muted_foreground)
                            .child(crate::i18n::t("Steps run from top to bottom.", cx)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        button(
                            "starter-preview",
                            Some(assets::path("EyeIcon").into()),
                            crate::i18n::t(
                                if self.show_preview {
                                    "Hide preview"
                                } else {
                                    "Preview"
                                },
                                cx,
                            ),
                            Variant::Outline,
                            true,
                            colors,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_preview = !this.show_preview;
                            cx.notify();
                        })),
                    )
                    .child(button(
                        "starter-test",
                        Some(assets::path("PlayIcon").into()),
                        crate::i18n::t("Test", cx),
                        Variant::Outline,
                        false,
                        colors,
                    ))
                    .child(
                        button(
                            "starter-save",
                            Some(assets::path("FloppyDiskIcon").into()),
                            crate::i18n::t("Save draft", cx),
                            Variant::Primary,
                            !pending,
                            colors,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.pending {
                                this.starter(id, StarterCommand::SaveDraft, cx);
                            }
                        })),
                    )
                    .child(if enabled {
                        button(
                            "starter-disable",
                            None,
                            crate::i18n::t("Disable", cx),
                            Variant::Outline,
                            !pending,
                            colors,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.pending {
                                this.starter(id, StarterCommand::SetEnabled(false), cx);
                            }
                        }))
                    } else {
                        button(
                            "starter-enable",
                            Some(catalog_icons::path("ZapIcon")),
                            crate::i18n::t("Save & enable", cx),
                            Variant::Primary,
                            !enable_blocked,
                            colors,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !enable_blocked {
                                this.starter(id, StarterCommand::SetEnabled(true), cx);
                            }
                        }))
                    }),
            );
        let mut steps = Vec::new();
        for (index, (kind, title, detail)) in starter.steps.iter().enumerate() {
            let (bg, fg) = step_colors(
                match kind {
                    StepKind::Trigger => WorkflowCardKind::Trigger,
                    StepKind::Ai => WorkflowCardKind::Ai,
                    StepKind::Action => WorkflowCardKind::Action,
                },
                colors,
            );
            steps.push(
                div()
                    .p_4()
                    .flex()
                    .items_start()
                    .gap_3()
                    .rounded(radius::LG)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.card)
                    .child(
                        div()
                            .mt(px(2.))
                            .size(px(28.))
                            .rounded(radius::LG)
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(bg)
                            .text_color(fg)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .map(|badge| {
                                if *kind == StepKind::Ai {
                                    badge.child(list::icon("SparkleIcon", 13., fg))
                                } else {
                                    badge.child(format!("{}", index + 1))
                                }
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .line_height(px(20.))
                                            .font_weight(crate::ui::theme::MEDIUM)
                                            .child(crate::i18n::t(title, cx)),
                                    )
                                    .child(badge(
                                        crate::i18n::t(
                                            match kind {
                                                StepKind::Ai => "AI step",
                                                StepKind::Trigger => "Trigger",
                                                StepKind::Action => "Action",
                                            },
                                            cx,
                                        ),
                                        true,
                                        colors,
                                    )),
                            )
                            .child(
                                div()
                                    .mt_1()
                                    .text_xs()
                                    .line_height(px(19.5))
                                    .text_color(colors.muted_foreground)
                                    .child(crate::i18n::t(detail, cx)),
                            ),
                    ),
            );
        }
        let count = steps.len();
        let steps = steps.into_iter().enumerate().map(|(index, card)| {
            div()
                .child(card)
                .when(index + 1 < count, |view| view.child(arrow(colors)))
        });
        let step = match id {
            StarterId::PreMeetingBrief => Step::Brief {
                id: STARTER_MENU.into(),
                lead_minutes: self.settings.brief_starter_lead(),
            },
            StarterId::MarkdownExport => Step::Markdown {
                id: STARTER_MENU.into(),
                directory: self.settings.text(id.keys()[1]).to_owned(),
                options: None,
            },
        };
        let config = self.render_step_config(None, &step, window, cx);
        let last_run = self.settings.starter_last_run(id);
        let section = div()
            .rounded(radius::XL)
            .overflow_hidden()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .child(header)
            .child(div().p_5().flex().flex_col().gap_2().children(steps))
            .child(
                div()
                    .px_5()
                    .py_4()
                    .border_t_1()
                    .border_color(colors.border)
                    .child(config)
                    .children(last_run_line(last_run.as_ref(), colors, cx)),
            )
            .when(self.show_preview, |view| {
                view.child(
                    div()
                        .px_5()
                        .py_4()
                        .border_t_1()
                        .border_color(colors.border)
                        .bg(colors.muted.opacity(0.35))
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .gap_3()
                                .child(
                                    svg()
                                        .path(assets::path("EyeIcon"))
                                        .mt(px(2.))
                                        .size(px(15.))
                                        .flex_shrink_0()
                                        .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .child(
                                            div()
                                                .text_xs()
                                                .line_height(px(16.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(crate::i18n::t("Expected output", cx)),
                                        )
                                        .child(
                                            div()
                                                .mt_1()
                                                .text_xs()
                                                .line_height(px(19.5))
                                                .text_color(colors.muted_foreground)
                                                .child(crate::i18n::t(starter.preview, cx)),
                                        ),
                                ),
                        ),
                )
            });
        let actions = self.actions_menu(
            crate::i18n::t("Remove automation", cx),
            Selection::Starter(id),
            colors,
            cx,
        );
        self.details(
            starter_icon(id, 16., true, colors),
            crate::i18n::t_shared(starter.title, cx),
            Some(crate::i18n::t_shared(starter.description, cx)),
            actions,
            section.into_any_element(),
            colors,
        )
    }

    fn render_notice(&self, colors: Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (_, toast) = self.notice.as_ref()?;
        let pause = cx.listener(|this, _, _, cx| {
            if let Some((_, toast)) = &mut this.notice {
                toast.paused = !toast.paused;
            }
            cx.notify();
        });
        Some(toast.render(pause, colors, cx))
    }
}

#[derive(Clone)]
enum FolderTarget {
    Starter,
    Step(Arc<str>, Arc<str>),
}

impl Toast {
    fn render(
        &self,
        on_pause: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
        colors: Theme,
        cx: &gpui::App,
    ) -> AnyElement {
        let (icon, color, bar): (SharedString, Hsla, Hsla) = match self.tone {
            Tone::Success => (
                "product/CheckmarkCircle02Icon.svg".into(),
                colors.success,
                colors.success,
            ),
            Tone::Error => (
                catalog_icons::path("AlertCircleIcon"),
                colors.destructive,
                colors.destructive,
            ),
        };
        let seconds = self.remaining_ms.div_ceil(1000);
        let progress = self.remaining_ms as f32 / self.total_ms.max(1) as f32;
        deferred(
            div()
                .id("app-toast")
                .absolute()
                .bottom(px(16.))
                .right(px(16.))
                .w(px(320.))
                .rounded(radius::XL)
                .overflow_hidden()
                .border_1()
                .border_color(colors.border.opacity(0.7))
                .bg(colors.popover)
                .text_color(colors.popover_foreground)
                .occlude()
                .child(
                    div()
                        .min_h(px(44.))
                        .px(px(10.))
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .size(px(32.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(svg().path(icon).size(px(16.)).text_color(color)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(13.))
                                .line_height(px(20.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(self.message.clone()),
                        ),
                )
                .child(
                    div()
                        .id("toast-timer")
                        .relative()
                        .min_h(px(32.))
                        .px(px(10.))
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .border_t_1()
                        .border_color(colors.border.opacity(0.6))
                        .bg(colors.muted.opacity(0.5))
                        .text_size(px(11.))
                        .text_color(colors.muted_foreground)
                        .cursor_pointer()
                        .hover(|style| style.bg(colors.muted))
                        .on_click(on_pause)
                        .child(
                            div()
                                .flex()
                                .gap(px(3.))
                                .child(if self.paused {
                                    "Timer paused"
                                } else {
                                    "Closing in"
                                })
                                .child(
                                    div()
                                        .text_color(colors.foreground)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(seconds.to_string()),
                                )
                                .child(if seconds == 1 { "second" } else { "seconds" }),
                        )
                        .child(
                            div()
                                .text_color(colors.foreground)
                                .font_weight(crate::ui::theme::MEDIUM)
                                .child(crate::i18n::t(
                                    if self.paused { "Resume" } else { "Pause" },
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .bottom_0()
                                .h(px(2.))
                                .w(gpui::relative(progress))
                                .bg(bar),
                        ),
                ),
        )
        .with_priority(1)
        .into_any_element()
    }
}

impl Drop for AutomationsView {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Render for AutomationsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let current = self.current();
        let content = match &current {
            None => self.render_overview(colors, cx),
            Some(Selection::Starter(id)) => self.render_starter(*id, window, cx),
            Some(selection) => self.render_workflow(selection, window, cx),
        };
        let notice = self.render_notice(colors, cx);
        div()
            .id("automations")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(is_dark(window), |view| view.bg(colors.accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.menu.is_some() {
                        this.menu = None;
                        cx.notify();
                    }
                }),
            )
            .child(content)
            .children(notice)
    }
}

/// A padded vertical scroll area around the centered `column`.
fn scroll_area(id: &'static str, column: Div) -> Div {
    div().flex_1().min_h_0().w_full().child(
        div()
            .id(id)
            .size_full()
            .overflow_y_scroll()
            .px_6()
            .pt_3()
            .pb_8()
            .child(column),
    )
}

fn column() -> Div {
    div()
        .mx_auto()
        .w_full()
        .max_w(px(1024.))
        .flex()
        .flex_col()
        .gap_6()
}

fn description(text: &'static str, colors: Theme) -> Div {
    description_text(text.into(), colors)
}

fn description_text(text: SharedString, colors: Theme) -> Div {
    div()
        .max_w(px(672.))
        .text_sm()
        .line_height(px(22.75))
        .text_color(colors.muted_foreground)
        .child(text)
}

/// A starter's mark. The Markdown mark is wide; the 16px sidebar box squeezes it.
fn starter_icon(id: StarterId, size: f32, header: bool, colors: Theme) -> AnyElement {
    match id {
        StarterId::PreMeetingBrief => svg()
            .path(catalog_icons::path("SparkleIcon"))
            .size(px(size))
            .flex_shrink_0()
            .text_color(colors.primary)
            .into_any_element(),
        StarterId::MarkdownExport => {
            let width = if header { size * 208. / 128. } else { size };
            svg()
                .path(assets::path("MarkdownMark"))
                .w(px(width))
                .h(px(width * 128. / 208.))
                .flex_shrink_0()
                .text_color(colors.foreground)
                .into_any_element()
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Variant {
    Primary,
    Outline,
}

/// A small button, with an optional 14px leading icon.
fn button(
    id: impl Into<ElementId>,
    icon: Option<SharedString>,
    label: impl Into<SharedString>,
    variant: Variant,
    enabled: bool,
    colors: Theme,
) -> Stateful<Div> {
    let foreground = match variant {
        Variant::Primary => colors.primary_foreground,
        Variant::Outline => colors.foreground,
    };
    div()
        .id(id)
        .h(px(28.))
        .px_3()
        .rounded(radius::CONTROL)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .text_xs()
        .line_height(px(16.))
        .font_weight(crate::ui::theme::MEDIUM)
        .whitespace_nowrap()
        .text_color(foreground)
        .map(|button| match variant {
            Variant::Primary => button.bg(colors.primary),
            // Enabled buttons draw their smooth-corner border inside the padding; disabled
            // ones fall back to the plain border.
            Variant::Outline => button
                .when(enabled, |button| button.px(px(11.)))
                .border_1()
                .border_color(colors.input)
                .bg(colors.background),
        })
        .when_some(icon, |button, icon| {
            button.child(
                svg()
                    .path(icon)
                    .size(px(14.))
                    .flex_shrink_0()
                    .text_color(foreground),
            )
        })
        .child(label.into())
        .map(|button| {
            if !enabled {
                button.opacity(0.5).cursor_not_allowed()
            } else {
                button.cursor_pointer().hover(move |style| match variant {
                    Variant::Primary => style.bg(colors.primary.opacity(0.9)),
                    Variant::Outline => style.bg(colors.accent),
                })
            }
        })
}

fn button_ghost_icon(id: &str, colors: Theme) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.to_owned().into()))
        .ml_auto()
        .size(px(28.))
        .rounded(radius::CONTROL)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|style| style.bg(colors.accent))
        .child(
            svg()
                .path(assets::path("TrashIcon"))
                .size(px(13.))
                .text_color(colors.muted_foreground),
        )
}

/// An outline badge; `small` is the smaller size. Smooth corners draw the
/// border inside the padding box.
fn badge(label: &'static str, small: bool, colors: Theme) -> Div {
    div()
        .flex_shrink_0()
        .px(px(if small { 7. } else { 9. }))
        .py(px(1.))
        .rounded(radius::ROUND)
        .border_1()
        .border_color(colors.border)
        .text_xs()
        .line_height(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.foreground)
        .child(label)
}

fn caret(colors: Theme) -> gpui::Svg {
    svg()
        .path(assets::path("ArrowDown01Icon"))
        .size(px(16.))
        .mr(px(-4.))
        .flex_shrink_0()
        .text_color(colors.foreground.opacity(0.5))
}

/// A compact select trigger.
fn select_trigger(
    id: impl Into<ElementId>,
    label: SharedString,
    placeholder: bool,
    enabled: bool,
    colors: Theme,
) -> Stateful<Div> {
    // Callers name it after the field it sits under.
    div()
        .id(id)
        .role(gpui::Role::ComboBox)
        .aria_value(label.clone())
        .a11y_disabled(!enabled)
        .a11y_pointer_press()
        .h(px(32.))
        .w_full()
        .px_3()
        .rounded(radius::CONTROL)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .border_1()
        .border_color(colors.input)
        .text_xs()
        .child(
            div()
                .min_w_0()
                .truncate()
                .when(placeholder, |view| view.text_color(colors.muted_foreground))
                .child(label),
        )
        .child(caret(colors))
        .map(|trigger| {
            if enabled {
                trigger.cursor_pointer()
            } else {
                trigger.opacity(0.5).cursor_not_allowed()
            }
        })
}

type Handler = Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App)>;

struct SelectOption {
    key: SharedString,
    label: SharedString,
    selected: bool,
    enabled: bool,
    on_select: Handler,
}

/// A select's menu under its trigger: at least the trigger's width.
fn select_menu(options: Vec<SelectOption>, width: Option<f32>, colors: Theme) -> AnyElement {
    dropdown(
        div()
            .id("select-menu")
            .mt_1()
            .min_w(px(width.unwrap_or(128.).max(128.)))
            .p_1()
            .rounded(radius::LG)
            .flex()
            .flex_col()
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(options.into_iter().map(|option| {
                div()
                    .id(ElementId::Name(option.key))
                    .relative()
                    .w_full()
                    .py(px(6.))
                    .pl_3()
                    .pr(px(36.))
                    .rounded(radius::CONTROL)
                    .text_sm()
                    .line_height(px(20.))
                    .whitespace_nowrap()
                    // The selected item is highlighted when the menu opens.
                    .when(option.selected, |item| item.bg(colors.accent))
                    .map(|item| {
                        if option.enabled {
                            item.cursor_pointer()
                                .hover(|style| style.bg(colors.accent))
                                .on_click(option.on_select)
                        } else {
                            item.opacity(0.5)
                        }
                    })
                    .child(option.label)
                    .when(option.selected, |item| {
                        item.child(
                            div()
                                .absolute()
                                .right_3()
                                .top_0()
                                .bottom_0()
                                .flex()
                                .items_center()
                                .child(list::icon("CheckIcon", 16., colors.foreground)),
                        )
                    })
            })),
    )
    .into_any_element()
}

/// Places `menu` directly under the element it is attached to, above all other content.
fn dropdown(menu: impl IntoElement) -> Div {
    div()
        .absolute()
        .top_full()
        .left_0()
        .child(deferred(anchored().snap_to_window_with_margin(px(8.)).child(menu)).with_priority(1))
}

/// Matches `controls::page_title`: a Newsreader headline.
fn page_title(title: &'static str) -> Div {
    div()
        .font_family(crate::ui::theme::SERIF)
        .text_size(px(30.))
        .line_height(px(34.))
        .font_weight(crate::ui::theme::SERIF_WEIGHT)
        .child(title)
}

/// The native checkbox in `accent-primary`.
fn checkbox(checked: bool, colors: Theme) -> Div {
    div()
        .size(px(13.))
        .rounded(radius::SM)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .map(|box_| {
            if checked {
                box_.bg(colors.primary).child(list::icon(
                    "CheckIconBold",
                    11.,
                    colors.primary_foreground,
                ))
            } else {
                box_.border_1()
                    .border_color(colors.input)
                    .bg(colors.background)
            }
        })
}

fn config_row(
    title: &'static str,
    value: SharedString,
    control: Option<AnyElement>,
    colors: Theme,
) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .min_w_0()
                .child(
                    div()
                        .text_xs()
                        .line_height(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .mt_1()
                        .truncate()
                        .text_xs()
                        .line_height(px(16.))
                        .text_color(colors.muted_foreground)
                        .child(value),
                ),
        )
        .children(control)
        .into_any_element()
}

fn arrow(colors: Theme) -> AnyElement {
    div()
        .h(px(24.))
        .pl_6()
        .flex()
        .items_center()
        .child(
            svg()
                .path(assets::path("ArrowRight02Icon"))
                .size(px(13.))
                .with_transformation(Transformation::rotate(percentage(0.25)))
                .text_color(colors.muted_foreground),
        )
        .into_any_element()
}

#[derive(Clone, Copy, PartialEq)]
enum WorkflowCardKind {
    Trigger,
    Ai,
    Action,
}

/// A step badge's tint and text: amber triggers, accent AI steps and actions.
fn step_colors(kind: WorkflowCardKind, colors: Theme) -> (Hsla, Hsla) {
    let color = match kind {
        WorkflowCardKind::Trigger => colors.warning,
        WorkflowCardKind::Ai | WorkflowCardKind::Action => colors.primary,
    };
    (color.opacity(0.15), color)
}

/// A workflow card: the trigger ("1") or an action ("+") with its badges and content.
#[allow(clippy::too_many_arguments)]
fn workflow_card(
    kind: WorkflowCardKind,
    title: SharedString,
    label: &'static str,
    ready: bool,
    remove: Option<AnyElement>,
    content: AnyElement,
    colors: Theme,
    cx: &gpui::App,
) -> AnyElement {
    let (bg, fg) = step_colors(kind, colors);
    div()
        .p_4()
        .flex()
        .items_start()
        .gap_3()
        .rounded(radius::LG)
        .border_1()
        .border_color(colors.border)
        .bg(colors.card)
        .child(
            div()
                .mt(px(2.))
                .size(px(28.))
                .rounded(radius::LG)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(bg)
                .text_color(fg)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .child(if kind == WorkflowCardKind::Trigger {
                    "1"
                } else {
                    "+"
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .line_height(px(20.))
                                .font_weight(crate::ui::theme::MEDIUM)
                                .child(title),
                        )
                        .child(badge(label, true, colors))
                        .when(!ready, |view| {
                            view.child(badge(crate::i18n::t("Needs setup", cx), true, colors))
                        })
                        .children(remove),
                )
                .child(div().mt_3().child(content)),
        )
        .into_any_element()
}

/// The automation's last run line.
fn last_run_line(
    run: Option<&super::RunRecord>,
    colors: Theme,
    cx: &gpui::App,
) -> Option<AnyElement> {
    let run = run?;
    let when = relative(&run.at).unwrap_or_default();
    Some(
        div()
            .mt_3()
            .truncate()
            .text_xs()
            .line_height(px(16.))
            .text_color(if run.success {
                colors.muted_foreground
            } else {
                colors.destructive
            })
            .child(if run.success {
                crate::i18n::tf(
                    "Last run {relative}. {0}",
                    &[("relative", &when), ("0", run.detail.as_ref())],
                    cx,
                )
            } else {
                crate::i18n::tf(
                    "Last run failed {relative}. {0}",
                    &[("relative", &when), ("0", run.detail.as_ref())],
                    cx,
                )
            })
            .into_any_element(),
    )
}

/// How long ago `at` was, in words.
fn relative(at: &str) -> Option<String> {
    let at = DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc);
    Some(crate::chat::state::distance_to_now(at, Utc::now()))
}
