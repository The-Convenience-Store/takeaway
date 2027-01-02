pub mod account;
pub(crate) mod account_view;
pub mod art;
pub mod assets;
pub(crate) mod controls;
mod dictation_shortcut;
pub mod host;
mod insights;
pub mod local;
pub(crate) mod locale;
pub(crate) mod navigation;
pub mod onboarding;
mod pages;
pub mod platform;
mod preferences_view;
mod profile;
pub(crate) mod provider_catalog;
mod provider_models;
pub(crate) mod providers;
pub mod secure_store;
mod service_view;
pub mod services;
pub mod settings;
mod surface_view;
pub mod ticket;
pub mod trial;

use std::sync::Arc;

use gpui::{
    Context, Div, Entity, EventEmitter, Focusable, KeyDownEvent, Render, SharedString,
    Subscription, Window, WindowAppearance, div, prelude::*, px,
};

use crate::{
    contracts::{LaneContext, ProductEvent, ProductRoute},
    ui::{
        input::{InputEvent, TextInput},
        theme::{Theme, radius, system_font, theme},
    },
};

use crate::ui::a11y::Accessible;
use onboarding::OnboardingView;
use preferences_view::PreferencesView;
use services::{ProductServices, Scope, Surface, UnavailableServices};
use surface_view::SurfaceView;

#[derive(Clone, Debug)]
pub struct OpenWorkspaceSection(pub &'static str);

/// A settings page's link to another settings page.
pub struct OpenSettingsPage(pub &'static str);

pub struct ProductPane {
    pub context: LaneContext,
    pub route: ProductRoute,
    services: Arc<dyn ProductServices>,
    scope: Scope,
    search: Entity<TextInput>,
    preferences: Option<Entity<PreferencesView>>,
    preferences_root: Option<Entity<crate::i18n::LocalizedRoot<PreferencesView>>>,
    providers: Option<Entity<providers::ProviderView>>,
    service: Option<Entity<SurfaceView>>,
    active: navigation::Page,
    account_ui: account_view::AccountUi,
    account_focus: account_view::AccountFocus,
    /// Where keys land when nothing else on the page has focus, so Tab can start from here.
    pane_focus: gpui::FocusHandle,
    profile: Option<(profile::ProfileKey, Entity<profile::ProfileCard>)>,
    onboarding: Option<Entity<OnboardingView>>,
    onboarding_root: Option<Entity<crate::i18n::LocalizedRoot<OnboardingView>>>,
    notice: String,
    insights: Option<(String, Entity<insights::InsightsView>)>,
    imports: Option<Entity<local::imports_view::ImportsView>>,
    imports_subscription: Option<Subscription>,
    _search_subscription: Subscription,
    service_subscription: Option<Subscription>,
    settings_subscription: Option<Subscription>,
    open_page_subscription: Option<Subscription>,
    scope_subscription: Option<Subscription>,
    _account_subscriptions: [Subscription; 2],
}

impl ProductPane {
    /// Billing is the page on screen.
    pub fn shows_billing(&self) -> bool {
        self.active.id == "billing"
    }

    pub fn new(
        context: LaneContext,
        route: ProductRoute,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_services(
            context,
            route,
            Arc::new(UnavailableServices),
            Scope::default(),
            window,
            cx,
        )
    }

    pub fn with_services(
        context: LaneContext,
        route: ProductRoute,
        services: Arc<dyn ProductServices>,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            TextInput::new(crate::i18n::t("Search settings...", cx), cx)
                .inline()
                .label("Search settings")
        });
        let subscription = cx.subscribe(&search, |_, _, event, cx| {
            if matches!(event, InputEvent::Changed | InputEvent::Rejected) {
                cx.notify();
            }
        });
        let account_subscriptions = [
            cx.observe_global::<account::Account>(|_, cx| cx.notify()),
            cx.observe_global::<crate::i18n::LocaleState>(|this, cx| {
                let placeholder = crate::i18n::t("Search settings...", cx);
                this.search
                    .update(cx, |input, _| input.set_placeholder(placeholder));
                cx.notify();
            }),
        ];
        let providers = cx
            .try_global::<crate::meeting::config::ProviderServices>()
            .cloned()
            .map(|services| cx.new(|cx| providers::ProviderView::new(services, cx)));
        let mut this = Self {
            context,
            route: route.clone(),
            services,
            scope,
            search,
            preferences: None,
            preferences_root: None,
            providers,
            service: None,
            active: navigation::page("app"),
            account_ui: Default::default(),
            account_focus: account_view::AccountFocus::new(cx),
            pane_focus: cx.focus_handle(),
            profile: None,
            onboarding: None,
            onboarding_root: None,
            notice: String::new(),
            insights: None,
            imports: None,
            imports_subscription: None,
            _search_subscription: subscription,
            service_subscription: None,
            settings_subscription: None,
            open_page_subscription: None,
            scope_subscription: None,
            _account_subscriptions: account_subscriptions,
        };
        this.open_route(route, window, cx);
        if window.focused(cx).is_none() {
            this.pane_focus.focus(window, cx);
        }
        this
    }

    #[cfg(test)]
    pub(crate) fn search(&self) -> &Entity<TextInput> {
        &self.search
    }

    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.preferences = None;
            self.preferences_root = None;
            self.settings_subscription = None;
            self.scope = scope.clone();
            if let Some(service) = &self.service {
                service.update(cx, |service, cx| service.change_scope(scope, cx));
            } else {
                self.show_surface(None, cx);
            }
            cx.notify();
        }
    }

    pub fn can_close(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some((_, card)) = &self.profile {
            card.update(cx, |card, cx| card.flush(cx));
        }
        if self
            .providers
            .as_ref()
            .is_some_and(|view| view.read(cx).has_unsaved(cx))
            || self
                .preferences
                .as_ref()
                .is_some_and(|view| view.read(cx).has_unsaved(cx))
            || self
                .service
                .as_ref()
                .is_some_and(|view| view.read(cx).has_unsaved(cx))
        {
            self.notice =
                "Save or restore your edits and wait for pending work before leaving.".into();
            cx.notify();
            false
        } else {
            true
        }
    }

    pub fn open_route(&mut self, route: ProductRoute, window: &mut Window, cx: &mut Context<Self>) {
        self.route = route.clone();
        self.scope.session_id = match &route {
            ProductRoute::Export(id) => Some(id.clone()),
            _ => None,
        };
        self.onboarding = None;
        self.onboarding_root = None;
        let sign_in_only = matches!(route, ProductRoute::SignIn);
        let (page, surface) = match route {
            ProductRoute::Settings => ("app", None),
            ProductRoute::Transcription => ("transcription", None),
            ProductRoute::Intelligence => ("intelligence", None),
            ProductRoute::Account => ("account", None),
            ProductRoute::Billing => ("billing", None),
            ProductRoute::Permissions => ("permissions", Some(Surface::Permissions)),
            ProductRoute::Export(_) => ("app", Some(Surface::Exports)),
            ProductRoute::Import => ("imports", None),
            ProductRoute::Models => ("transcription", Some(Surface::Models)),
            ProductRoute::Integrations => ("developers", Some(Surface::Developers)),
            ProductRoute::Calendar => ("calendar", Some(Surface::Calendar)),
            ProductRoute::Onboarding | ProductRoute::SignIn => {
                let view = cx.new(|cx| {
                    OnboardingView::new(
                        self.services.clone(),
                        self.context.runtime.clone(),
                        sign_in_only,
                        window,
                        cx,
                    )
                });
                self.service_subscription =
                    Some(cx.subscribe(&view, |_, _, event: &ProductEvent, cx| {
                        cx.emit(event.clone())
                    }));
                let root = cx.new(|cx| {
                    crate::i18n::LocalizedRoot::with_id("onboarding-locale-root", view.clone(), cx)
                });
                self.onboarding = Some(view);
                self.onboarding_root = Some(root);
                cx.notify();
                return;
            }
        };
        self.active = navigation::page(page);
        self.show_surface(surface, cx);
    }

    pub fn navigate_section(&mut self, section: &str, cx: &mut Context<Self>) {
        self.select_page(navigation::page(section), cx);
    }

    pub fn active_section(&self) -> &'static str {
        self.active.id
    }

    pub fn cancel_shortcut_capture(&mut self, cx: &mut Context<Self>) {
        if let Some(preferences) = &self.preferences {
            preferences.update(cx, |view, cx| view.cancel_shortcut_capture(cx));
        }
    }

    #[cfg(test)]
    pub(crate) fn start_recording_shortcut_capture(&mut self, cx: &mut Context<Self>) {
        if let Some(preferences) = &self.preferences {
            preferences.update(cx, |view, cx| {
                view.set_shortcut_capture(Some(preferences_view::ShortcutCapture::Recording), cx);
                cx.notify();
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn is_capturing_shortcut(&self, cx: &gpui::App) -> bool {
        self.preferences
            .as_ref()
            .is_some_and(|preferences| preferences.read(cx).shortcut_capture.is_some())
    }

    fn show_surface(&mut self, surface: Option<Surface>, cx: &mut Context<Self>) {
        if let Some(previous) = self.service.take() {
            previous.update(cx, |view, cx| view.suspend(cx));
        }
        self.service_subscription = None;
        self.scope_subscription = None;
        if let Some(surface) = surface {
            if let Some(preferences) = &self.preferences {
                preferences.update(cx, |view, cx| view.suspend(cx));
            }
            let view = cx
                .new(|cx| SurfaceView::new(self.services.clone(), surface, self.scope.clone(), cx));
            self.service_subscription =
                Some(cx.subscribe(&view, |_, _, event: &ProductEvent, cx| {
                    cx.emit(event.clone())
                }));
            self.scope_subscription = Some(cx.subscribe(&view, |this, _, scope: &Scope, cx| {
                this.scope = scope.clone();
                this.preferences = None;
                this.preferences_root = None;
                this.settings_subscription = None;
                cx.emit(scope.clone());
                cx.notify();
            }));
            self.service = Some(view);
        } else {
            if let Some(providers) = &self.providers {
                let kind = match self.active.id {
                    "transcription" => Some(crate::meeting::config::ProviderKind::Stt),
                    "intelligence" => Some(crate::meeting::config::ProviderKind::Llm),
                    _ => None,
                };
                if let Some(kind) = kind {
                    providers.update(cx, |view, cx| {
                        view.select_kind(kind, cx);
                        view.refresh(cx);
                    });
                }
            }
            if self.preferences.is_none() {
                let storage_locations = self.services.storage_locations();
                let view = cx.new(|cx| {
                    PreferencesView::new(self.context.runtime.clone(), storage_locations, cx)
                });
                self.settings_subscription = Some(cx.subscribe(
                    &view,
                    |_, _, error: &desktop_runtime::ServiceError, cx| {
                        cx.emit(ProductEvent::Failed(error.clone()))
                    },
                ));
                self.open_page_subscription = Some(cx.subscribe(
                    &view,
                    |this, _, OpenSettingsPage(id): &OpenSettingsPage, cx| {
                        this.select_page(navigation::page(id), cx)
                    },
                ));
                let root = cx.new(|cx| {
                    crate::i18n::LocalizedRoot::with_id("settings-locale-root", view.clone(), cx)
                });
                self.preferences = Some(view);
                self.preferences_root = Some(root);
            }
            if let Some(view) = &self.preferences {
                view.update(cx, |view, cx| view.select(self.active.id, cx));
            }
        }
        self.notice.clear();
        cx.notify();
    }

    fn select_page(&mut self, page: navigation::Page, cx: &mut Context<Self>) {
        if self
            .providers
            .as_ref()
            .is_some_and(|view| view.read(cx).has_unsaved(cx))
            && page != self.active
        {
            self.notice = "Save or clear what you typed before leaving this page.".into();
            cx.notify();
            return;
        }
        if self
            .service
            .as_ref()
            .is_some_and(|view| view.read(cx).has_unsaved(cx))
        {
            self.notice =
                "Finish the current operation or restore form edits before changing pages.".into();
            cx.notify();
            return;
        }
        // Insights reload on each visit.
        self.insights = None;
        if !self
            .imports
            .as_ref()
            .is_some_and(|view| view.read(cx).importing())
        {
            self.imports = None;
            self.imports_subscription = None;
        }
        let surface = match page.id {
            "permissions" => Some(Surface::Permissions),
            "developers" => Some(Surface::Developers),
            "connections" => Some(Surface::Connections),
            _ if navigation::opens_workspace(page) => {
                cx.emit(OpenWorkspaceSection(page.id));
                cx.notify();
                return;
            }
            _ => None,
        };
        self.active = page;
        self.show_surface(surface, cx);
    }
}

impl EventEmitter<ProductEvent> for ProductPane {}
impl EventEmitter<Scope> for ProductPane {}
impl EventEmitter<OpenWorkspaceSection> for ProductPane {}

impl ProductPane {
    fn sidebar_header(&self, colors: &Theme, cx: &mut Context<Self>) -> Div {
        let colors = *colors;
        let go_home = crate::i18n::t_resolved("Go home", cx);
        crate::zoom::top_bar(div(), cx)
            .flex_shrink_0()
            .pt(crate::zoom::window_controls_top(cx))
            .pl(crate::zoom::window_controls_gutter(cx))
            .pr_1()
            .flex()
            .items_start()
            .child(
                div()
                    .id("settings-back")
                    .a11y_button(go_home.text)
                    .a11y_language(go_home.locale)
                    .group("settings-back")
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(radius::CONTROL)
                    .cursor_pointer()
                    .hover(|style| style.bg(colors.accent))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.can_close(cx) {
                            cx.emit(ProductEvent::NavigateWorkspace);
                        }
                    }))
                    .child(
                        controls::icon(
                            "workspace/ArrowLeft02Icon.svg",
                            16.,
                            colors.muted_foreground,
                        )
                        .group_hover("settings-back", |style| style.text_color(colors.foreground)),
                    ),
            )
            .child(crate::zoom::drag_space())
    }

    /// The settings sidebar: back arrow, search field, then the grouped pages.
    fn sidebar(&self, colors: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let query = self.search.read(cx).buffer.text.clone();
        let searching = !query.is_empty();
        let locale = crate::i18n::current_locale(cx);
        let focused = self.search.focus_handle(cx).is_focused(window);
        let mut groups: Vec<(&'static str, Vec<navigation::Page>)> = Vec::new();
        for page in navigation::pages().filter(|page| navigation::matches(*page, &query, locale)) {
            match groups.last_mut() {
                Some((group, pages)) if *group == page.group => pages.push(page),
                _ => groups.push((page.group, vec![page])),
            }
        }
        let muted = colors.muted_foreground;
        let hover = colors.sidebar_accent.opacity(0.5);
        let clear_search = crate::i18n::t_resolved("Clear search", cx);
        let no_results = crate::i18n::t_resolved("No results found.", cx);
        let settings_nav_label = crate::i18n::t_resolved("Settings", cx);
        let header = self.sidebar_header(colors, cx);
        // 12 pt from both sidebar edges, with the window's 4 pt and the sidebar's 4 pt.
        let search = div().px_2().pb_2().flex_shrink_0().child(
            div()
                .h(px(32.))
                .w_full()
                .px_3()
                .flex()
                .items_center()
                .gap_2()
                .rounded(radius::CONTROL)
                .border_1()
                .border_color(colors.border)
                .bg(if focused {
                    colors.accent
                } else {
                    colors.accent.opacity(0.5)
                })
                .text_sm()
                .child(controls::icon("Search01Icon.svg", 16., muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(20.))
                        .line_height(px(20.))
                        .overflow_hidden()
                        .child(self.search.clone()),
                )
                .when(searching, |view| {
                    view.child(
                        div()
                            .id("clear-settings-search")
                            .a11y_button(clear_search.text)
                            .a11y_language(clear_search.locale)
                            .group("clear-settings-search")
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.search
                                    .update(cx, |search, cx| search.set_text(String::new(), cx));
                                cx.notify();
                            }))
                            .child(
                                controls::icon("product/XIcon.svg", 16., muted)
                                    .group_hover("clear-settings-search", |style| {
                                        style.text_color(colors.foreground)
                                    }),
                            ),
                    )
                }),
        );
        let list = div()
            .px_2()
            .flex()
            .flex_col()
            .gap_5()
            .pb_6()
            .when(groups.is_empty(), |view| {
                view.child(
                    div()
                        .px_3()
                        .py_8()
                        .flex()
                        .flex_col()
                        .items_center()
                        .text_color(muted)
                        .child(controls::icon("Search01Icon.svg", 32., muted.opacity(0.7)).mb_2())
                        .child(
                            div()
                                .id("settings-no-results")
                                .a11y_text(no_results.text)
                                .a11y_language(no_results.locale)
                                .text_sm()
                                .child(no_results.text),
                        ),
                )
            })
            .children(groups.into_iter().map(|(group, pages)| {
                let group_label = crate::i18n::t_resolved(group, cx);
                div()
                    .id(group)
                    .a11y_group(gpui::Role::List, group_label.text)
                    .a11y_language(group_label.locale)
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .px_3()
                            .pb_1()
                            .text_xs()
                            .line_height(px(16.))
                            .font_weight(crate::ui::theme::MEDIUM)
                            .text_color(muted)
                            .child(group_label.text),
                    )
                    .children(pages.into_iter().map(|page| {
                        let active = page.id == self.active.id;
                        let tint = if active { colors.foreground } else { muted };
                        let group = SharedString::from(format!("settings-nav-{}", page.id));
                        let page_label = crate::i18n::t_resolved(page.label, cx);
                        div()
                            .id(page.id)
                            .a11y_row(page_label.text.to_owned(), active)
                            .a11y_language(page_label.locale)
                            .group(group.clone())
                            .w_full()
                            .px_3()
                            .py_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded(radius::CONTROL)
                            .text_sm()
                            .line_height(px(20.))
                            .cursor_pointer()
                            .text_color(tint)
                            .when(active, |view| {
                                view.bg(colors.sidebar_accent)
                                    .font_weight(crate::ui::theme::MEDIUM)
                            })
                            .when(!active, |view| {
                                view.hover(|style| style.bg(hover).text_color(colors.foreground))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| this.select_page(page, cx)))
                            .child(
                                controls::icon(page.icon, 15., tint)
                                    .group_hover(group.clone(), |style| {
                                        style.text_color(colors.foreground)
                                    }),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(page_label.text))
                    }))
            }));
        div()
            .w(px(200.))
            .h_full()
            .flex_shrink_0()
            .pr_1()
            .flex()
            .flex_col()
            .child(header)
            .child(search)
            .child(
                div()
                    .id("settings-navigation")
                    .a11y_group(gpui::Role::Navigation, settings_nav_label.text)
                    .a11y_language(settings_nav_label.locale)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
    }

    fn page(&mut self, colors: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let preferences = self.service.is_none()
            && matches!(
                self.active.id,
                "app"
                    | "appearance"
                    | "notifications"
                    | "meetings"
                    | "privacy"
                    | "dictation"
                    | "dictionary"
                    | "todo"
            );
        if preferences && let Some(view) = self.preferences.clone() {
            if let Some(localized) = self.preferences_root.clone() {
                return div().child(localized);
            }
            return div().child(view);
        }
        let surface = self.service.as_ref().map(|view| view.read(cx).surface);
        if surface.is_none()
            && let Some(page) = self.account_page(colors, window, cx)
        {
            return page;
        }
        let title = crate::i18n::t_resolved(
            self.service
                .as_ref()
                .map(|view| view.read(cx).surface.title())
                .unwrap_or(self.active.label),
            cx,
        );
        // These surfaces lay out their own title row.
        let titled = matches!(
            surface,
            Some(Surface::Permissions | Surface::Developers | Surface::Connections)
        );
        div()
            .flex()
            .flex_col()
            .gap_6()
            .when(!titled, |view| {
                let action = if self.active.id == "transcription" && self.service.is_none() {
                    Some(("local-models", "Manage local models", Some(Surface::Models)))
                } else if surface == Some(Surface::Models) {
                    Some(("local-models-back", "Back", None))
                } else {
                    None
                };
                if let Some((id, label, target)) = action {
                    let action_label = crate::i18n::t_resolved(label, cx);
                    view.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(controls::page_title(title.text).a11y_language(title.locale))
                            .child(crate::i18n::locale_scope(
                                SharedString::from(format!("locale:{id}")),
                                action_label.locale,
                                // A quiet link: most people never need on-device models.
                                div()
                                    .id(id)
                                    .a11y_button(action_label.text)
                                    .text_sm()
                                    .text_color(colors.muted_foreground)
                                    .cursor_pointer()
                                    .hover({
                                        let foreground = colors.foreground;
                                        move |style| style.text_color(foreground)
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.show_surface(target, cx)
                                    }))
                                    .child(action_label.text),
                            )),
                    )
                } else {
                    view.child(controls::page_title(title.text).a11y_language(title.locale))
                }
            })
            .when(!self.notice.is_empty(), |view| {
                view.child(
                    div()
                        .id("settings-notice")
                        .a11y_status(self.notice.clone(), true)
                        .text_sm()
                        .text_color(colors.destructive)
                        .child(self.notice.clone()),
                )
            })
            .when_some(self.service.clone(), |view, service| view.child(service))
            .when(
                matches!(self.active.id, "transcription" | "intelligence")
                    && self.service.is_none(),
                |view| {
                    view.when_some(self.providers.clone(), |view, providers| {
                        view.child(providers)
                    })
                },
            )
    }
}

impl Render for ProductPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Onboarding is edge to edge, without the settings sidebar or content card.
        if let Some(onboarding) = self.onboarding_root.clone() {
            return div().size_full().child(onboarding);
        }
        if let Some(onboarding) = self.onboarding.clone() {
            return div().size_full().child(onboarding);
        }
        let colors = theme(window);
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let sidebar = self.sidebar(&colors, window, cx);
        let page = self.page(&colors, window, cx);
        let dialog = self.sign_out_dialog(&colors, window, cx);
        div()
            .relative()
            .size_full()
            .flex()
            .pl(px(4.))
            .bg(colors.background)
            .text_color(colors.foreground)
            .font_family(system_font(cx))
            .track_focus(&self.pane_focus)
            // A press on the page that nothing handles leaves focus nowhere; Tab then starts here.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if window.focused(cx).is_none() {
                        this.pane_focus.focus(window, cx);
                    }
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let stroke = &event.keystroke;
                if stroke.key == "tab"
                    && !stroke.modifiers.control
                    && !stroke.modifiers.alt
                    && !stroke.modifiers.platform
                    && !stroke.modifiers.function
                {
                    if this.account_ui.confirm_sign_out {
                        let next = if this.account_focus.cancel_sign_out.is_focused(window) {
                            &this.account_focus.confirm_sign_out
                        } else {
                            &this.account_focus.cancel_sign_out
                        };
                        next.focus(window, cx);
                    } else if stroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                if stroke.key == "escape" {
                    if this.account_ui.confirm_sign_out {
                        this.account_ui.confirm_sign_out = false;
                        this.account_focus.sign_out.focus(window, cx);
                    } else {
                        this.search
                            .update(cx, |search, cx| search.set_text(String::new(), cx));
                    }
                    cx.notify();
                }
            }))
            .child(sidebar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .bg(if dark { colors.accent } else { colors.card })
                    .border_l_1()
                    .border_color(colors.border)
                    .relative()
                    .pt(crate::zoom::below_window_buttons(cx))
                    .child(crate::zoom::drag_band(cx))
                    .child(
                        div()
                            .id("product-content")
                            .size_full()
                            .overflow_y_scroll()
                            .px_6()
                            .pt_6()
                            .pb_10()
                            .child(crate::ui::motion::enter(
                                SharedString::from(format!("settings-{}", self.active.id)),
                                page,
                            )),
                    ),
            )
            .children(dialog)
    }
}
