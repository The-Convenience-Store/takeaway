use desktop_gpui::workspace::navigation::Route;
use desktop_runtime::SessionId;
use gpui::Role;

use crate::Harness;

/// Pins `ai_language` in SQLite and `LocaleState` so English accessibility assertions do not
/// depend on ambient locale state.
fn pin_language(app: &Harness, locale: &str) {
    let value_json = serde_json::json!(locale).to_string();
    let reply = app
        .runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO app_settings (id, value_json, updated_at) VALUES ('ai_language', ?1, 'fixture')
                     ON CONFLICT(id) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at"
                        .into(),
                    vec![serde_json::json!(value_json)],
                )
                .await
                .map_err(|error| desktop_runtime::ServiceError::Failed(error.to_string().into()))?;
            Ok(())
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
    app.app.update(|cx| {
        desktop_gpui::i18n::set_locale(locale, cx);
    });
    app.settle();
}

#[test]
fn note_editor_and_title_expose_their_text_and_caret() {
    let app = Harness::start();
    app.open(Route::Session(SessionId("s-sync".into())));
    let tree = app.tree();

    let title = tree.root().items(Role::TextInput)[0];
    assert_eq!(title.value(), Some("Weekly product sync"));
    assert_eq!(title.raw().placeholder(), Some("Untitled"));

    let editor = tree.root().items(Role::MultilineTextInput)[0];
    assert_eq!(editor.id, tree.focus, "{}", tree.outline());
    let text = editor.value().unwrap();
    assert!(text.starts_with("Agenda\nRelease status"), "{text}");
    let runs = editor.items(Role::TextRun);
    assert_eq!(runs[0].value(), Some("Agenda\n"));
    // Non-ASCII text keeps one character per grapheme, as VoiceOver moves through it.
    let korean = runs
        .iter()
        .find(|run| run.value().is_some_and(|value| value.contains("한글")))
        .unwrap();
    let characters = korean.raw().character_lengths().len();
    assert_eq!(characters, korean.value().unwrap().chars().count());
    let selection = editor.raw().text_selection().expect("the caret");
    assert!(runs.iter().any(|run| run.id == selection.focus.node));
}

#[test]
fn home_names_its_controls_and_lists_the_timeline() {
    let app = Harness::start();
    let tree = app.tree();
    for name in ["Hide sidebar", "Search", "New note", "Invite", "Sort notes"] {
        assert!(tree.find(Role::Button, name).clickable(), "{name}");
    }
    // Home's list draws the rows in view; the newest notes lead it.
    let timeline = tree.find(Role::List, "Timeline");
    let rows = timeline.items(Role::Button);
    assert!(
        rows.iter()
            .any(|row| row.label().contains("Welcome to Takeaway")),
        "{}",
        timeline.outline()
    );
    assert!(timeline.items(Role::Heading).len() > 1);

    // Opening a note from its row shows the note's title.
    let row = rows
        .iter()
        .find(|row| row.label().contains("Welcome to Takeaway"))
        .unwrap()
        .id;
    app.press(row);
    assert_eq!(
        app.tree().root().items(Role::TextInput)[0].value(),
        Some("Welcome to Takeaway")
    );
}

#[test]
fn sort_menu_is_a_menu_with_checked_choices() {
    let app = Harness::start();
    let sort = app.tree().find(Role::Button, "Sort notes").id;
    app.press(sort);
    let tree = app.tree();
    assert_eq!(tree.find(Role::Button, "Sort notes").expanded(), Some(true));
    let menu = tree.find(Role::Menu, "Sort notes");
    let grouping = menu.find(Role::MenuItem, "Grouping, Date").id;
    menu.find(Role::MenuItem, "Ordering, Newest");
    app.press(grouping);
    let tree = app.tree();
    let submenu = tree.find(Role::Menu, "Grouping");
    assert_eq!(
        submenu.find(Role::MenuItemRadio, "Date").toggled(),
        Some(gpui::Toggled::True)
    );
    let folder = submenu.find(Role::MenuItemRadio, "Folder").id;
    app.press(folder);
    let tree = app.tree();
    assert!(tree.try_find(Role::Menu, "Sort notes").is_none());
    app.press(tree.find(Role::Button, "Sort notes").id);
    app.tree().find(Role::MenuItem, "Grouping, Folder");
}

#[test]
fn note_header_has_view_tabs_folder_and_a_more_menu() {
    let app = Harness::start();
    app.open(Route::Session(SessionId("s-critique".into())));
    let tree = app.tree();
    let views = tree.find(Role::TabList, "Session note views");
    let tabs = views.items(Role::Tab);
    assert!(tabs.len() > 1, "{}", views.outline());
    assert_eq!(
        tabs.iter()
            .filter(|tab| tab.selected() == Some(true))
            .count(),
        1
    );
    let memos = views.find(Role::Tab, "My notes").id;
    app.press(memos);
    let tree = app.tree();
    assert_eq!(
        tree.find(Role::TabList, "Session note views")
            .find(Role::Tab, "My notes")
            .selected(),
        Some(true)
    );
    assert!(
        tree.root()
            .items(Role::ComboBox)
            .iter()
            .any(|combo| combo.label().starts_with("Folder ") || combo.label() == "Select folder")
    );

    app.press(tree.find(Role::Button, "More").id);
    let tree = app.tree();
    assert_eq!(tree.find(Role::Button, "More").expanded(), Some(true));
    let menu = tree.find(Role::Menu, "More");
    assert_eq!(menu.id, tree.focus, "the open menu takes focus");
    for item in ["Meeting info", "Version history", "Export", "Delete"] {
        menu.find(Role::MenuItem, item);
    }
    menu.find(Role::MenuItemCheckBox, "Always on top");
    // Arrow keys move the highlight, and VoiceOver follows it as the active descendant.
    app.keys(&["down"]);
    let tree = app.tree();
    assert_eq!(tree.focused().role(), Role::MenuItem, "{}", tree.outline());
    assert_eq!(tree.focused().label(), "Meeting info");
}

#[test]
fn note_tasks_are_checkboxes_and_slash_commands_a_listbox() {
    let app = Harness::start();
    app.open(Route::Session(SessionId("s-sync".into())));
    let tree = app.tree();
    let open = tree.find(Role::CheckBox, "Draft the pricing FAQ");
    assert_eq!(open.toggled(), Some(gpui::Toggled::False));
    app.press(open.id);
    assert_eq!(
        app.tree()
            .find(Role::CheckBox, "Draft the pricing FAQ")
            .toggled(),
        Some(gpui::Toggled::True)
    );

    app.keys(&["end", "enter", "/"]);
    let tree = app.tree();
    let commands = tree.find(Role::ListBox, "Commands");
    let options = commands.items(Role::ListBoxOption);
    assert!(options.len() > 3, "{}", commands.outline());
    assert_eq!(
        options
            .iter()
            .filter(|option| option.selected() == Some(true))
            .count(),
        1
    );
}

#[test]
fn typing_an_at_sign_lists_what_can_be_mentioned() {
    let app = Harness::start();
    app.open(Route::Session(SessionId("s-sync".into())));
    app.keys(&["end", "enter", "@"]);
    let tree = app.tree();
    let mentions = tree.find(Role::ListBox, "Mentions");
    let options = mentions.items(Role::ListBoxOption);
    assert!(!options.is_empty(), "{}", mentions.outline());
    assert_eq!(
        options
            .iter()
            .filter(|option| option.selected() == Some(true))
            .count(),
        1
    );
}

#[test]
fn a_right_click_on_a_misspelled_word_lists_its_spelling_choices() {
    use desktop_gpui::{
        contracts::{EditorInit, LaneContext},
        editor::EditorPane,
        platform::spellcheck::{Misspelling, SpellChecker, tokenize_words},
    };
    use gpui::{AppContext as _, Bounds, WindowBounds, WindowOptions, point, px, size};

    // The harness runs headless, where the app's own checker finds nothing.
    struct OneTypo;

    impl SpellChecker for OneTypo {
        fn check(&self, text: &str) -> Vec<Misspelling> {
            tokenize_words(text)
                .into_iter()
                .filter(|range| &text[range.clone()] == "speling")
                .map(|range| Misspelling { range })
                .collect()
        }

        fn suggestions(&self, _: &str) -> Vec<String> {
            vec!["spelling".into()]
        }

        fn ignore(&self, _: &str) {}

        fn learn(&self, _: &str) {}
    }

    let app = Harness::start();
    let note = futures::executor::block_on(
        app.runtime
            .create_note("Spelling".into())
            .unwrap()
            .receive(),
    )
    .unwrap();
    let context = LaneContext {
        runtime: app.runtime.clone(),
    };
    let window: gpui::AnyWindowHandle = app
        .app
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(800.), px(600.)),
                    ))),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                |window, cx| {
                    cx.new(|cx| {
                        let init = EditorInit {
                            session_id: note.summary.id.clone(),
                            document: note.note.clone().unwrap(),
                            return_focus: cx.focus_handle(),
                        };
                        let mut editor = EditorPane::new(context, init, window, cx);
                        editor.set_spell_checker(std::sync::Arc::new(OneTypo), cx);
                        editor
                    })
                },
            )
            .unwrap()
        })
        .into();
    app.settle();
    app.window_keys(window, &["s", "p", "e", "l", "i", "n", "g"]);
    let word = {
        let tree = app.window_tree(window);
        let run = tree
            .root()
            .items(Role::TextRun)
            .into_iter()
            .find(|run| run.value().is_some_and(|value| value.contains("speling")))
            .unwrap_or_else(|| panic!("{}", tree.outline()));
        let bounds = run.raw().bounds().expect("where the word is drawn");
        point(
            px(((bounds.x0 + bounds.x1) / 2.) as f32),
            px(((bounds.y0 + bounds.y1) / 2.) as f32),
        )
    };

    app.right_click(window, word);
    let tree = app.window_tree(window);
    let menu = tree.find(Role::Menu, "Spelling");
    menu.find(Role::MenuItem, "spelling");
    // The suggestion, then ignoring the word and adding it to the dictionary.
    assert_eq!(menu.items(Role::MenuItem).len(), 3, "{}", menu.outline());
}

#[test]
fn chat_panel_names_its_toolbar_history_and_composer() {
    use desktop_gpui::chat::state::ChatEvent;

    let app = Harness::start();
    app.chat(|chat, window, cx| chat.event(ChatEvent::Open, window, cx));
    let tree = app.tree();
    let chat = tree.find(Role::Complementary, "Chat");
    for name in ["New chat", "Open in right panel", "Chat history"] {
        chat.find(Role::Button, name);
    }
    let composer = chat.find(Role::MultilineTextInput, "Chat draft");
    assert_eq!(composer.raw().placeholder(), Some("Ask anything"));
    chat.find(Role::Button, "Start voice input");

    app.chat(|chat, _, cx| chat.toggle_history(cx));
    let tree = app.tree();
    assert_eq!(
        tree.find(Role::Button, "Chat history").expanded(),
        Some(true)
    );
    let history = tree.find(Role::Menu, "Recent chats");
    assert!(
        !history.items(Role::MenuItemCheckBox).is_empty(),
        "{}",
        history.outline()
    );

    app.chat(|chat, _, cx| chat.select_group("g-launch".into(), cx));
    let tree = app.tree();
    let messages = tree.find(Role::List, "Messages");
    let items = messages.items(Role::ListItem);
    assert!(items.iter().any(|item| item.label() == "You"));
    assert!(items.iter().any(|item| {
        item.label() == "Takeaway AI"
            && item
                .raw()
                .description()
                .is_some_and(|text| !text.is_empty())
    }));
}

#[test]
fn settings_navigation_and_controls_are_named() {
    let app = Harness::start();
    pin_language(&app, "en");
    app.open(Route::Settings("app".into()));
    let tree = app.tree();
    let nav = tree.find(Role::Navigation, "Settings");
    let rows = nav.items(Role::Button);
    assert!(rows.len() > 10, "{}", nav.outline());
    assert_eq!(
        rows.iter()
            .filter(|row| row.selected() == Some(true))
            .count(),
        1
    );
    tree.find(Role::TextInput, "Search settings");
    tree.find(Role::Heading, "General");
    // Every switch is named and reports its state.
    let switches = tree.root().items(Role::Switch);
    assert!(!switches.is_empty(), "{}", tree.outline());
    for switch in &switches {
        assert!(!switch.label().is_empty(), "{}", switch.line());
        assert!(switch.toggled().is_some());
    }
    let language = tree.find(Role::Group, "Main language");
    let select = language.items(Role::ComboBox)[0];
    assert_eq!(select.expanded(), Some(false));
    assert!(select.value().is_some());
    app.press(select.id);
    let tree = app.tree();
    let options = tree.root().items(Role::ListBoxOption);
    assert!(options.len() > 1, "{}", tree.outline());
    assert_eq!(
        options
            .iter()
            .filter(|option| option.selected() == Some(true))
            .count(),
        1
    );
}

/// Controls a screen reader can land on must say what they are.
fn assert_named(tree: &crate::tree::Tree, place: &str) {
    let controls = [
        Role::Button,
        Role::Link,
        Role::CheckBox,
        Role::Switch,
        Role::RadioButton,
        Role::Tab,
        Role::MenuItem,
        Role::MenuItemCheckBox,
        Role::MenuItemRadio,
        Role::ListBoxOption,
        Role::ComboBox,
        Role::Dialog,
        Role::Heading,
    ];
    let unnamed = tree
        .all()
        .into_iter()
        .filter(|node| controls.contains(&node.role()) && node.label().trim().is_empty())
        .map(|node| node.line())
        .collect::<Vec<_>>();
    assert!(unnamed.is_empty(), "{place}: unnamed {unnamed:#?}");
}

#[test]
fn every_page_names_its_controls() {
    let app = Harness::start();
    assert_named(&app.tree(), "main");
    for route in [
        Route::Session(SessionId("s-sync".into())),
        Route::Session(SessionId("s-critique".into())),
        Route::Calendar,
        Route::Templates,
        Route::Folders,
    ] {
        let place = format!("{route:?}");
        app.open(route);
        assert_named(&app.tree(), &place);
    }
    for page in [
        "app",
        "account",
        "billing",
        "insights",
        "appearance",
        "notifications",
        "transcription",
        "dictation",
        "intelligence",
        "dictionary",
        "meetings",
        "imports",
        "privacy",
        "permissions",
        "developers",
    ] {
        app.open(Route::Settings(page.into()));
        assert_named(&app.tree(), page);
    }
}

#[test]
fn onboarding_steps_have_headings_and_named_actions() {
    use desktop_gpui::product::onboarding::{Access, OnboardingPreview, State, Step};

    let app = Harness::start();
    let preview = |step, state: State| {
        app.app.update(|cx| {
            cx.set_global(OnboardingPreview {
                step: Some(step),
                state,
            })
        });
    };
    let granted = State {
        microphone: Access::Authorized,
        system_audio: Access::Authorized,
        accessibility: Access::Authorized,
        enabled_calendars: 1,
        skipped_login: true,
        ..State::default()
    };
    // Only macOS asks for permissions during onboarding.
    if cfg!(target_os = "macos") {
        preview(Step::Permissions, State::default());
        app.open(Route::Onboarding);
        let tree = app.tree();
        tree.find(Role::Heading, "Let Takeaway listen");
        assert!(
            !tree.root().items(Role::Button).is_empty(),
            "{}",
            tree.outline()
        );
        assert_named(&tree, "permissions");
        // The microphone alone is enough to go on; the other two grants are recommended.
        assert!(tree.try_find(Role::Button, "Continue").is_none());
        preview(
            Step::Permissions,
            State {
                microphone: Access::Authorized,
                ..State::default()
            },
        );
        app.settle();
        app.tree().find(Role::Button, "Continue");
    } else {
        preview(Step::Login, granted.clone());
        app.open(Route::Onboarding);
    }
    for step in [Step::Login, Step::Calendar, Step::Final] {
        preview(step, granted.clone());
        app.settle();
        let tree = app.tree();
        assert_named(&tree, &format!("{step:?}"));
        assert!(!tree.root().items(Role::Heading).is_empty(), "{step:?}");
    }
    app.tree().find(Role::Button, "Open Takeaway");
    // A freshly connected account's calendars start disabled; onboarding lists them to enable.
    preview(
        Step::Calendar,
        State {
            enabled_calendars: 0,
            calendars: vec![desktop_gpui::workspace::calendar_sidebar::CalendarRow {
                id: "work".into(),
                name: "Work".into(),
                enabled: false,
                provider: "apple".into(),
                source: "ada@example.com".into(),
                color: "".into(),
                connection: "apple".into(),
            }],
            ..granted.clone()
        },
    );
    app.settle();
    // Onboarding no longer lists calendars; it offers the accounts to connect.
    app.tree().find(Role::Button, "Connect Apple Calendar");
}

/// The downloaded app needs an account even with your own keys, so only a build from source can
/// skip the account step.
#[test]
fn only_a_build_from_source_can_skip_the_account_step() {
    use desktop_gpui::product::{
        account::Required,
        onboarding::{Access, OnboardingPreview, State, Step},
    };

    let app = Harness::start();
    app.app.update(|cx| {
        cx.set_global(Required);
        cx.set_global(OnboardingPreview {
            step: Some(Step::Login),
            state: State {
                microphone: Access::Authorized,
                system_audio: Access::Authorized,
                accessibility: Access::Authorized,
                ..State::default()
            },
        })
    });
    app.open(Route::Onboarding);
    let tree = app.tree();
    tree.find(Role::Heading, "Sign in to Takeaway");
    tree.find(Role::Button, "Continue with email");
    tree.find(Role::Button, "Continue with Google");
    assert!(
        tree.try_find(Role::Button, "Skip for now").is_none(),
        "{}",
        tree.outline()
    );

    app.app.update(|cx| {
        cx.remove_global::<Required>();
        cx.refresh_windows();
    });
    app.settle();
    let skip = app.tree().find(Role::Button, "Skip for now").id;
    app.press(skip);
    app.tree().find(Role::Heading, "Connect your calendar");
}

#[test]
fn calendar_names_its_navigation_days_and_events() {
    let app = Harness::start();
    app.open(Route::Calendar);
    let tree = app.tree();
    for name in ["Previous", "Today", "Next"] {
        tree.find(Role::Button, name);
    }
    assert!(!tree.root().items(Role::Heading).is_empty());
    let days = tree
        .root()
        .items(Role::Group)
        .into_iter()
        .filter(|group| group.label().contains(", "))
        .collect::<Vec<_>>();
    assert!(days.len() >= 28, "{}", tree.outline());
    assert!(days.iter().any(|day| day.label().starts_with("Today, ")));
    let event = days
        .iter()
        .flat_map(|day| day.items(Role::Button))
        .next()
        .expect("a seeded event");
    let label = event.label().to_owned();
    app.press(event.id);
    let tree = app.tree();
    let chip = tree.find(Role::Button, &label);
    assert_eq!(chip.expanded(), Some(true));
    assert!(
        !tree.root().items(Role::Dialog).is_empty(),
        "{}",
        tree.outline()
    );
}

#[test]
fn open_note_dialog_is_a_dialog_whose_highlight_is_read() {
    let app = Harness::start();
    app.keys(&[if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    }]);
    let tree = app.tree();
    let dialog = tree.find(Role::Dialog, "Search notes and pages...");
    let input = dialog.find(Role::TextInput, "Search notes and pages");
    assert_eq!(input.id, tree.focus, "the search field takes focus");
    let results = dialog.find(Role::ListBox, "Notes and pages");
    assert!(!results.items(Role::ListBoxOption).is_empty());
    dialog.find(Role::Button, "Close");

    app.keys(&["down"]);
    let tree = app.tree();
    let highlighted = tree
        .root()
        .items(Role::ListBoxOption)
        .into_iter()
        .find(|option| option.selected() == Some(true))
        .expect("a highlighted option")
        .label()
        .to_owned();
    let status = tree
        .root()
        .items(Role::Status)
        .into_iter()
        .find(|status| highlighted.starts_with(status.label()))
        .is_some();
    assert!(status, "{}", tree.outline());
}

#[test]
fn transcript_segments_read_as_speaker_and_text() {
    let app = Harness::start();
    app.open(Route::Session(SessionId("s-critique".into())));
    let tab = app
        .tree()
        .find(Role::TabList, "Session note views")
        .find(Role::Tab, "Full transcript")
        .id;
    app.press(tab);
    // The transcript loads on the runtime's own threads, which can take longer than one settle
    // on a busy machine.
    let mut tree = app.tree();
    for _ in 0..25 {
        if tree.try_find(Role::List, "Transcript").is_some() {
            break;
        }
        app.settle();
        tree = app.tree();
    }
    let transcript = tree.find(Role::List, "Transcript");
    let segments = transcript.items(Role::ListItem);
    assert!(!segments.is_empty(), "{}", transcript.outline());
    for segment in &segments {
        let (speaker, text) = segment.label().split_once(": ").expect("speaker: text");
        assert!(
            !speaker.is_empty() && !text.is_empty(),
            "{}",
            segment.line()
        );
    }
    assert_named(&tree, "transcript");
}

#[test]
fn a_standalone_note_window_locks_with_the_app() {
    use desktop_gpui::{application::lock, platform::device_auth, product::settings};

    struct Approve;

    impl device_auth::DeviceAuth for Approve {
        fn available(&self) -> bool {
            true
        }

        fn authenticate(&self, _: &str) -> futures::channel::oneshot::Receiver<bool> {
            let (sender, receiver) = futures::channel::oneshot::channel();
            let _ = sender.send(true);
            receiver
        }
    }

    let app = Harness::start();
    app.app.update(|cx| {
        cx.set_global(device_auth::Installed(std::sync::Arc::new(Approve)));
        lock::refresh_availability(cx);
    });
    let stored = futures::executor::block_on(async {
        let watch = settings::watch(&app.runtime)
            .unwrap()
            .receive()
            .await
            .unwrap();
        let snapshot = settings::decode(&watch.snapshots.borrow().rows).unwrap();
        watch.unsubscribe().await.unwrap();
        snapshot
    });
    let base = stored["lock_app"].clone();
    futures::executor::block_on(
        settings::save(&app.runtime, "lock_app".into(), base, true.into())
            .unwrap()
            .receive(),
    )
    .unwrap();
    // The launch prompt unlocks the app; then the note opens in its own window.
    app.settle();
    app.app.update(|cx| {
        app.window
            .update(cx, |root, _, cx| {
                root.workspace().clone().update(cx, |_, cx| {
                    cx.emit(desktop_gpui::workspace::WorkspaceAction::OpenNoteWindow(
                        SessionId("s-sync".into()),
                    ))
                })
            })
            .unwrap()
    });
    app.settle();
    let main: gpui::AnyWindowHandle = app.window.into();
    let note = app
        .app
        .update(|cx| cx.windows().into_iter().find(|window| *window != main))
        .expect("the note window");
    let title = |tree: &crate::tree::Tree| {
        tree.root()
            .items(Role::TextInput)
            .iter()
            .any(|input| input.value() == Some("Weekly product sync"))
    };
    assert!(
        title(&app.window_tree(note)),
        "{}",
        app.window_tree(note).outline()
    );

    // Closing the main window locks the app, and the note window with it.
    app.app.update(lock::main_hidden);
    app.settle();
    let tree = app.window_tree(note);
    tree.find(Role::Heading, "Takeaway is locked");
    assert!(!title(&tree), "{}", tree.outline());
}

#[test]
fn notes_stay_read_only_while_a_slow_quit_drain_finishes() {
    let app = Harness::start();
    app.open(Route::Session(SessionId("s-sync".into())));
    let note = |app: &Harness| {
        app.tree()
            .root()
            .items(Role::MultilineTextInput)
            .first()
            .and_then(|editor| editor.value())
            .map(str::to_owned)
    };
    let before = note(&app).expect("the note editor");
    // A shutdown participant that outlasts the 12-second quit deadline.
    let (release, held) = futures::channel::oneshot::channel::<()>();
    futures::executor::block_on(
        app.runtime
            .register_flush(Box::new(move || {
                Box::pin(async move {
                    let _ = held.await;
                    Ok(())
                })
            }))
            .unwrap()
            .receive(),
    )
    .unwrap();
    app.app.update(|cx| {
        app.window
            .update(cx, |root, _, cx| root.request_quit(cx))
            .unwrap()
    });
    app.settle();
    app.platform
        .dispatcher
        .advance_clock(std::time::Duration::from_secs(13));
    app.settle();
    assert!(!app.platform.quit.get());

    app.keys(&["x"]);
    let after = note(&app);
    assert!(
        after.is_none_or(|text| text == before),
        "typing must not reach a note that can no longer save"
    );
    release.send(()).unwrap();
    for _ in 0..50 {
        if app.platform.quit.get() {
            break;
        }
        app.settle();
    }
    assert!(app.platform.quit.get(), "the app quits once the drain ends");
}

/// A database from a newer version keeps the library closed, and the window says so.
/// Closing it quits, as a refused startup exits. On macOS this platform's window can't be
/// hidden, so close-to-hide falls back to quitting too; only Linux tells the two apart.
#[test]
fn a_refused_startup_keeps_the_library_closed_and_closing_quits() {
    let app = Harness::refused();
    let tree = app.tree();
    tree.find(Role::Heading, "Takeaway needs an update");
    assert!(!app.platform.quit.get());

    app.app.update(|cx| {
        app.window
            .update(cx, |root, window, cx| root.close_main(window, cx))
            .unwrap()
    });
    app.settle();
    assert!(app.platform.quit.get());
}

#[test]
fn refused_startup_exposes_support_links_copy_details_and_quit() {
    let app = Harness::refused();
    let tree = app.tree();
    tree.find(Role::Heading, "Takeaway needs an update");
    assert_named(&tree, "startup-refused");

    app.keys(&["tab"]);
    assert_eq!(app.tree().focused().label(), "Report this on GitHub");
    app.keys(&["tab"]);
    assert_eq!(app.tree().focused().label(), "Copy details");
    app.keys(&["tab"]);
    assert_eq!(app.tree().focused().label(), "Quit");
    app.keys(&["shift-tab"]);
    assert_eq!(app.tree().focused().label(), "Copy details");

    let tree = app.tree();
    let support = tree.find(Role::Link, "Report this on GitHub");
    assert!(support.clickable(), "{}", tree.outline());
    app.press(support.id);
    assert_eq!(app.tree().focused().label(), "Report this on GitHub");

    assert_eq!(
        app.platform.opened_urls.borrow().as_slice(),
        ["https://github.com/The-Convenience-Store/takeaway/issues"]
    );

    app.keys(&["tab", "tab"]);
    let tree = app.tree();
    assert_eq!(tree.focused().label(), "Quit", "{}", tree.outline());

    app.press(tree.find(Role::Button, "Copy details").id);
    assert!(!app.platform.quit.get());
    assert_eq!(app.tree().focused().label(), "Copied details");

    app.app
        .update(|cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new())));
    app.key_press("enter");
    assert!(!app.platform.quit.get());

    let copied = app
        .app
        .update(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
        .expect("diagnostic details in clipboard");
    assert!(copied.contains("Issue:"), "{copied}");
    assert!(copied.contains("Version:"), "{copied}");

    let tree = app.tree();
    assert!(tree.find(Role::Button, "Copied details").clickable());
    tree.find(Role::Status, "Details copied to clipboard");

    app.keys(&["tab"]);
    let tree = app.tree();
    let quit = tree.find(Role::Button, "Quit");
    assert!(quit.clickable(), "{}", tree.outline());
    assert_eq!(tree.focused().label(), "Quit", "{}", tree.outline());
    assert!(!app.platform.quit.get());
    app.key_press("enter");
    assert!(app.platform.quit.get());
}

#[test]
fn zoomed_accesskit_bounds_are_scaled_once_not_double_scaled() {
    use desktop_gpui::{ui::a11y::Accessible, zoom};
    use gpui::{
        AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement, ParentElement as _,
        Render, Styled as _, Window, WindowBounds, WindowOptions, accesskit, div, point, px, size,
    };

    struct ZoomProbe;

    impl Render for ZoomProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().relative().size_full().child(
                div()
                    .id("zoom-target")
                    .a11y_button("Zoom target")
                    .absolute()
                    .left(px(50.))
                    .top(px(25.))
                    .w(px(100.))
                    .h(px(50.)),
            )
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let zoom_path = dir.path().join("zoom.json");
    std::fs::write(&zoom_path, "2").unwrap();
    let zoom_state = zoom::Zoom::load(zoom_path);

    let platform = crate::platform::A11yPlatform::with_scale_factor(2.);
    platform.dispatcher.allow_parking();
    let app = zoom_state
        .application_with_platform(platform.clone())
        .run_embedded(|_| {});
    app.update(|cx| cx.set_global(zoom_state));
    let window = app.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(800.), px(600.)),
                ))),
                focus: false,
                show: false,
                ..Default::default()
            },
            |_, cx| cx.new(|_| ZoomProbe),
        )
        .unwrap()
    });
    let handle: gpui::AnyWindowHandle = window.into();
    let draw = || {
        for _ in 0..2 {
            app.update(|cx| {
                cx.update_window(handle, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap()
            });
            platform.dispatcher.run_until_parked();
        }
    };

    draw();
    let tree = {
        let state = platform.window(handle);
        let state = state.borrow();
        crate::tree::Tree::new(state.tree.as_ref().expect("an accessibility tree update"))
    };
    assert_eq!(tree.root().raw().transform(), None);
    let button = tree.find(Role::Button, "Zoom target");
    assert_eq!(button.raw().transform(), None);
    // Zoomed layout (50, 25, 100x50) at native_scale=2, zoom=2 => physical (200, 100, 600, 300).
    assert_eq!(
        button.raw().bounds(),
        Some(accesskit::Rect {
            x0: 200.,
            y0: 100.,
            x1: 600.,
            y1: 300.,
        })
    );

    app.update(|cx| zoom::set(1.5, cx));
    platform.dispatcher.run_until_parked();
    draw();
    let tree = {
        let state = platform.window(handle);
        let state = state.borrow();
        crate::tree::Tree::new(state.tree.as_ref().expect("an accessibility tree update"))
    };
    assert_eq!(tree.root().raw().transform(), None);
    let button = tree.find(Role::Button, "Zoom target");
    // Zoomed layout (50, 25, 100x50) at native_scale=2, zoom=1.5 => physical (150, 75, 450, 225).
    assert_eq!(
        button.raw().bounds(),
        Some(accesskit::Rect {
            x0: 150.,
            y0: 75.,
            x1: 450.,
            y1: 225.,
        })
    );
}

#[test]
fn choosing_another_main_language_keeps_the_interface_in_english() {
    use desktop_gpui::{
        i18n,
        native_events::{MenuState, app_menus},
        platform::tray::{TrayItem, TrayModel, TrayState, UpdateMenu},
    };

    let app = Harness::start();
    pin_language(&app, "en");
    app.open(Route::Settings("app".into()));
    let tree = app.tree();
    let language = tree.find(Role::Group, "Main language");

    // Pick Korean through the live searchable Main language dropdown.
    let select = language.items(Role::ComboBox)[0];
    app.press(select.id);
    app.keys(&["k", "o", "r", "e", "a", "n"]);
    let korean_option = app.tree().find(Role::ListBoxOption, "Korean").id;
    app.press(korean_option);

    assert_eq!(app.app.update(|cx| i18n::current_locale(cx)), "en");
    let tree = app.tree();
    let nav = tree.find(Role::Navigation, "Settings");
    assert_eq!(nav.effective_language(), Some("en"));
    for (role, name) in [
        (Role::Heading, "Language & region"),
        (Role::Group, "Main language"),
        (Role::Switch, "Start Takeaway at login"),
        (Role::Heading, "General"),
        (Role::Button, "Go home"),
    ] {
        assert_eq!(tree.find(role, name).effective_language(), Some("en"));
    }

    // Native menus and the tray stay English too.
    let menus = app_menus(&MenuState {
        update: (UpdateMenu::CheckForUpdate.label_for("ko").into(), true),
        fullscreen: false,
        locale: "ko",
    });
    assert_eq!(menus.len(), 6);
    assert_eq!(menus[1].name, "File");
    let tray = TrayModel::new_for_locale(&TrayState::default(), 0., "ko");
    assert!(tray.items.iter().any(|item| matches!(
        item,
        TrayItem::Item { id, label, .. } if id == "takeaway_tray_settings" && label == "Settings"
    )));
}

#[test]
fn localized_root_keeps_english_and_left_to_right_for_other_locales() {
    use desktop_gpui::{i18n, ui::a11y::Accessible};
    use gpui::{
        AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement, ParentElement as _,
        Render, Styled as _, Window, WindowBounds, WindowOptions, accesskit, div, point, px, size,
    };

    struct Probe;

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .id("probe-label")
                    .a11y_heading(i18n::t("Main language", cx), 1),
            )
        }
    }

    let platform = crate::platform::A11yPlatform::new();
    platform.dispatcher.allow_parking();
    let app = gpui::Application::with_platform(platform.clone()).run_embedded(|_| {});
    app.update(|cx| cx.set_global(i18n::LocaleState::default()));
    let window = app.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(400.), px(300.)),
                ))),
                focus: false,
                show: false,
                ..Default::default()
            },
            |_, cx| {
                let inner = cx.new(|_| Probe);
                cx.new(|cx| i18n::LocalizedRoot::new(inner, cx))
            },
        )
        .unwrap()
    });
    let handle: gpui::AnyWindowHandle = window.into();
    let draw = || {
        for _ in 0..2 {
            app.update(|cx| {
                cx.update_window(handle, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap()
            });
            platform.dispatcher.run_until_parked();
        }
        let state = platform.window(handle);
        let state = state.borrow();
        crate::tree::Tree::new(state.tree.as_ref().expect("an accessibility tree update"))
    };

    let tree = draw();
    let container = tree.root().items(Role::GenericContainer)[0];
    assert_eq!(container.raw().language(), Some("en"));
    assert_eq!(
        container.raw().text_direction(),
        Some(accesskit::TextDirection::LeftToRight)
    );
    tree.find(Role::Heading, "Main language");

    for locale in ["ko", "ar"] {
        app.update(|cx| i18n::set_locale(locale, cx));
        platform.dispatcher.run_until_parked();
        let tree = draw();
        let container = tree.root().items(Role::GenericContainer)[0];
        assert_eq!(container.raw().language(), Some("en"));
        assert_eq!(
            container.raw().text_direction(),
            Some(accesskit::TextDirection::LeftToRight)
        );
        tree.find(Role::Heading, "Main language");
    }
}

#[test]
fn a11y_disabled_language_and_onboarding_localized_root() {
    use desktop_gpui::{
        i18n,
        product::onboarding::{Access, OnboardingPreview, State, Step},
        ui::a11y::Accessible,
    };
    use gpui::{
        AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement, ParentElement as _,
        Render, Styled as _, Window, WindowBounds, WindowOptions, accesskit, div, point, px, size,
    };

    struct DisabledProbe;

    impl Render for DisabledProbe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let label = i18n::t_resolved("Main language", cx);
            div().size_full().child(
                div()
                    .id("disabled-probe")
                    .a11y_button(label.text)
                    .a11y_disabled_language(true, label.locale),
            )
        }
    }

    let platform = crate::platform::A11yPlatform::new();
    platform.dispatcher.allow_parking();
    let app = gpui::Application::with_platform(platform.clone()).run_embedded(|_| {});
    app.update(|cx| cx.set_global(i18n::LocaleState::default()));
    let window = app.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(300.), px(200.)),
                ))),
                focus: false,
                show: false,
                ..Default::default()
            },
            |_, cx| cx.new(|_| DisabledProbe),
        )
        .unwrap()
    });
    let handle: gpui::AnyWindowHandle = window.into();
    let draw = || {
        for _ in 0..2 {
            app.update(|cx| {
                cx.update_window(handle, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap()
            });
            platform.dispatcher.run_until_parked();
        }
        let state = platform.window(handle);
        let state = state.borrow();
        crate::tree::Tree::new(state.tree.as_ref().expect("an accessibility tree update"))
    };

    for locale in ["ko", "ar"] {
        app.update(|cx| i18n::set_locale(locale, cx));
        platform.dispatcher.run_until_parked();
        let tree = draw();
        let button = tree.find(Role::Button, "Main language");
        assert!(button.raw().is_disabled());
        assert_eq!(button.effective_language(), Some("en"));
        assert_eq!(
            button.raw().text_direction(),
            Some(accesskit::TextDirection::LeftToRight)
        );
    }

    // Onboarding mounts inside `LocalizedRoot` and reports English for another main language.
    let harness = Harness::start();
    pin_language(&harness, "ko");
    harness.app.update(|cx| {
        cx.set_global(OnboardingPreview {
            step: Some(Step::Final),
            state: State {
                microphone: Access::Authorized,
                system_audio: Access::Authorized,
                accessibility: Access::Authorized,
                enabled_calendars: 1,
                skipped_login: true,
                ..State::default()
            },
        })
    });
    harness.open(Route::Onboarding);
    let tree = harness.tree();
    assert!(
        tree.root()
            .items(Role::GenericContainer)
            .iter()
            .any(|node| node.raw().language() == Some("en")),
        "{}",
        tree.outline()
    );
    assert_eq!(
        tree.find(Role::Button, "Open Takeaway")
            .effective_language(),
        Some("en")
    );
    assert_eq!(
        tree.find(Role::Heading, "You're ready")
            .effective_language(),
        Some("en")
    );
}

#[test]
fn toast_title_and_action_carry_their_resolved_language() {
    use desktop_gpui::{application::toasts, i18n, ui::theme::UiFonts};
    use gpui::{AppContext as _, Bounds, WindowBounds, WindowOptions, point, px, size};

    let platform = crate::platform::A11yPlatform::new();
    platform.dispatcher.allow_parking();
    let app = gpui::Application::with_platform(platform.clone())
        .with_assets(desktop_gpui::workspace::assets::Assets)
        .run_embedded(|_| {});
    let view = app.update(|cx| {
        UiFonts::init(cx);
        cx.set_global(i18n::LocaleState::new("ko"));
        toasts::install(cx)
    });
    app.update(|cx| {
        let (title, title_locale) = i18n::tf_resolved("Saved to {0}", &[("0", "Acme")], cx);
        let view_label = i18n::t_resolved("View", cx);
        assert_eq!(title_locale, "en");
        assert_eq!(view_label.locale, "en");
        toasts::show(
            toasts::Toast::info(title)
                .id("saved:test")
                .locale(title_locale)
                .sticky()
                .localized_action(view_label, |_, _| {}),
            cx,
        );
    });
    let window = app.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(800.), px(600.)),
                ))),
                focus: false,
                show: false,
                ..Default::default()
            },
            |_, cx| cx.new(|cx| i18n::LocalizedRoot::new(view.clone(), cx)),
        )
        .unwrap()
    });
    let handle: gpui::AnyWindowHandle = window.into();
    for _ in 0..2 {
        app.update(|cx| {
            cx.update_window(handle, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap()
        });
        platform.dispatcher.run_until_parked();
    }
    let tree = {
        let state = platform.window(handle);
        let state = state.borrow();
        crate::tree::Tree::new(state.tree.as_ref().expect("an accessibility tree update"))
    };

    let status = tree.find(Role::Status, "Saved to Acme");
    assert_eq!(status.raw().language(), Some("en"));
    let action = tree.find(Role::Button, "View");
    assert_eq!(action.effective_language(), Some("en"));
}

#[test]
fn a_restart_keeps_the_profile() {
    let platform = crate::platform::A11yPlatform::new();
    let app = desktop_gpui::launch::keep_profile_on_restart(
        gpui::Application::with_platform(platform.clone()),
        [
            "--profile",
            "/tmp/test copy",
            "takeaway://onboarding-demo/complete",
        ]
        .map(Into::into),
    )
    .run_embedded(|_| {});
    // What onboarding's "Restart Takeaway" calls.
    app.update(|cx| cx.restart());
    assert_eq!(
        *platform.restarts.borrow(),
        [["--profile", "/tmp/test copy"].map(std::ffi::OsString::from)]
    );
}
