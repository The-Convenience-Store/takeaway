//! Settings › Imports: bring meetings in from other apps' export files.

use std::{collections::HashMap, path::PathBuf, time::Duration};

use desktop_runtime::RuntimeHandle;
use gpui::{
    Animation, AnimationExt, AnyElement, App, ClickEvent, Context, Div, ElementId, Hsla, Render,
    SharedString, Transformation, Window, div, img, percentage, prelude::*, px,
};

use super::imports::{self, ImportResult, ImportRun, Provider};
use crate::i18n;
use crate::ui::a11y::Accessible;
use crate::{
    product::controls::{self, icon},
    ui::theme::{MEDIUM, Theme, radius, theme},
};

enum Detection {
    Loading,
    Ready(Vec<&'static Provider>),
    Failed(String),
}

#[derive(Default)]
struct Row {
    open: bool,
    importing: bool,
    result: Option<ImportResult>,
    error: Option<String>,
}

pub struct ImportsView {
    runtime: RuntimeHandle,
    detection: Detection,
    history: Vec<ImportRun>,
    rows: HashMap<&'static str, Row>,
}

impl ImportsView {
    pub fn new(runtime: RuntimeHandle, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            runtime,
            detection: Detection::Loading,
            history: Vec::new(),
            rows: HashMap::new(),
        };
        this.detect(cx);
        this.load_history(cx);
        this
    }

    fn detect(&mut self, cx: &mut Context<Self>) {
        let apps = imports::installed_apps(cx);
        let detection = cx.background_executor().spawn(async move { apps.list() });
        cx.spawn(async move |this, cx| {
            let detection = match detection.await {
                Ok(apps) => Detection::Ready(imports::detect(&apps)),
                Err(error) => Detection::Failed(error.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                this.detection = detection;
                cx.notify();
            });
        })
        .detach();
    }

    fn load_history(&mut self, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            if let Ok(history) = imports::history(&runtime).await {
                let _ = this.update(cx, |this, cx| {
                    this.history = history;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn row(&mut self, provider: &'static Provider) -> &mut Row {
        self.rows.entry(provider.id).or_default()
    }

    fn choose_files(&mut self, provider: &'static Provider, cx: &mut Context<Self>) {
        if self.rows.values().any(|row| row.importing) {
            return;
        }
        let title = i18n::tf("Choose {0} export files", &[("0", provider.name)], cx).to_string();
        let filter = i18n::t("Meeting exports", cx).to_string();
        let picker = crate::platform::os::dialog(move || {
            crate::platform::os::file_dialog()
                .set_title(title)
                .add_filter(filter, imports::EXTENSIONS)
                .pick_files()
        });
        cx.spawn(async move |this, cx| {
            let Some(files) = picker.await else {
                return;
            };
            let paths = files.iter().map(|file| file.path().to_owned()).collect();
            let _ = this.update(cx, |this, cx| this.import_files(provider, paths, cx));
        })
        .detach();
        cx.notify();
    }

    pub fn import_files(
        &mut self,
        provider: &'static Provider,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let row = self.row(provider);
        row.importing = true;
        row.error = None;
        let runtime = self.runtime.clone();
        let read = cx
            .background_executor()
            .spawn(async move { imports::read_files(paths) });
        cx.spawn(async move |this, cx| {
            let result = match read.await {
                Ok(files) => imports::run(&runtime, provider.id, files).await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                let row = this.row(provider);
                row.importing = false;
                match result {
                    Ok(result) => row.result = Some(result),
                    Err(error) => row.error = Some(error.to_string()),
                }
                this.load_history(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle(&mut self, provider: &'static Provider, cx: &mut Context<Self>) {
        let row = self.row(provider);
        row.open = !row.open;
        cx.notify();
    }
}

pub(crate) fn spinner(id: impl Into<ElementId>, size: f32, color: Hsla) -> AnyElement {
    icon("product/LoaderCircleIcon.svg", size, color)
        .with_animation(
            id,
            Animation::new(Duration::from_secs(1)).repeat(),
            |icon, delta| icon.with_transformation(Transformation::rotate(percentage(delta))),
        )
        .into_any_element()
}

/// The 32px provider logo slot: a bundled logo or the name's initial on a tile.
pub(crate) fn provider_icon(name: &str, logo: Option<&'static str>, colors: &Theme) -> Div {
    div()
        .size(px(32.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .map(|slot| match logo {
            Some(path) if path.ends_with(".svg") => slot.child(
                gpui::svg()
                    .path(path)
                    .size(px(32.))
                    .text_color(colors.foreground),
            ),
            Some(path) => slot.child(img(path).size(px(32.))),
            None => slot.child(
                div()
                    .size(px(32.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(radius::MD)
                    .bg(colors.muted)
                    .text_color(colors.muted_foreground)
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(name.chars().next().map(String::from).unwrap_or_default()),
            ),
        })
}

/// A fixed-width pair of small buttons, primary-filled or outlined,
/// with a sliding highlight while `busy`.
impl ImportsView {
    fn control(
        &self,
        provider: &'static Provider,
        colors: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = self.rows.get(provider.id);
        let importing = row.is_some_and(|row| row.importing);
        let any_importing = self.rows.values().any(|row| row.importing);
        let hover = colors.accent;
        div()
            .id(SharedString::from(format!("import-files-{}", provider.id)))
            .w(px(160.))
            .h(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(colors.input)
            .bg(colors.background)
            .text_xs()
            .font_weight(MEDIUM)
            .when(any_importing, |button| button.opacity(0.5))
            .when(!any_importing, |button| {
                button
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.choose_files(provider, cx)
                    }))
            })
            .child(if importing {
                spinner(
                    SharedString::from(format!("import-spinner-{}", provider.id)),
                    14.,
                    colors.foreground,
                )
            } else {
                icon("product/Download01Icon.svg", 14., colors.foreground).into_any_element()
            })
            .child(i18n::t("Choose files", cx))
            .into_any_element()
    }

    fn content(&self, provider: &Provider, colors: &Theme, cx: &App) -> Div {
        let row = self.rows.get(provider.id);
        let result = row.and_then(|row| row.result);
        let error = row.and_then(|row| row.error.clone());
        let last = self
            .history
            .iter()
            .find(|run| run.provider_id == provider.id);
        let line = |text: SharedString| {
            div()
                .mt_1()
                .text_xs()
                .line_height(px(16.))
                .text_color(colors.muted_foreground)
                .child(text)
        };
        div()
            .px_4()
            .pb_4()
            .pl(px(60.))
            .when_some(last.filter(|_| result.is_none()), |view, run| {
                view.child(line(
                    i18n::tf(
                        "Last import added {0} and left {1} unchanged",
                        &[
                            ("0", &run.result.imported.to_string()),
                            ("1", &run.result.matched.to_string()),
                        ],
                        cx,
                    )
                    .into(),
                ))
            })
            .when(
                result.is_none() && last.is_none() && error.is_none(),
                |view| view.child(line(i18n::t_shared("No imports yet.", cx))),
            )
            .when_some(result, |view, result| {
                view.child(line(
                    if result.errors > 0 || result.conflicts > 0 {
                        i18n::tf(
                            "{0} imported. {1} unchanged. {2} need review. {3} failed.",
                            &[
                                ("0", &result.imported.to_string()),
                                ("1", &result.matched.to_string()),
                                ("2", &result.conflicts.to_string()),
                                ("3", &result.errors.to_string()),
                            ],
                            cx,
                        )
                    } else {
                        i18n::tf(
                            "Last import added {0} and left {1} unchanged",
                            &[
                                ("0", &result.imported.to_string()),
                                ("1", &result.matched.to_string()),
                            ],
                            cx,
                        )
                    }
                    .into(),
                ))
            })
            .when_some(error, |view, error| {
                view.child(
                    div()
                        .mt_1()
                        .text_xs()
                        .line_height(px(16.))
                        .text_color(colors.destructive)
                        .child(error),
                )
            })
    }

    fn provider_row(
        &self,
        provider: &'static Provider,
        first: bool,
        colors: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.rows.get(provider.id).is_some_and(|row| row.open);
        div()
            .when(!first, |row| row.border_t_1().border_color(colors.border))
            .child(
                div()
                    .min_h(px(64.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "import-provider-{}",
                                provider.id
                            )))
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_3()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.toggle(provider, cx)
                            }))
                            .child(provider_icon(provider.name, provider.icon(), colors))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .line_height(px(20.))
                                    .font_weight(MEDIUM)
                                    .child(provider.name),
                            )
                            .child(
                                icon("product/ArrowDown01Icon.svg", 14., colors.muted_foreground)
                                    .when(open, |caret| {
                                        caret.with_transformation(Transformation::rotate(
                                            percentage(0.5),
                                        ))
                                    }),
                            ),
                    )
                    .child(self.control(provider, colors, cx)),
            )
            .when(open, |row| row.child(self.content(provider, colors, cx)))
    }
}

impl Render for ImportsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let ghost_hover = colors.accent;
        let documentation = i18n::t_resolved("Documentation", cx);
        let title = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(controls::page_title(i18n::t("Imports", cx)))
            .child(
                div()
                    .id("imports-documentation")
                    .a11y_button(documentation.text)
                    .a11y_language(documentation.locale)
                    .h(px(28.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(radius::CONTROL)
                    .text_xs()
                    .font_weight(MEDIUM)
                    .cursor_pointer()
                    .hover(move |style| style.bg(ghost_hover))
                    .on_click(|_, _, cx| cx.open_url(imports::DOCUMENTATION_URL))
                    .child(documentation.text)
                    .child(icon("product/ExternalLinkIcon.svg", 14., colors.foreground)),
            );
        let providers = match &self.detection {
            Detection::Ready(providers) => providers.clone(),
            _ => Vec::new(),
        };
        let settled = matches!(self.detection, Detection::Ready(_));
        let screen = div()
            .flex()
            .flex_col()
            .gap_4()
            .when(matches!(self.detection, Detection::Loading), |view| {
                view.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(spinner("imports-detecting", 14., colors.muted_foreground))
                        .child(i18n::t("Checking installed meeting assistants…", cx)),
                )
            })
            .when_some(
                match &self.detection {
                    Detection::Failed(error) => Some(error.clone()),
                    _ => None,
                },
                |view, error| {
                    view.child(div().text_xs().text_color(colors.destructive).child(error))
                },
            )
            .when(settled, |view| {
                view.child(
                    div()
                        .rounded(radius::LG)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.card)
                        .overflow_hidden()
                        .when(providers.is_empty(), |card| {
                            card.child(
                                div()
                                    .px_4()
                                    .py_6()
                                    .text_center()
                                    .text_sm()
                                    .text_color(colors.muted_foreground)
                                    .child(i18n::t("No apps found.", cx)),
                            )
                        })
                        .children(providers.iter().enumerate().map(|(index, provider)| {
                            self.provider_row(provider, index == 0, &colors, cx)
                        })),
                )
            });
        div().flex().flex_col().gap_8().child(title).child(screen)
    }
}
