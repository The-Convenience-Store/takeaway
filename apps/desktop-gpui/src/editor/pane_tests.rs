//! The note editor driven through GPUI test input: find & replace, drops and image resizing.

mod menus;
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use desktop_runtime::{DocumentSnapshot, Profile, RuntimeHandle, SessionId};
use futures::executor::block_on;
use gpui::{
    Context, Entity, ExternalPaths, FileDropEvent, Focusable, Modifiers, MouseButton, Render,
    TestAppContext, VisualTestContext, Window, div, point, prelude::*, px,
};
use serde_json::{Value, json};

use super::{
    EditorPane,
    document::{Document, inline_text},
    drop::SessionDrag,
    find::FindOptions,
    menu::EditorRequest,
};
use crate::contracts::{EditorInit, LaneContext};

/// The editor beside a draggable timeline note, inside a parent that records the drops the
/// editor leaves to it (as the note does for a recording).
struct Harness {
    editor: Entity<EditorPane>,
    passed: Rc<RefCell<Vec<PathBuf>>>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let passed = self.passed.clone();
        div()
            .id("note")
            .size_full()
            .flex()
            .on_drop(move |paths: &ExternalPaths, _, _| {
                passed.borrow_mut().extend(paths.paths().iter().cloned())
            })
            .child(div().id("timeline-note").w(px(100.)).h(px(40.)).on_drag(
                SessionDrag::new(SessionId("weekly".into()), "Weekly sync"),
                |drag, _, _, cx| cx.new(|_| drag.clone()),
            ))
            .child(div().flex_1().h_full().child(self.editor.clone()))
    }
}

pub(super) struct Fixture {
    harness: Entity<Harness>,
    pub(super) editor: Entity<EditorPane>,
    directory: tempfile::TempDir,
    _runtime: RuntimeHandle,
}

fn paragraph(text: &str) -> Value {
    json!({"type": "paragraph", "content": [{"type": "text", "text": text}]})
}

fn fixture(cx: &mut TestAppContext, content: Vec<Value>) -> (Fixture, &mut VisualTestContext) {
    fixture_titled(cx, content, None)
}

/// With a title, the editor is the one the AI's summary opens in.
pub(super) fn fixture_titled<'a>(
    cx: &'a mut TestAppContext,
    content: Vec<Value>,
    title: Option<&'static str>,
) -> (Fixture, &'a mut VisualTestContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let (runtime, ready) = RuntimeHandle::start(Profile {
        database: directory.path().join("library.sqlite"),
    })
    .unwrap();
    block_on(ready.receive()).unwrap();
    let open = block_on(runtime.create_note("Drops".into()).unwrap().receive()).unwrap();
    let session = open.summary.id.clone();
    let document: DocumentSnapshot = open.note.unwrap();
    let context = LaneContext {
        runtime: runtime.clone(),
    };
    let passed = Rc::default();
    cx.update(crate::ui::theme::UiFonts::init);
    let (harness, cx) = cx.add_window_view(|window, cx| {
        let init = EditorInit {
            session_id: session.clone(),
            document,
            return_focus: cx.focus_handle(),
        };
        let editor = cx.new(|cx| match title {
            Some(title) => EditorPane::titled(context, init, title.into(), window, cx),
            None => EditorPane::new(context, init, window, cx),
        });
        Harness { editor, passed }
    });
    let editor = harness.read_with(cx, |harness, _| harness.editor.clone());
    settle(cx, |cx| {
        editor.read_with(cx, |editor, _| editor.model.is_some())
    });
    let fragment = Document::parse(
        json!({"type": "doc", "content": content})
            .to_string()
            .into(),
    );
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let before = model.revision;
        let result = model.replace_all(fragment.unwrap());
        editor.edited(before, result, cx);
    });
    frame(cx);
    let fixture = Fixture {
        harness,
        editor,
        directory,
        _runtime: runtime,
    };
    (fixture, cx)
}

pub(super) fn frame(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Draws, then runs foreground work until `done`, letting the runtime's replies land.
#[track_caller]
fn settle(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        frame(cx);
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("editor did not settle within {:?}", start.elapsed());
}

fn body(editor: &Entity<EditorPane>, cx: &mut VisualTestContext) -> Value {
    editor.read_with(cx, |editor, _| {
        serde_json::from_str(&editor.model.as_ref().unwrap().document.serialize().unwrap()).unwrap()
    })
}

fn texts(editor: &Entity<EditorPane>, cx: &mut VisualTestContext) -> Vec<String> {
    editor.read_with(cx, |editor, _| {
        let root = &editor.model.as_ref().unwrap().document.root;
        (0..root.children.len())
            .map(|index| inline_text(&root.children.get(index).unwrap().children))
            .collect()
    })
}

#[gpui::test]
fn replace_moves_to_the_next_match_and_replace_all_is_one_undo(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(
        cx,
        vec![
            paragraph("one fish two fish"),
            paragraph("red Fish blue fish"),
        ],
    );
    let editor = fixture.editor.clone();
    editor.update(cx, |editor, cx| {
        editor.find("fish", FindOptions::default(), cx)
    });
    assert_eq!(editor.update(cx, |editor, _| editor.find_status()), (0, 4));
    editor.update(cx, |editor, cx| {
        editor.find_step(true, cx);
        editor.replace_found("cat", false, cx);
    });
    // The replaced match is gone and the next one ("Fish") is current.
    assert_eq!(editor.update(cx, |editor, _| editor.find_status()), (1, 3));
    assert_eq!(
        texts(&editor, cx),
        ["one fish two cat", "red Fish blue fish"]
    );
    editor.update(cx, |editor, cx| {
        editor.find(
            "fish",
            FindOptions {
                case_sensitive: true,
                whole_word: false,
            },
            cx,
        );
        editor.replace_found("dog", true, cx);
    });
    assert_eq!(texts(&editor, cx), ["one dog two cat", "red Fish blue dog"]);
    assert_eq!(editor.update(cx, |editor, _| editor.find_status()), (0, 0));
    editor.update(cx, |editor, _| {
        editor.model.as_mut().unwrap().undo().unwrap()
    });
    assert_eq!(
        texts(&editor, cx),
        ["one fish two cat", "red Fish blue fish"]
    );
}

#[gpui::test]
fn a_dragged_timeline_note_drops_into_the_note_as_a_session_mention(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx, vec![paragraph("Agenda")]);
    let editor = fixture.editor.clone();
    let target = point(px(400.), px(20.));
    cx.simulate_mouse_down(
        point(px(50.), px(20.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    for position in [point(px(60.), px(20.)), target] {
        frame(cx);
        cx.simulate_mouse_move(position, MouseButton::Left, Modifiers::none());
    }
    frame(cx);
    assert!(editor.read_with(cx, |editor, _| editor.drop_cursor.is_some()));
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
    let content = body(&editor, cx)["content"][0]["content"].clone();
    let mention = content
        .as_array()
        .unwrap()
        .iter()
        .position(|node| node["type"] == "mention-@")
        .expect("session mention");
    assert_eq!(
        content[mention]["attrs"],
        json!({"id": "weekly", "type": "session", "label": "Weekly sync"})
    );
    assert!(
        content[mention + 1]["text"]
            .as_str()
            .unwrap()
            .starts_with(' ')
    );
}

#[gpui::test]
fn dropped_files_attach_at_the_drop_but_a_lone_recording_goes_to_the_note(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx, vec![paragraph("Photos")]);
    let editor = fixture.editor.clone();
    let vault = fixture.directory.path().join("vault");
    editor.update(cx, |editor, cx| editor.configure_attachments(vault, cx));
    let drop = |cx: &mut VisualTestContext, paths: Vec<PathBuf>| {
        let position = point(px(400.), px(20.));
        frame(cx);
        cx.simulate_event(FileDropEvent::Entered {
            position,
            paths: ExternalPaths(paths.into()),
        });
        frame(cx);
        cx.simulate_event(FileDropEvent::Pending { position });
        frame(cx);
        cx.simulate_event(FileDropEvent::Submit { position });
    };

    let recording = fixture.directory.path().join("call.m4a");
    std::fs::write(&recording, b"audio").unwrap();
    drop(cx, vec![recording.clone()]);
    let passed = fixture
        .harness
        .read_with(cx, |harness, _| harness.passed.clone());
    assert_eq!(*passed.borrow(), std::slice::from_ref(&recording));

    let photo = fixture.directory.path().join("photo.png");
    std::fs::write(&photo, b"\x89PNG\r\n\x1a\n").unwrap();
    drop(cx, vec![photo.clone()]);
    settle(cx, |cx| {
        body(&editor, cx)["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["type"] == "image")
    });
    let image = body(&editor, cx)["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["type"] == "image")
        .cloned()
        .unwrap();
    assert_eq!(image["attrs"]["mimeType"], "image/png");
    assert!(
        image["attrs"]["attachmentId"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert_eq!(passed.borrow().len(), 1);

    // With other files, the recording still goes to the note's upload while they attach.
    let session = editor.read_with(cx, |editor, _| editor.init.session_id.clone());
    drop(cx, vec![photo, recording]);
    let uploads = cx.update(|_, cx| crate::meeting::upload::Uploads::global(cx));
    settle(cx, |cx| {
        uploads.read_with(cx, |uploads, _| uploads.job(&session).is_some())
    });
    assert_eq!(passed.borrow().len(), 1);
}

#[gpui::test]
fn image_resizing_keeps_its_limits_and_stores_a_percentage(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(
        cx,
        vec![
            json!({"type": "image", "attrs": {"src": "https://example.com/a.png"}}),
            json!({"type": "paragraph"}),
        ],
    );
    let editor = fixture.editor.clone();
    let width = |cx: &mut VisualTestContext| {
        body(&editor, cx)["content"][0]["attrs"]["editorWidth"].clone()
    };
    let id = editor.read_with(cx, |editor, _| {
        editor
            .model
            .as_ref()
            .unwrap()
            .document
            .root
            .children
            .get(0)
            .unwrap()
            .id
    });
    for (delta, expected) in [(100., 63.), (-1000., 15.), (2000., 100.)] {
        editor.update(cx, |editor, cx| {
            editor.image_container_widths.insert(id, px(800.));
            editor.resize = Some(super::pane::ImageResize {
                id,
                start: 0,
                left: false,
                origin: px(0.),
                initial: px(400.),
                max: px(800.),
                width: px(400.),
            });
            editor.resize_move(px(delta), cx);
            editor.resize_commit(cx);
        });
        assert_eq!(width(cx), json!(expected));
    }
}

struct ClosedIssues;

impl crate::workspace::task::Github for ClosedIssues {
    fn get(
        &self,
        _: String,
    ) -> futures::future::BoxFuture<'static, desktop_runtime::Result<Value>> {
        Box::pin(async { Ok(json!({"state": "closed"})) })
    }
}

#[gpui::test]
fn a_plain_click_on_a_github_chip_opens_its_task_tab_and_leaves_the_caret(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(crate::workspace::task::GithubOverride(std::sync::Arc::new(
            ClosedIssues,
        )))
    });
    let chip = |kind: &str, number: u64| json!({"type": "appLink", "attrs": {"provider": "github", "kind": kind, "owner": "acme", "repo": "app", "number": number, "url": "https://github.com/acme/app"}});
    let (fixture, cx) = fixture(
        cx,
        vec![json!({"type": "paragraph", "content": [
            {"type": "text", "text": "Fix "}, chip("issue", 42), {"type": "text", "text": " and "}, chip("pull_request", 43)
        ]})],
    );
    let editor = fixture.editor.clone();
    let opened = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        let opened = opened.clone();
        cx.subscribe(&editor, move |_, request: &EditorRequest, _| {
            if let EditorRequest::OpenTask(route) = request {
                opened.borrow_mut().push(route.clone());
            }
        })
        .detach();
    });
    let laid_out = |cx: &mut VisualTestContext| {
        editor.read_with(cx, |editor, _| {
            editor.layouts.values().any(|layout| {
                layout
                    .row
                    .spans
                    .iter()
                    .any(|span| span.node.kind() == "appLink")
            })
        })
    };
    settle(cx, laid_out);
    let (target, caret) = editor.read_with(cx, |editor, _| {
        let layout = editor
            .layouts
            .values()
            .find(|layout| {
                layout
                    .row
                    .spans
                    .iter()
                    .any(|span| span.node.kind() == "appLink")
            })
            .expect("the paragraph is laid out");
        assert!(
            !layout.row.text.contains("appLink"),
            "the chip replaces the node's placeholder text"
        );
        let span = layout
            .row
            .spans
            .iter()
            .find(|span| span.node.kind() == "appLink")
            .unwrap();
        let start = layout.block_start + layout.row.start + span.position;
        let bounds = layout.bounds_for(start..start + span.units).unwrap();
        (bounds.center(), editor.model.as_ref().unwrap().selection)
    });
    cx.simulate_mouse_down(target, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
    assert_eq!(
        opened.borrow().as_slice(),
        [crate::workspace::navigation::Route::Task(
            "github_issue:acme/app#42 github_pr:acme/app#43".into()
        )]
    );
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.model.as_ref().unwrap().selection),
        caret
    );
}

/// A rich paste into a code block keeps every copied block, not only the first.
#[gpui::test]
fn a_rich_paste_into_code_keeps_every_copied_block(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(
        cx,
        vec![json!({"type": "codeBlock", "content": [{"type": "text", "text": "code"}]})],
    );
    let editor = fixture.editor.clone();
    let copied = Document::parse(
        json!({"type": "doc", "content": [paragraph("one"), paragraph("two")]})
            .to_string()
            .into(),
    )
    .unwrap();
    let everything = super::model::Selection {
        anchor: 0,
        head: copied.units(),
    };
    let payload = super::clipboard::copy(&copied, everything, "other").unwrap();
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        model.select(super::model::Selection::caret(
            model.document.edge_caret(true),
        ));
        editor.paste(payload.text, Some(payload.metadata), true, cx);
    });
    cx.run_until_parked();
    assert_eq!(texts(&editor, cx), ["codeone\n\ntwo"]);
}

/// Code paste normalizes its text off the foreground thread, so a large clipboard cannot
/// stall the app. The prepared paste lands only where the selection still is, in the same
/// document.
#[gpui::test]
fn a_code_paste_lands_only_if_the_selection_holds_while_it_is_prepared(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(
        cx,
        vec![json!({"type": "codeBlock", "content": [{"type": "text", "text": "code"}]})],
    );
    let editor = fixture.editor.clone();
    let end = editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let end = model.document.edge_caret(true);
        model.select(super::model::Selection::caret(end));
        editor.paste("\r\none\rtwo".into(), None, false, cx);
        end
    });
    cx.run_until_parked();
    assert_eq!(texts(&editor, cx), ["code\none\ntwo"]);
    editor.update(cx, |editor, cx| {
        editor.paste("three".into(), None, false, cx);
        let model = editor.model.as_mut().unwrap();
        model.select(super::model::Selection::caret(end - 1));
    });
    cx.run_until_parked();
    assert_eq!(texts(&editor, cx), ["code\none\ntwo"]);
    // A remote revision loaded meanwhile is a new model that can match the revision and caret.
    editor.update(cx, |editor, cx| {
        editor.paste("three".into(), None, false, cx);
        let model = editor.model.as_ref().unwrap();
        let (revision, selection) = (model.revision, model.selection);
        let remote = json!({"type": "doc", "content": [
            {"type": "codeBlock", "content": [{"type": "text", "text": "edit\none\ntwo"}]}
        ]});
        let mut model =
            super::model::EditorModel::new(Document::parse(remote.to_string().into()).unwrap());
        model.revision = revision;
        model.select(selection);
        editor.model = Some(model);
    });
    cx.run_until_parked();
    assert_eq!(texts(&editor, cx), ["edit\none\ntwo"]);
}

#[gpui::test]
fn image_resize_escape_cancels_and_clamps_to_narrow_container(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(
        cx,
        vec![
            json!({"type": "image", "attrs": {"src": "https://example.com/a.png", "editorWidth": 50}}),
            paragraph("below"),
        ],
    );
    let editor = fixture.editor.clone();
    let id = editor.read_with(cx, |editor, _| {
        editor
            .model
            .as_ref()
            .unwrap()
            .document
            .root
            .children
            .get(0)
            .unwrap()
            .id
    });

    // Escape during active resize drag cancels without altering stored editorWidth.
    editor.update_in(cx, |editor, window, cx| {
        editor.focus.focus(window, cx);
        editor.resize = Some(super::pane::ImageResize {
            id,
            start: 0,
            left: false,
            origin: px(0.),
            initial: px(400.),
            max: px(800.),
            width: px(600.),
        });
    });
    cx.simulate_keystrokes("escape");
    assert!(editor.read_with(cx, |editor, _| editor.resize.is_none()));
    assert_eq!(
        body(&editor, cx)["content"][0]["attrs"]["editorWidth"],
        json!(50)
    );

    // Narrow container width clamps resize_move even when resize.max started wider.
    editor.update(cx, |editor, cx| {
        editor.image_container_widths.insert(id, px(500.));
        editor.resize = Some(super::pane::ImageResize {
            id,
            start: 0,
            left: false,
            origin: px(0.),
            initial: px(300.),
            max: px(800.),
            width: px(300.),
        });
        editor.resize_move(px(1000.), cx);
        assert_eq!(editor.resize.as_ref().unwrap().max, px(500.));
        assert_eq!(editor.resize.as_ref().unwrap().width, px(500.));
        editor.resize_commit(cx);
    });
    assert_eq!(
        body(&editor, cx)["content"][0]["attrs"]["editorWidth"],
        json!(100.)
    );

    // Narrowing the column before mouse-up (without another pointer move) commits the
    // previewed capped width relative to the narrowed column instead of snapping.
    editor.update(cx, |editor, cx| {
        editor.image_container_widths.insert(id, px(500.));
        editor.resize = Some(super::pane::ImageResize {
            id,
            start: 0,
            left: false,
            origin: px(0.),
            initial: px(400.),
            max: px(800.),
            width: px(600.),
        });
        editor.resize_commit(cx);
    });
    assert_eq!(
        body(&editor, cx)["content"][0]["attrs"]["editorWidth"],
        json!(100.)
    );
}

struct StubSpellChecker {
    flagged: std::collections::HashSet<String>,
    ignored: std::sync::RwLock<std::collections::HashSet<String>>,
    learned: std::sync::RwLock<Vec<String>>,
}

impl StubSpellChecker {
    fn new(words: &[&str]) -> Self {
        Self {
            flagged: words.iter().map(|w| (*w).to_owned()).collect(),
            ignored: std::sync::RwLock::new(std::collections::HashSet::new()),
            learned: std::sync::RwLock::new(Vec::new()),
        }
    }
}

impl crate::platform::spellcheck::SpellChecker for StubSpellChecker {
    fn check(&self, text: &str) -> Vec<crate::platform::spellcheck::Misspelling> {
        let ignored = self.ignored.read().unwrap();
        crate::platform::spellcheck::tokenize_words(text)
            .into_iter()
            .filter(|r| {
                let word = &text[r.clone()];
                self.flagged.contains(word) && !ignored.contains(word)
            })
            .map(|range| crate::platform::spellcheck::Misspelling { range })
            .collect()
    }

    fn suggestions(&self, word: &str) -> Vec<String> {
        if word == "speling" {
            vec!["spelling".into()]
        } else {
            Vec::new()
        }
    }

    fn ignore(&self, word: &str) {
        self.ignored.write().unwrap().insert(word.to_owned());
    }

    fn learn(&self, word: &str) {
        self.ignored.write().unwrap().insert(word.to_owned());
        self.learned.write().unwrap().push(word.to_owned());
    }
}

#[gpui::test]
fn spellcheck_context_menu_replaces_ignores_learns_and_skips_code(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(
        cx,
        vec![
            paragraph("Fix speling and wrogn"),
            json!({"type": "codeBlock", "content": [{"type": "text", "text": "speling"}]}),
        ],
    );
    let editor = fixture.editor.clone();
    let stub = std::sync::Arc::new(StubSpellChecker::new(&["speling", "wrogn"]));
    editor.update(cx, |editor, cx| editor.set_spell_checker(stub.clone(), cx));

    let (para_id, code_id) = editor.read_with(cx, |editor, _| {
        let root = &editor.model.as_ref().unwrap().document.root;
        (
            root.children.get(0).unwrap().id,
            root.children.get(1).unwrap().id,
        )
    });
    settle(cx, |cx| {
        editor.read_with(cx, |editor, _| editor.row_misspellings(para_id).len() == 2)
    });
    assert!(editor.read_with(cx, |editor, _| editor.row_misspellings(code_id).is_empty()));

    // Right-click on "speling" opens the spellcheck menu with suggestion "spelling".
    let target = editor.read_with(cx, |editor, _| {
        let layout = editor.layouts.get(&para_id).unwrap();
        let rects = layout.byte_rects(4..11);
        rects[0].center()
    });
    cx.simulate_mouse_down(target, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(target, MouseButton::Right, Modifiers::none());
    let suggestions = editor.read_with(cx, |editor, _| {
        editor
            .spell_menu
            .as_ref()
            .expect("spell menu")
            .suggestions
            .clone()
    });
    assert_eq!(suggestions, ["spelling"]);

    // Accepting the first suggestion replaces "speling" with "spelling".
    editor.update_in(cx, |editor, window, cx| {
        editor.activate_spell_menu_selection(window, cx)
    });
    assert_eq!(texts(&editor, cx)[0], "Fix spelling and wrogn");

    // Learning "wrogn" notifies the backend and clears remaining misspellings.
    settle(cx, |cx| {
        editor.read_with(cx, |editor, _| editor.row_misspellings(para_id).len() == 1)
    });
    let target = editor.read_with(cx, |editor, _| {
        let layout = editor.layouts.get(&para_id).unwrap();
        let start = layout.row.text.find("wrogn").unwrap();
        layout.byte_rects(start..start + 5)[0].center()
    });
    cx.simulate_mouse_down(target, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(target, MouseButton::Right, Modifiers::none());
    editor.update_in(cx, |editor, window, cx| editor.learn_spelling(window, cx));
    settle(cx, |cx| {
        editor.read_with(cx, |editor, _| editor.row_misspellings(para_id).is_empty())
    });
    assert_eq!(*stub.learned.read().unwrap(), ["wrogn"]);
}

#[gpui::test]
fn spellcheck_skips_words_that_start_with_a_capital_letter(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx, vec![paragraph("Riya said speling to Riya and Wrogn")]);
    let editor = fixture.editor.clone();
    let stub = std::sync::Arc::new(StubSpellChecker::new(&["speling", "Riya", "Wrogn", "said"]));
    editor.update(cx, |editor, cx| editor.set_spell_checker(stub, cx));
    let para_id = editor.read_with(cx, |editor, _| {
        editor
            .model
            .as_ref()
            .unwrap()
            .document
            .root
            .children
            .get(0)
            .unwrap()
            .id
    });
    // "speling" and "said" are plain words the dictionary flagged: underlined. "Riya" and "Wrogn"
    // start with a capital letter: never.
    settle(cx, |cx| {
        editor.read_with(cx, |editor, _| editor.row_misspellings(para_id).len() == 2)
    });
    let words = editor.read_with(cx, |editor, _| {
        let layout = editor.layouts.get(&para_id).unwrap();
        editor
            .row_misspellings(para_id)
            .into_iter()
            .map(|range| layout.row.text[range].to_owned())
            .collect::<Vec<_>>()
    });
    assert_eq!(words, ["said", "speling"]);
}

#[gpui::test]
fn spellcheck_leaves_the_ai_written_summary_alone(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture_titled(
        cx,
        vec![paragraph("A plain speling mistake")],
        Some("Weekly sync"),
    );
    let editor = fixture.editor.clone();
    let stub = std::sync::Arc::new(StubSpellChecker::new(&["speling"]));
    editor.update(cx, |editor, cx| editor.set_spell_checker(stub, cx));
    let ids = editor.read_with(cx, |editor, _| {
        let root = &editor.model.as_ref().unwrap().document.root;
        (0..root.children.len())
            .map(|index| root.children.get(index).unwrap().id)
            .collect::<Vec<_>>()
    });
    for _ in 0..40 {
        frame(cx);
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(editor.read_with(cx, |editor, _| editor.ai_written));
    for id in ids {
        assert!(
            editor.read_with(cx, |editor, _| editor.row_misspellings(id).is_empty()),
            "nothing in a summary is underlined"
        );
    }
}

struct TitleAndEditorHarness {
    title: Entity<crate::ui::input::TextInput>,
    editor: Entity<EditorPane>,
}

impl Render for TitleAndEditorHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("title-and-editor")
            .size_full()
            .flex()
            .flex_col()
            .child(self.title.clone())
            .child(div().flex_1().child(self.editor.clone()))
    }
}

#[gpui::test]
fn title_and_editor_focus_transitions_preserve_cursor_and_transfer_text(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let (runtime, ready) = RuntimeHandle::start(Profile {
        database: directory.path().join("library.sqlite"),
    })
    .unwrap();
    block_on(ready.receive()).unwrap();
    let open = block_on(runtime.create_note("Focus".into()).unwrap().receive()).unwrap();
    let context = LaneContext {
        runtime: runtime.clone(),
    };
    cx.update(crate::ui::theme::UiFonts::init);

    let (harness, cx) = cx.add_window_view(|window, cx| {
        let title = cx.new(|cx| {
            let mut title_field = crate::ui::input::TextInput::new("Untitled", cx).breadcrumb();
            title_field.set_text("Hello world".into(), cx);
            title_field
        });
        let init = EditorInit {
            session_id: open.summary.id.clone(),
            document: open.note.unwrap(),
            return_focus: title.focus_handle(cx),
        };
        let editor = cx.new(|cx| EditorPane::new(context, init, window, cx));
        TitleAndEditorHarness { title, editor }
    });
    let (title, editor) = harness.read_with(cx, |h, _| (h.title.clone(), h.editor.clone()));
    settle(cx, |cx| editor.read_with(cx, |e, _| e.model.is_some()));
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let before = model.revision;
        let doc = Document::parse(
            json!({"type": "doc", "content": [paragraph("Body text")]})
                .to_string()
                .into(),
        )
        .unwrap();
        let res = model.replace_all(doc);
        editor.edited(before, res, cx);
    });
    frame(cx);

    // Tab from breadcrumb title moves focus to editor start.
    title.update_in(cx, |title, window, cx| {
        title.focus_handle(cx).focus(window, cx);
        title.buffer.move_to(0, false);
    });
    cx.simulate_keystrokes("tab");
    frame(cx);
    assert!(cx.update(|window, cx| editor.read(cx).focus.is_focused(window)));

    // Tab in plain paragraph is absorbed cleanly without emitting an error banner.
    cx.simulate_keystrokes("tab");
    frame(cx);
    assert!(cx.update(|window, cx| editor.read(cx).focus.is_focused(window)));
    assert!(editor.read_with(cx, |e, _| e.message.is_empty()));

    // Shift+Tab on first block returns focus to the breadcrumb title.
    cx.simulate_keystrokes("shift-tab");
    frame(cx);
    assert!(cx.update(|window, cx| title.focus_handle(cx).is_focused(window)));

    // Enter mid-title splits "Hello world" -> "Hello" in title and " world" prepended to editor.
    title.update_in(cx, |title, window, cx| {
        title.focus_handle(cx).focus(window, cx);
        title.buffer.move_to(5, false);
    });
    cx.simulate_keystrokes("enter");
    frame(cx);
    assert_eq!(title.read_with(cx, |t, _| t.buffer.text.clone()), "Hello");
    assert_eq!(texts(&editor, cx)[0], " worldBody text");
    assert!(cx.update(|window, cx| editor.read(cx).focus.is_focused(window)));

    // ArrowUp on first row returns focus back to title.
    cx.simulate_keystrokes("up");
    frame(cx);
    assert!(cx.update(|window, cx| title.focus_handle(cx).is_focused(window)));
}

#[gpui::test]
fn link_input_entity_commits_on_submit_prepopulates_and_dismisses(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx, vec![paragraph("visit takeaway")]);
    let editor = fixture.editor.clone();
    editor.update_in(cx, |editor, window, cx| {
        editor.focus.focus(window, cx);
        let model = editor.model.as_mut().unwrap();
        let start = model.document.edge_caret(false) + 6;
        model.select(super::model::Selection {
            anchor: start,
            head: start + 7,
        });
        editor.open_link_editor(window, cx);
    });
    frame(cx);
    let link_entity = editor.read_with(cx, |e, _| {
        e.link_input
            .as_ref()
            .expect("link input open")
            .input
            .clone()
    });
    assert!(cx.update(|window, cx| link_entity.focus_handle(cx).is_focused(window)));

    link_entity.update(cx, |input, cx| {
        input.set_text("https://takeaway.invalid".into(), cx)
    });
    cx.simulate_keystrokes("enter");
    frame(cx);
    assert!(editor.read_with(cx, |e, _| e.link_input.is_none()));
    assert!(cx.update(|window, cx| editor.read(cx).focus.is_focused(window)));
    assert_eq!(
        editor.read_with(cx, |e, _| e.model.as_ref().unwrap().active_link_href()),
        Some("https://takeaway.invalid".into())
    );

    // Reopening pre-populates existing href and Escape dismisses back to editor.
    editor.update_in(cx, |editor, window, cx| editor.open_link_editor(window, cx));
    frame(cx);
    let existing = editor.read_with(cx, |e, cx| {
        e.link_input
            .as_ref()
            .unwrap()
            .input
            .read(cx)
            .buffer
            .text
            .clone()
    });
    assert_eq!(existing, "https://takeaway.invalid");
    cx.simulate_keystrokes("escape");
    frame(cx);
    assert!(editor.read_with(cx, |e, _| e.link_input.is_none()));
    assert!(cx.update(|window, cx| editor.read(cx).focus.is_focused(window)));
}

#[gpui::test]
fn drag_scroll_sign_word_block_drag_and_cmd_a_shift_click(cx: &mut TestAppContext) {
    let viewport = gpui::Bounds::new(point(px(0.), px(100.)), gpui::size(px(400.), px(200.)));
    // Above viewport top scrolls UP (negative delta); below bottom scrolls DOWN (positive delta).
    assert!(super::pane::drag_scroll_delta(px(80.), viewport) < px(0.));
    assert!(super::pane::drag_scroll_delta(px(320.), viewport) > px(0.));
    assert_eq!(super::pane::drag_scroll_delta(px(200.), viewport), px(0.));

    let (fixture, cx) = fixture(
        cx,
        vec![paragraph("alpha beta gamma"), paragraph("second block")],
    );
    let editor = fixture.editor.clone();
    let (p1_id, p2_id) = editor.read_with(cx, |editor, _| {
        let root = &editor.model.as_ref().unwrap().document.root;
        (
            root.children.get(0).unwrap().id,
            root.children.get(1).unwrap().id,
        )
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| {
            e.layouts.contains_key(&p1_id) && e.layouts.contains_key(&p2_id)
        })
    });

    // Double-click "alpha" then drag into "gamma" extends by whole words ("alpha beta gamma").
    let (pt_alpha, pt_gamma, pt_second) = editor.read_with(cx, |e, _| {
        let l1 = e.layouts.get(&p1_id).unwrap();
        let l2 = e.layouts.get(&p2_id).unwrap();
        (
            l1.byte_rects(0..5)[0].center(),
            l1.byte_rects(11..16)[0].center(),
            l2.byte_rects(0..6)[0].center(),
        )
    });
    cx.simulate_event(gpui::MouseDownEvent {
        position: pt_alpha,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_mouse_move(pt_gamma, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(pt_gamma, MouseButton::Left, Modifiers::none());
    let sel = editor.read_with(cx, |e, _| e.model.as_ref().unwrap().selection);
    assert_eq!((sel.anchor, sel.head), (1, 17));

    // Triple-click paragraph 1 then drag into paragraph 2 extends across whole blocks.
    cx.simulate_event(gpui::MouseDownEvent {
        position: pt_alpha,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 3,
        first_mouse: false,
    });
    cx.simulate_mouse_move(pt_second, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(pt_second, MouseButton::Left, Modifiers::none());
    let sel = editor.read_with(cx, |e, _| e.model.as_ref().unwrap().selection);
    let end = editor.read_with(cx, |e, _| {
        e.model.as_ref().unwrap().document.edge_caret(true)
    });
    assert_eq!((sel.anchor, sel.head), (1, end));

    // Cmd+A followed by Shift-click in paragraph 2 extends cleanly without structural error.
    editor.update(cx, |e, _| {
        let model = e.model.as_mut().unwrap();
        model.select(super::model::Selection {
            anchor: 0,
            head: model.document.units(),
        });
    });
    cx.simulate_mouse_down(pt_second, MouseButton::Left, Modifiers::shift());
    cx.simulate_mouse_up(pt_second, MouseButton::Left, Modifiers::shift());
    let sel = editor.read_with(cx, |e, _| e.model.as_ref().unwrap().selection);
    assert_eq!(sel.anchor, 0);
    assert!(sel.head > 17);
    assert!(editor.read_with(cx, |e, _| e.message.is_empty()));
}

#[gpui::test]
fn accesskit_editor_actions_update_selection_and_plain_text(cx: &mut TestAppContext) {
    use crate::ui::a11y::TestA11ySink;

    let (fixture, cx) = fixture(cx, vec![paragraph("first line"), paragraph("second line")]);
    let editor = fixture.editor.clone();
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let before = model.revision;
        let res = model.replace_all_plain_text("one\ntwo");
        editor.edited(before, res, cx);
    });
    frame(cx);
    assert_eq!(texts(&editor, cx), ["one", "two"]);

    // Emit real AccessKit TextRuns and verify real emitted NodeIds resolve back into ProseMirror.
    editor.update(cx, |editor, _| {
        let model = editor.model.as_mut().unwrap();
        let mut sink = TestA11ySink::new(gpui::Role::MultilineTextInput);
        let map = super::accessibility::emit_editor_a11y(
            &mut sink,
            &model.document,
            super::model::Selection { anchor: 1, head: 4 },
            &editor.layouts,
            1.0,
            false,
        );
        sink.assert_valid_tree();
        let emitted = sink.parent.text_selection().expect("text selection");
        assert_eq!(map.resolve(emitted.anchor), Some(1));
        assert_eq!(map.resolve(emitted.focus), Some(4));
        *editor.a11y_map.borrow_mut() = map;
        let run1 = sink.parent.children()[1];
        let a = editor
            .a11y_map
            .borrow()
            .resolve(gpui::accesskit::TextPosition {
                node: run1,
                character_index: 0,
            })
            .expect("second paragraph start");
        let b = editor
            .a11y_map
            .borrow()
            .resolve(gpui::accesskit::TextPosition {
                node: run1,
                character_index: 3,
            })
            .expect("second paragraph end");
        model.select(super::model::Selection { anchor: a, head: b });
        assert_eq!(
            super::clipboard::copy(&model.document, model.selection, "doc")
                .unwrap()
                .text,
            "two"
        );
    });
}

#[gpui::test]
fn drop_on_image_boundary_preserves_selection_and_block_drop_agrees_with_model(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = fixture(
        cx,
        vec![
            paragraph("keep selected"),
            json!({"type": "image", "attrs": {"src": "https://example.com/a.png"}}),
            paragraph("abcdef"),
        ],
    );
    let editor = fixture.editor.clone();
    let img_end = editor.read_with(cx, |e, _| {
        let doc = &e.model.as_ref().unwrap().document;
        doc.root.children.prefix(2)
    });
    editor.update(cx, |e, cx| {
        let model = e.model.as_mut().unwrap();
        model.select(super::model::Selection {
            anchor: 1,
            head: 14,
        });
        let preview = super::AttachmentPreview {
            id: "pdf-1".into(),
            path: std::sync::Arc::new(PathBuf::from("/tmp/spec.pdf")),
            name: "spec.pdf".into(),
            mime: "application/pdf".into(),
            size: 128,
        };
        e.insert_attachments(
            vec![preview],
            Some(super::pane::DropTarget::BlockBoundary(img_end)),
            cx,
        );
    });
    let blocks = body(&editor, cx)["content"].as_array().unwrap().clone();
    assert_eq!(blocks[0]["content"][0]["text"], "keep selected");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[2]["type"], "paragraph");
    assert_eq!(blocks[3]["type"], "fileAttachment");
    assert_eq!(blocks[4]["content"][0]["text"], "abcdef");

    // Caret in first half of paragraph resolves before the paragraph; second half resolves after.
    editor.read_with(cx, |e, _| {
        let doc = &e.model.as_ref().unwrap().document;
        let para_idx = (0..doc.root.children.len())
            .find(|&i| {
                doc.root
                    .children
                    .get(i)
                    .is_some_and(|n| inline_text(&n.children) == "abcdef")
            })
            .unwrap();
        let para_start = doc.root.children.prefix(para_idx);
        assert_eq!(doc.top_level_drop_index(para_start + 2), para_idx);
        assert_eq!(doc.top_level_drop_index(para_start + 6), para_idx + 1);
    });
}

#[gpui::test]
fn title_enter_preserves_suffix_while_loading_and_splits_atom_only_notes(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let (runtime, ready) = RuntimeHandle::start(Profile {
        database: directory.path().join("library.sqlite"),
    })
    .unwrap();
    block_on(ready.receive()).unwrap();
    let open = block_on(runtime.create_note("Project".into()).unwrap().receive()).unwrap();
    let context = LaneContext {
        runtime: runtime.clone(),
    };
    cx.update(crate::ui::theme::UiFonts::init);

    let (harness, cx) = cx.add_window_view(|window, cx| {
        let title = cx.new(|cx| {
            let mut field = crate::ui::input::TextInput::new("Untitled", cx).breadcrumb();
            field.set_text("Project notes".into(), cx);
            field
        });
        let init = EditorInit {
            session_id: open.summary.id.clone(),
            document: open.note.unwrap(),
            return_focus: title.focus_handle(cx),
        };
        let editor = cx.new(|cx| EditorPane::new(context, init, window, cx));
        TitleAndEditorHarness { title, editor }
    });
    let (title, editor) = harness.read_with(cx, |h, _| (h.title.clone(), h.editor.clone()));
    settle(cx, |cx| editor.read_with(cx, |e, _| e.model.is_some()));

    // Simulate an unloaded editor model: Enter in title must keep the suffix intact.
    let saved_model = editor.update(cx, |e, _| e.model.take());
    frame(cx);
    title.update_in(cx, |t, window, cx| {
        t.focus_handle(cx).focus(window, cx);
        t.buffer.move_to(7, false);
    });
    cx.simulate_keystrokes("enter");
    frame(cx);
    assert_eq!(
        title.read_with(cx, |t, _| t.buffer.text.clone()),
        "Project notes"
    );

    // Restore model as a divider-only note: Enter transfers " notes" into a new paragraph.
    editor.update(cx, |e, cx| {
        e.model = saved_model;
        let model = e.model.as_mut().unwrap();
        let before = model.revision;
        let doc = Document::parse(
            json!({"type": "doc", "content": [{"type": "horizontalRule"}]})
                .to_string()
                .into(),
        )
        .unwrap();
        let res = model.replace_all(doc);
        e.edited(before, res, cx);
    });
    frame(cx);
    title.update_in(cx, |t, window, cx| {
        t.focus_handle(cx).focus(window, cx);
        t.buffer.move_to(7, false);
    });
    cx.simulate_keystrokes("enter");
    frame(cx);
    assert_eq!(title.read_with(cx, |t, _| t.buffer.text.clone()), "Project");
    let content = body(&editor, cx)["content"].as_array().unwrap().clone();
    assert_eq!(content[0]["content"][0]["text"], " notes");
    assert_eq!(content[1]["type"], "horizontalRule");
    assert!(cx.update(|window, cx| editor.read(cx).focus.is_focused(window)));
}

#[gpui::test]
fn select_all_clears_selected_image_and_macos_shifted_list_shortcuts_work(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(
        cx,
        vec![
            json!({"type": "image", "attrs": {"src": "https://example.com/a.png"}}),
            paragraph("keep me"),
        ],
    );
    let editor = fixture.editor.clone();
    let img_id = editor.read_with(cx, |e, _| {
        e.model
            .as_ref()
            .unwrap()
            .document
            .root
            .children
            .get(0)
            .unwrap()
            .id
    });
    editor.update_in(cx, |e, window, cx| {
        e.focus.focus(window, cx);
        e.selected_image = Some((0, img_id));
    });
    cx.simulate_keystrokes("secondary-a");
    frame(cx);
    assert!(editor.read_with(cx, |e, _| e.selected_image.is_none()));
    cx.simulate_keystrokes("backspace");
    frame(cx);
    assert_eq!(texts(&editor, cx), [""]);

    // Native macOS GPUI shifted list keystrokes (`&`, `*`, `(` with shift cleared).
    editor.update_in(cx, |e, window, cx| {
        let model = e.model.as_mut().unwrap();
        let before = model.revision;
        let res = model.replace_all_plain_text("item");
        e.edited(before, res, cx);
        e.focus.focus(window, cx);
    });
    let mut secondary = Modifiers::none();
    if cfg!(target_os = "macos") {
        secondary.platform = true;
    } else {
        secondary.control = true;
    }
    for (key, expected) in [("&", "orderedList"), ("*", "bulletList"), ("(", "taskList")] {
        editor.update(cx, |e, cx| {
            let model = e.model.as_mut().unwrap();
            let before = model.revision;
            let res = model.replace_all_plain_text("item");
            e.edited(before, res, cx);
        });
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke {
                modifiers: secondary,
                key: key.into(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        });
        frame(cx);
        assert_eq!(body(&editor, cx)["content"][0]["type"], expected);
    }
}

#[gpui::test]
fn spellcheck_discards_stale_menu_and_invalidates_on_formatting_and_generation(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = fixture(cx, vec![paragraph("Fix speling")]);
    let editor = fixture.editor.clone();
    let stub = std::sync::Arc::new(StubSpellChecker::new(&["speling"]));
    editor.update(cx, |e, cx| e.set_spell_checker(stub.clone(), cx));
    let para_id = editor.read_with(cx, |e, _| {
        e.model
            .as_ref()
            .unwrap()
            .document
            .root
            .children
            .get(0)
            .unwrap()
            .id
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| e.row_misspellings(para_id).len() == 1)
    });

    // Open menu on "speling", then mutate the document directly before applying suggestion.
    let target = editor.read_with(cx, |e, _| {
        e.layouts.get(&para_id).unwrap().byte_rects(4..11)[0].center()
    });
    cx.simulate_mouse_down(target, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(target, MouseButton::Right, Modifiers::none());
    assert!(editor.read_with(cx, |e, _| e.spell_menu.is_some()));

    editor.update_in(cx, |e, window, cx| {
        let model = e.model.as_mut().unwrap();
        model.replace(1..1, "Please ").unwrap();
        // Applying the stale suggestion must be discarded because revision changed.
        e.apply_spell_suggestion("spelling", window, cx);
    });
    assert_eq!(texts(&editor, cx)[0], "Please Fix speling");

    // Inline code formatting immediately invalidates cached misspellings on that word.
    editor.update(cx, |e, cx| {
        let model = e.model.as_mut().unwrap();
        let before = model.revision;
        let res = model.replace_all_plain_text("Fix speling");
        e.edited(before, res, cx);
    });
    let para_id = editor.read_with(cx, |e, _| {
        e.model
            .as_ref()
            .unwrap()
            .document
            .root
            .children
            .get(0)
            .unwrap()
            .id
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| e.row_misspellings(para_id).len() == 1)
    });
    editor.update(cx, |e, cx| {
        let model = e.model.as_mut().unwrap();
        let before = model.revision;
        model.select(super::model::Selection {
            anchor: 5,
            head: 12,
        });
        let res = model.toggle_mark("code");
        e.edited(before, res, cx);
    });
    frame(cx);
    assert!(
        editor.read_with(cx, |e, _| e.row_misspellings(para_id).is_empty()),
        "code-formatted word must not retain cached misspelling underline"
    );

    // Converting the block to a codeBlock also clears cached misspellings immediately.
    editor.update(cx, |e, cx| {
        let model = e.model.as_mut().unwrap();
        let before = model.revision;
        let res = model.replace_all_plain_text("Fix speling");
        e.edited(before, res, cx);
    });
    let para_id = editor.read_with(cx, |e, _| {
        e.model
            .as_ref()
            .unwrap()
            .document
            .root
            .children
            .get(0)
            .unwrap()
            .id
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| e.row_misspellings(para_id).len() == 1)
    });
    editor.update(cx, |e, cx| {
        let model = e.model.as_mut().unwrap();
        let before = model.revision;
        model.select(super::model::Selection::caret(1));
        let res = model.set_block("codeBlock", None);
        e.edited(before, res, cx);
    });
    frame(cx);
    assert!(
        editor.read_with(cx, |e, _| e.row_misspellings(para_id).is_empty()),
        "codeBlock must not retain cached paragraph misspellings"
    );
}

#[gpui::test]
fn link_editor_defers_remote_reload_and_modifier_click_hits_last_glyph_and_hard_break_paints(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = fixture(
        cx,
        vec![
            json!({"type": "paragraph", "content": [
                {"type": "text", "text": "visit "},
                {"type": "text", "text": "takeaway", "marks": [{"type": "link", "attrs": {"href": "https://takeaway.invalid"}}]},
                {"type": "text", "text": " plain"}
            ]}),
            json!({"type": "paragraph", "content": [
                {"type": "text", "text": "a"},
                {"type": "hardBreak"},
                {"type": "text", "text": "b"}
            ]}),
        ],
    );
    let editor = fixture.editor.clone();
    let (p1_id, p2_id) = editor.read_with(cx, |e, _| {
        let root = &e.model.as_ref().unwrap().document.root;
        (
            root.children.get(0).unwrap().id,
            root.children.get(1).unwrap().id,
        )
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| {
            e.layouts.contains_key(&p1_id) && e.layouts.contains_key(&p2_id)
        })
    });

    // Hard-break-only selection produces a visible sliver rectangle on the preceding visual row.
    editor.read_with(cx, |e, _| {
        let l2 = e.layouts.get(&p2_id).unwrap();
        let rects = l2.byte_rects(1..2);
        assert_eq!(rects.len(), 1);
        assert!(rects[0].size.width > px(0.));
    });

    // Modifier-click on the right edge of the final glyph of a link still activates the link.
    let opened = Rc::new(RefCell::new(Vec::<String>::new()));
    let opened_sub = opened.clone();
    cx.update(|_, cx| {
        cx.subscribe(&editor, move |_, event, _| {
            if let crate::contracts::EditorEvent::OpenLink(url) = event {
                opened_sub.borrow_mut().push(url.to_string());
            }
        })
        .detach();
    });
    let right_edge_of_link = editor.read_with(cx, |e, _| {
        let l1 = e.layouts.get(&p1_id).unwrap();
        let rect = l1.byte_rects(6..13)[0];
        point(rect.right() - px(0.5), rect.center().y)
    });
    let mut secondary = Modifiers::none();
    if cfg!(target_os = "macos") {
        secondary.platform = true;
    } else {
        secondary.control = true;
    }
    cx.simulate_mouse_down(right_edge_of_link, MouseButton::Left, secondary);
    cx.simulate_mouse_up(right_edge_of_link, MouseButton::Left, secondary);
    assert_eq!(*opened.borrow(), ["https://takeaway.invalid"]);

    // Flush so the editor is genuinely clean; blurring outside the editing session reloads remote.
    let flushed = editor.update(cx, |e, _| e.flush());
    block_on(flushed).unwrap().unwrap();
    settle(cx, |cx| editor.read_with(cx, |e, _| !e.is_dirty()));

    let mut remote_snapshot = editor.read_with(cx, |e, _| e.init.document.clone());
    remote_snapshot.observed_seq = None;
    remote_snapshot.updated_at = "2099-01-01T00:00:01.000Z".into();
    remote_snapshot.body = json!({"type": "doc", "content": [paragraph("remote body")]})
        .to_string()
        .into();

    // Focusing link URL field on a clean editor preserves selection and defers the remote reload.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    editor.update_in(cx, |e, window, cx| {
        e.focus.focus(window, cx);
    });
    frame(cx);
    editor.update_in(cx, |e, window, cx| {
        e.apply_external_revision(remote_snapshot.clone(), window, cx);
        let model = e.model.as_mut().unwrap();
        model.select(super::model::Selection { anchor: 1, head: 6 });
        e.open_link_editor(window, cx);
    });
    frame(cx);
    assert_eq!(texts(&editor, cx)[0], "visit takeaway plain");
    let sel = editor.read_with(cx, |e, _| e.model.as_ref().unwrap().selection);
    assert_eq!((sel.anchor, sel.head), (1, 6));

    // Blurring the link input outside the editor drains the deferred remote revision.
    editor.update_in(cx, |e, window, cx| {
        e.init.return_focus.focus(window, cx);
    });
    frame(cx);
    assert!(editor.read_with(cx, |e, _| e.link_input.is_none()));
    settle(cx, |cx| texts(&editor, cx) == ["remote body"]);
    editor.read_with(cx, |e, _| {
        assert_eq!(
            e.message, "",
            "clean deferred remote reload must clear stale notice without showing a banner"
        );
    });

    // Submitting a URL while another remote revision is deferred applies the link cleanly.
    let mut remote_snapshot_2 = remote_snapshot;
    remote_snapshot_2.observed_seq = None;
    remote_snapshot_2.updated_at = "2099-01-01T00:00:02.000Z".into();
    remote_snapshot_2.body = json!({"type": "doc", "content": [paragraph("remote body 2")]})
        .to_string()
        .into();
    editor.update_in(cx, |e, window, cx| {
        e.focus.focus(window, cx);
    });
    frame(cx);
    editor.update_in(cx, |e, window, cx| {
        e.apply_external_revision(remote_snapshot_2, window, cx);
        let model = e.model.as_mut().unwrap();
        model.select(super::model::Selection { anchor: 1, head: 7 });
        e.open_link_editor(window, cx);
    });
    frame(cx);
    let link_input = editor.read_with(cx, |e, _| e.link_input.as_ref().unwrap().input.clone());
    link_input.update(cx, |i, cx| i.set_text("https://example.com".into(), cx));
    cx.simulate_keystrokes("enter");
    frame(cx);
    assert_eq!(
        editor.read_with(cx, |e, _| e.model.as_ref().unwrap().active_link_href()),
        Some("https://example.com".into())
    );
}

#[gpui::test]
fn cut_after_select_all_and_shift_left_removes_leading_image_consistently(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(
        cx,
        vec![
            json!({"type": "image", "attrs": {"src": "https://example.com/a.png"}}),
            paragraph("abc"),
        ],
    );
    let editor = fixture.editor.clone();
    editor.update_in(cx, |e, window, cx| {
        e.focus.focus(window, cx);
    });
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_keystrokes("shift-left");
    cx.simulate_keystrokes("secondary-x");
    frame(cx);

    let clip = cx.read_from_clipboard().expect("cut wrote clipboard");
    let meta = clip.metadata().expect("slice metadata");
    assert!(meta.contains("\"type\":\"image\""));
    assert_eq!(
        clip.text().as_deref(),
        Some("![](https://example.com/a.png)\n\nab")
    );

    let doc = body(&editor, cx);
    let blocks = doc["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["type"], "paragraph");
    assert_eq!(texts(&editor, cx), ["c"]);
}

#[gpui::test]
fn dropping_attachment_onto_nested_image_inserts_into_list_item(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(
        cx,
        vec![json!({
            "type": "bulletList",
            "content": [{
                "type": "listItem",
                "content": [
                    paragraph("before"),
                    {"type": "image", "attrs": {"src": "https://example.com/nested.png"}},
                    paragraph("after")
                ]
            }]
        })],
    );
    let editor = fixture.editor.clone();
    let (img_id, img_pos, nested_img_end) = editor.read_with(cx, |e, _| {
        use super::sequence::Measured;
        let doc = &e.model.as_ref().unwrap().document;
        let node = doc.node(&[0, 0, 1]).unwrap();
        let pos = doc.position_at_path(&[0, 0, 1]).unwrap();
        (node.id, pos, pos + node.units())
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| e.image_bounds.contains_key(&img_id))
    });
    let img_bounds = editor.read_with(cx, |e, _| e.image_bounds.get(&img_id).unwrap().1);

    // Nested image must not initiate a top-level BlockDrag when dragged across the note.
    cx.simulate_mouse_down(img_bounds.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(img_bounds.center().x, img_bounds.top() - px(24.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    assert!(
        !cx.update(|_, cx| cx.has_active_drag()),
        "nested image should not register a top-level BlockDrag"
    );
    cx.simulate_mouse_up(
        point(img_bounds.center().x, img_bounds.top() - px(24.)),
        MouseButton::Left,
        Modifiers::none(),
    );

    // Exercise `drop_hit` end-to-end over the nested image's top and bottom halves.
    let top_point = point(img_bounds.center().x, img_bounds.top() + px(1.));
    let bottom_point = point(img_bounds.center().x, img_bounds.bottom() - px(1.));
    let (top_target, bottom_target) = editor.read_with(cx, |e, _| {
        (e.drop_hit(top_point, true), e.drop_hit(bottom_point, true))
    });
    assert_eq!(
        top_target,
        Some(super::pane::DropTarget::BlockBoundary(img_pos))
    );
    assert_eq!(
        bottom_target,
        Some(super::pane::DropTarget::BlockBoundary(nested_img_end))
    );

    let preview = super::AttachmentPreview {
        id: "att-pdf".into(),
        name: "report.pdf".into(),
        mime: "application/pdf".into(),
        size: 12,
        path: std::sync::Arc::new(PathBuf::from("/tmp/report.pdf")),
    };
    editor.update(cx, |e, cx| {
        e.insert_attachments(vec![preview], bottom_target, cx);
    });
    let doc = body(&editor, cx);
    let item_children = doc["content"][0]["content"][0]["content"]
        .as_array()
        .unwrap();
    assert_eq!(item_children.len(), 4);
    assert_eq!(item_children[1]["type"], "image");
    assert_eq!(item_children[2]["type"], "fileAttachment");
    assert_eq!(item_children[2]["attrs"]["attachmentId"], "att-pdf");
}

#[gpui::test]
fn partial_cut_across_image_only_first_cell_preserves_table_columns_and_failed_cut_keeps_clipboard(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = fixture(
        cx,
        vec![json!({
            "type": "table",
            "content": [
                {
                    "type": "tableRow",
                    "content": [
                        {
                            "type": "tableCell",
                            "attrs": {"colspan": 1, "rowspan": 1, "colwidth": [120]},
                            "content": [{"type": "image", "attrs": {"src": "https://example.com/a.png"}}]
                        },
                        {
                            "type": "tableCell",
                            "content": [paragraph("ab")]
                        }
                    ]
                },
                {
                    "type": "tableRow",
                    "content": [
                        {"type": "tableCell", "content": [paragraph("c")]},
                        {"type": "tableCell", "content": [paragraph("d")]}
                    ]
                }
            ]
        })],
    );
    let editor = fixture.editor.clone();
    editor.update_in(cx, |e, window, cx| {
        e.focus.focus(window, cx);
    });
    cx.simulate_keystrokes("secondary-a");
    for _ in 0..5 {
        cx.simulate_keystrokes("shift-left");
    }
    cx.simulate_keystrokes("secondary-x");
    frame(cx);

    let clip = cx.read_from_clipboard().expect("cut wrote clipboard");
    assert!(clip.metadata().unwrap().contains("\"type\":\"image\""));
    assert_eq!(
        clip.text().as_deref(),
        Some("![](https://example.com/a.png)\n\na")
    );

    let doc = body(&editor, cx);
    let rows = doc["content"][0]["content"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let row0 = rows[0]["content"].as_array().unwrap();
    assert_eq!(
        row0.len(),
        2,
        "first row must retain both columns: {row0:?}"
    );
    assert_eq!(row0[0]["type"], "tableCell");
    assert_eq!(
        row0[0]["attrs"],
        json!({"colspan": 1, "rowspan": 1, "colwidth": [120]})
    );
    assert_eq!(
        row0[0]["content"],
        json!([{"type": "paragraph", "content": []}])
    );
    assert_eq!(row0[1]["content"][0]["content"][0]["text"], "b");
    let row1 = rows[1]["content"].as_array().unwrap();
    assert_eq!(row1.len(), 2);
    assert_eq!(row1[0]["content"][0]["content"][0]["text"], "c");
    assert_eq!(row1[1]["content"][0]["content"][0]["text"], "d");

    // Failed Cut (selection containing a future/unknown node) must report error without
    // mutating the clipboard.
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("keep-clipboard".into()));
    editor.update_in(cx, |e, window, cx| {
        let model = e.model.as_mut().unwrap();
        let before = model.revision;
        let doc = Document::parse(
            json!({
                "type": "doc",
                "content": [
                    {"type": "futureWidget"},
                    paragraph("ab")
                ]
            })
            .to_string()
            .into(),
        )
        .unwrap();
        let res = model.replace_all(doc);
        e.edited(before, res, cx);
        e.focus.focus(window, cx);
    });
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_keystrokes("shift-left");
    cx.simulate_keystrokes("secondary-x");
    frame(cx);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("keep-clipboard".into())
    );
    let doc = body(&editor, cx);
    assert_eq!(doc["content"][0]["type"], "futureWidget");
    assert_eq!(doc["content"][1]["content"][0]["text"], "ab");
}

#[gpui::test]
fn a11y_editor_map_preserves_soft_wrap_end_affinity_round_trip(cx: &mut TestAppContext) {
    use crate::ui::a11y::TestA11ySink;

    let long_line = "word ".repeat(45);
    let (fixture, cx) = fixture(cx, vec![paragraph(long_line.trim_end())]);
    let editor = fixture.editor.clone();
    let p_id = editor.read_with(cx, |e, _| {
        e.model
            .as_ref()
            .unwrap()
            .document
            .root
            .children
            .get(0)
            .unwrap()
            .id
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| e.layouts.contains_key(&p_id))
    });

    let (run0_id, run0_len, run1_id, wrap_doc_pos) = editor.read_with(cx, |editor, _| {
        let model = editor.model.as_ref().unwrap();
        let mut sink = TestA11ySink::new(gpui::Role::MultilineTextInput);
        let map = super::accessibility::emit_editor_a11y_with_affinity(
            &mut sink,
            &model.document,
            model.selection,
            false,
            &editor.layouts,
            1.0,
            false,
        );
        sink.assert_valid_tree();
        let children = sink.parent.children();
        assert!(
            children.len() >= 2,
            "expected wrapped paragraph to emit >= 2 TextRuns, got {}",
            children.len()
        );
        let run0 = children[0];
        let run1 = children[1];
        let run0_len = sink
            .nodes
            .get(&run0)
            .expect("run0 node")
            .character_lengths()
            .len();
        let (pos0, wrap0) = map
            .resolve_with_affinity(gpui::accesskit::TextPosition {
                node: run0,
                character_index: run0_len,
            })
            .expect("resolve wrap end");
        let (pos1, wrap1) = map
            .resolve_with_affinity(gpui::accesskit::TextPosition {
                node: run1,
                character_index: 0,
            })
            .expect("resolve next row start");
        assert_eq!(pos0, pos1, "soft-wrap boundary shares one document offset");
        assert!(wrap0, "end of nonfinal wrapped row must set wrap_end");
        assert!(!wrap1, "start of next wrapped row must clear wrap_end");
        (run0, run0_len, run1, pos0)
    });

    // Install map and drive EditorPane::apply_a11y_selection targeting the end of row 0.
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_ref().unwrap();
        let mut sink = TestA11ySink::new(gpui::Role::MultilineTextInput);
        let map = super::accessibility::emit_editor_a11y_with_affinity(
            &mut sink,
            &model.document,
            model.selection,
            false,
            &editor.layouts,
            1.0,
            false,
        );
        *editor.a11y_map.borrow_mut() = map;
        let pos = gpui::accesskit::TextPosition {
            node: run0_id,
            character_index: run0_len,
        };
        editor.apply_a11y_selection(
            gpui::accesskit::TextSelection {
                anchor: pos,
                focus: pos,
            },
            cx,
        );
    });
    editor.read_with(cx, |editor, _| {
        assert!(
            editor.wrap_end,
            "apply_a11y_selection must preserve wrap_end"
        );
        assert_eq!(editor.model.as_ref().unwrap().selection.head, wrap_doc_pos);

        // Re-emitting with focus_wrap_end == true lands focus on run0 end, not run1 start.
        let model = editor.model.as_ref().unwrap();
        let mut sink = TestA11ySink::new(gpui::Role::MultilineTextInput);
        super::accessibility::emit_editor_a11y_with_affinity(
            &mut sink,
            &model.document,
            model.selection,
            editor.wrap_end,
            &editor.layouts,
            1.0,
            false,
        );
        let emitted = sink.parent.text_selection().expect("emitted selection");
        assert_eq!(
            emitted.focus,
            gpui::accesskit::TextPosition {
                node: run0_id,
                character_index: run0_len,
            }
        );
    });

    // Targeting start of row 1 clears wrap_end and re-emits focus on run1 start.
    editor.update(cx, |editor, cx| {
        let pos = gpui::accesskit::TextPosition {
            node: run1_id,
            character_index: 0,
        };
        editor.apply_a11y_selection(
            gpui::accesskit::TextSelection {
                anchor: pos,
                focus: pos,
            },
            cx,
        );
    });
    editor.read_with(cx, |editor, _| {
        assert!(!editor.wrap_end);
        let model = editor.model.as_ref().unwrap();
        let mut sink = TestA11ySink::new(gpui::Role::MultilineTextInput);
        super::accessibility::emit_editor_a11y_with_affinity(
            &mut sink,
            &model.document,
            model.selection,
            editor.wrap_end,
            &editor.layouts,
            1.0,
            false,
        );
        let emitted = sink.parent.text_selection().expect("emitted selection");
        assert_eq!(
            emitted.focus,
            gpui::accesskit::TextPosition {
                node: run1_id,
                character_index: 0,
            }
        );
    });
}

#[gpui::test]
fn unmark_text_on_clean_or_read_only_editor_does_not_publish_to_journal(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;

    let (fixture, cx) = fixture(cx, vec![paragraph("Clean body")]);
    let editor = fixture.editor.clone();
    let runtime = fixture._runtime.clone();
    let doc_id = editor.read_with(cx, |e, _| e.init.document.id.clone());

    // Flush the fixture's initial edit so both editor and SaveJournal are genuinely clean.
    let flushed = editor.update(cx, |e, _| e.flush());
    block_on(flushed).unwrap().unwrap();
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| {
            !e.is_dirty() && e.journal.as_ref().is_some_and(|j| j.is_clean())
        })
    });

    let updated_at = || -> String {
        let id = doc_id.clone();
        block_on(
            runtime
                .submit(move |services| async move {
                    Ok(
                        sqlx::query_scalar("SELECT updated_at FROM session_documents WHERE id = ?")
                            .bind(id.0.as_ref())
                            .fetch_one(services.db.pool())
                            .await
                            .unwrap(),
                    )
                })
                .unwrap()
                .receive(),
        )
        .unwrap()
    };
    let clean_updated_at = updated_at();

    // 1. Spurious IME unmark_text on a clean writable editor must not publish/dirty SaveJournal.
    editor.update_in(cx, |e, window, cx| {
        EntityInputHandler::unmark_text(e, window, cx);
    });
    cx.run_until_parked();
    editor.read_with(cx, |e, _| {
        assert!(!e.is_dirty());
        assert!(e.journal.as_ref().unwrap().is_clean());
    });
    assert_eq!(updated_at(), clean_updated_at);

    // 2. Spurious IME unmark_text on a read-only editor must never publish/write to SQLite.
    editor.update_in(cx, |e, window, cx| {
        e.set_read_only(true, cx);
        EntityInputHandler::unmark_text(e, window, cx);
    });
    cx.run_until_parked();
    editor.read_with(cx, |e, _| {
        assert!(!e.is_dirty());
        assert!(e.journal.as_ref().unwrap().is_clean());
    });
    assert_eq!(updated_at(), clean_updated_at);

    // 3. Real IME composition on a writable editor stays unpublished until unmark_text commits.
    editor.update_in(cx, |e, window, cx| {
        e.set_read_only(false, cx);
        let start = e.model.as_ref().unwrap().document.edge_caret(true);
        e.model
            .as_mut()
            .unwrap()
            .select(super::model::Selection::caret(start));
        EntityInputHandler::replace_and_mark_text_in_range(e, None, " 漢", None, window, cx);
    });
    editor.read_with(cx, |e, _| {
        assert!(e.is_dirty());
        assert!(e.model.as_ref().unwrap().composing());
        assert!(e.journal.as_ref().unwrap().is_clean());
    });
    editor.update_in(cx, |e, window, cx| {
        EntityInputHandler::unmark_text(e, window, cx);
    });
    let flushed = editor.update(cx, |e, _| e.flush());
    block_on(flushed).unwrap().unwrap();
    settle(cx, |cx| editor.read_with(cx, |e, _| !e.is_dirty()));
    assert_eq!(texts(&editor, cx), ["Clean body 漢"]);
}

#[gpui::test]
fn ime_unmark_while_read_only_clears_mark_without_writing_and_preserves_caret_on_unlock(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler;

    // Lock mid-composition -> unmark clears mark without publishing ->
    // unlock alone publishes to SaveJournal -> move caret + type inserts at new caret; close-path
    // flush after read-only unmark succeeds cleanly, while a remotely deleted note with an
    // unpublished IME edit immediately returns Conflict instead of hanging.
    let (fixture, cx) = fixture(cx, vec![paragraph("Body")]);
    let editor = fixture.editor.clone();
    let flushed = editor.update(cx, |e, _| e.flush());
    block_on(flushed).unwrap().unwrap();
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| {
            !e.is_dirty() && e.journal.as_ref().is_some_and(|j| j.is_clean())
        })
    });

    editor.update_in(cx, |e, window, cx| {
        let end = e.model.as_ref().unwrap().document.edge_caret(true);
        e.model
            .as_mut()
            .unwrap()
            .select(super::model::Selection::caret(end));
        EntityInputHandler::replace_and_mark_text_in_range(e, None, " 漢", None, window, cx);
        e.set_read_only(true, cx);
        EntityInputHandler::unmark_text(e, window, cx);
    });
    cx.run_until_parked();
    editor.read_with(cx, |e, _| {
        assert!(!e.model.as_ref().unwrap().composing());
        assert!(e.model.as_ref().unwrap().marked_range().is_none());
        assert!(
            e.journal.as_ref().unwrap().is_clean(),
            "unmark_text while read-only must not write to SaveJournal"
        );
    });

    let before_unlock_save_seq =
        editor.read_with(cx, |e, _| e.saved_snapshot().map_or(0, |(seq, _)| seq));
    editor.update(cx, |e, cx| {
        e.set_read_only(false, cx);
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| {
            e.saved_snapshot().is_some_and(|(seq, snapshot)| {
                seq > before_unlock_save_seq && snapshot.body.contains("Body 漢")
            })
        })
    });
    editor.update_in(cx, |e, window, cx| {
        e.model
            .as_mut()
            .unwrap()
            .select(super::model::Selection::caret(1));
        EntityInputHandler::replace_text_in_range(e, None, "x", window, cx);
    });
    let flushed = editor.update(cx, |e, _| e.flush());
    block_on(flushed).unwrap().unwrap();
    settle(cx, |cx| editor.read_with(cx, |e, _| !e.is_dirty()));
    assert_eq!(texts(&editor, cx), ["xBody 漢"]);

    // Close-path sequence: compose -> lock -> unmark -> flush while still read-only.
    editor.update_in(cx, |e, window, cx| {
        let end = e.model.as_ref().unwrap().document.edge_caret(true);
        e.model
            .as_mut()
            .unwrap()
            .select(super::model::Selection::caret(end));
        EntityInputHandler::replace_and_mark_text_in_range(e, None, " end", None, window, cx);
        e.set_read_only(true, cx);
        EntityInputHandler::unmark_text(e, window, cx);
    });
    assert!(editor.read_with(cx, |e, _| e.journal.as_ref().unwrap().is_clean()));
    let flushed = editor.update(cx, |e, _| e.flush());
    block_on(flushed).unwrap().unwrap();
    settle(cx, |cx| editor.read_with(cx, |e, _| !e.is_dirty()));
    assert_eq!(texts(&editor, cx), ["xBody 漢 end"]);

    // Deleted note with an unpublished IME edit: compose -> unlock -> compose -> lock -> unmark ->
    // remote delete watch arrives -> flush returns Conflict immediately instead of hanging.
    editor.update_in(cx, |e, window, cx| {
        e.set_read_only(false, cx);
        let end = e.model.as_ref().unwrap().document.edge_caret(true);
        e.model
            .as_mut()
            .unwrap()
            .select(super::model::Selection::caret(end));
        EntityInputHandler::replace_and_mark_text_in_range(e, None, " gone", None, window, cx);
        e.set_read_only(true, cx);
        EntityInputHandler::unmark_text(e, window, cx);
        e.handle_watch_result(
            Ok(desktop_runtime::DocumentWatchEvent::Absent { observed_seq: None }),
            window,
            cx,
        );
    });
    assert!(editor.read_with(cx, |e, _| {
        e.is_dirty() && e.is_remotely_deleted() && e.journal.as_ref().unwrap().is_clean()
    }));
    let mut deleted_flush = editor.update(cx, |e, _| e.flush());
    assert!(
        matches!(
            deleted_flush.try_recv(),
            Ok(Some(Err(desktop_runtime::ServiceError::Conflict)))
        ),
        "flushing a remotely deleted note with an unpublished IME edit must immediately return Conflict"
    );
}

#[gpui::test]
fn read_only_guards_paste_image_and_drop_files_and_vault_switch_ignores_stale_callbacks(
    cx: &mut TestAppContext,
) {
    const ONE_PX_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    let (fixture, cx) = fixture(cx, vec![paragraph("Guarded note")]);
    let editor = fixture.editor.clone();
    let runtime = fixture._runtime.clone();
    let vault_a = fixture.directory.path().join("vault-a");
    let vault_b = fixture.directory.path().join("vault-b");
    let session = editor.read_with(cx, |e, _| e.init.session_id.clone());

    editor.update(cx, |e, cx| e.configure_attachments(vault_a.clone(), cx));

    let count_attachments = || -> i64 {
        let sess = session.clone();
        block_on(
            runtime
                .submit(move |services| async move {
                    Ok(sqlx::query_scalar(
                        "SELECT COUNT(*) FROM session_attachments WHERE session_id = ?",
                    )
                    .bind(sess.0.as_ref())
                    .fetch_one(services.db.pool())
                    .await
                    .unwrap())
                })
                .unwrap()
                .receive(),
        )
        .unwrap()
    };

    // 1. Read-only mode blocks paste_image and drop_files BEFORE touching vault or SQLite.
    let dropped_png = fixture.directory.path().join("blocked.png");
    std::fs::write(&dropped_png, ONE_PX_PNG).unwrap();
    editor.update_in(cx, |e, window, cx| {
        e.set_read_only(true, cx);
        e.paste_image(
            gpui::Image::from_bytes(gpui::ImageFormat::Png, ONE_PX_PNG.to_vec()),
            cx,
        );
        e.drop_files(std::slice::from_ref(&dropped_png), window, cx);
    });
    cx.run_until_parked();
    frame(cx);
    assert_eq!(count_attachments(), 0);
    assert!(
        !vault_a.exists(),
        "read-only paste/drop must not write to vault"
    );
    assert_eq!(texts(&editor, cx), ["Guarded note"]);
    editor.read_with(cx, |e, _| {
        assert!(!e.is_attachment_importing());
        assert!(e.pending_attachment_preview().is_none());
    });

    // 2. drop_files rejects a stale drop target when the document changes during async copy,
    // retaining the already-imported file as PendingInsert so inserting at the current caret
    // reuses it without duplicating files or catalog rows.
    let count_vault_files = |vault: &std::path::Path| -> usize {
        let dir = vault
            .join("sessions")
            .join(session.0.as_ref())
            .join("attachments");
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.path().is_file())
                    .count()
            })
            .unwrap_or(0)
    };
    editor.update(cx, |e, cx| e.set_read_only(false, cx));
    let (gate_tx, gate_rx) = futures::channel::oneshot::channel::<()>();
    let gate = runtime
        .submit(move |_| async move {
            let _ = gate_rx.await;
            Ok(())
        })
        .unwrap();
    editor.update_in(cx, |e, window, cx| {
        e.drop_files(std::slice::from_ref(&dropped_png), window, cx);
        // Mutate the document before the async drop copy completes.
        let model = e.model.as_mut().unwrap();
        let before = model.revision;
        let res = model.replace(1..1, "Edited ");
        e.edited(before, res, cx);
    });
    assert!(editor.read_with(cx, |e, _| e.is_attachment_importing()));
    gate_tx.send(()).unwrap();
    block_on(gate.receive()).unwrap();
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| !e.is_attachment_importing())
    });
    assert_eq!(texts(&editor, cx), ["Edited Guarded note"]);
    assert!(
        !body(&editor, cx).to_string().contains("\"image\""),
        "stale UTF-16 DropTarget must not mutate a changed document"
    );
    assert_eq!(count_attachments(), 1);
    assert_eq!(count_vault_files(&vault_a), 1);
    editor.read_with(cx, |e, _| {
        assert!(
            e.message.contains("Document changed"),
            "expected stale-drop notice, got: {}",
            e.message
        );
        assert_eq!(
            e.pending_attachment_previews().len(),
            1,
            "committed stale-drop import must be retained for cursor insertion"
        );
    });
    // Inserting the retained import reuses the existing copy and catalog row without duplicates.
    editor.update(cx, |e, cx| e.insert_pending_attachment(cx));
    assert!(body(&editor, cx).to_string().contains("\"image\""));
    assert_eq!(count_attachments(), 1);
    assert_eq!(count_vault_files(&vault_a), 1);
    editor.read_with(cx, |e, _| {
        assert!(e.pending_attachment_previews().is_empty());
    });

    // 2b. A paste_image import finishing during a temporary read-only lock retains its committed
    // preview as PendingInsert without mutating the locked document, and inserts once unlocked.
    let (lock_gate_tx, lock_gate_rx) = futures::channel::oneshot::channel::<()>();
    let lock_gate = runtime
        .submit(move |_| async move {
            let _ = lock_gate_rx.await;
            Ok(())
        })
        .unwrap();
    editor.update(cx, |e, cx| {
        e.paste_image(
            gpui::Image::from_bytes(gpui::ImageFormat::Png, ONE_PX_PNG.to_vec()),
            cx,
        );
        e.set_read_only(true, cx);
    });
    assert!(editor.read_with(cx, |e, _| e.is_attachment_importing()));
    lock_gate_tx.send(()).unwrap();
    block_on(lock_gate.receive()).unwrap();
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| !e.is_attachment_importing())
    });
    assert_eq!(
        body(&editor, cx).to_string().matches("\"image\"").count(),
        1,
        "locked document must not be mutated when import finishes"
    );
    assert_eq!(count_attachments(), 2);
    assert_eq!(count_vault_files(&vault_a), 2);
    editor.read_with(cx, |e, _| {
        assert_eq!(
            e.pending_attachment_previews().len(),
            1,
            "committed paste import must be retained across temporary read-only lock"
        );
    });
    // Cancelling a subsequent picker or failing a subsequent drop must preserve the pending preview.
    let missing_file = fixture.directory.path().join("does-not-exist.pdf");
    editor.update_in(cx, |e, window, cx| {
        e.set_read_only(false, cx);
        let epoch = e.attachment_epoch;
        let doc_id = e.init.document.id.clone();
        e.begin_attachment_import(epoch);
        e.finish_picker_attachment_import(epoch, &doc_id, Ok(None), cx);
        assert!(
            !e.is_attachment_importing() && e.pending_attachment_previews().len() == 1,
            "cancelling a subsequent picker must preserve pending attachments"
        );
        e.drop_files(std::slice::from_ref(&missing_file), window, cx);
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| !e.is_attachment_importing())
    });
    editor.read_with(cx, |e, _| {
        assert_eq!(
            e.pending_attachment_previews().len(),
            1,
            "a failed subsequent drop must preserve existing pending attachments"
        );
    });
    editor.update(cx, |e, cx| {
        e.insert_pending_attachment(cx);
    });
    assert_eq!(
        body(&editor, cx).to_string().matches("\"image\"").count(),
        2
    );
    assert_eq!(count_attachments(), 2);
    assert_eq!(count_vault_files(&vault_a), 2);
    editor.read_with(cx, |e, _| {
        assert!(e.pending_attachment_previews().is_empty());
    });

    // 3. A stale attachment preview callback is ignored across a vault switch.
    editor.update(cx, |e, _| e.message.clear());
    let service_a = editor
        .read_with(cx, |e, _| e.attachment_service())
        .expect("vault-a service");
    let spec_path = fixture.directory.path().join("spec.pdf");
    std::fs::write(&spec_path, b"%PDF-1.7-vault-a").unwrap();
    let imported = block_on(service_a.import(session.clone(), spec_path)).unwrap();
    let doc_id = imported.id.clone();

    // Hold the runtime DB queue while preview resolution is in flight against vault-a, then
    // switch to vault-b before releasing the queue.
    let (vault_gate_tx, vault_gate_rx) = futures::channel::oneshot::channel::<()>();
    let vault_gate = runtime
        .submit(move |_| async move {
            let _ = vault_gate_rx.await;
            Ok(())
        })
        .unwrap();
    editor.update(cx, |e, cx| {
        e.request_attachment_preview(doc_id.clone(), true, cx);
    });
    assert!(editor.read_with(cx, |e, _| e.has_pending_attachment_tasks()));
    editor.update(cx, |e, cx| {
        e.configure_attachments(vault_b.clone(), cx);
    });
    vault_gate_tx.send(()).unwrap();
    block_on(vault_gate.receive()).unwrap();
    // Deterministically wait for every stale vault-a operation and UI callback to drain.
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| !e.has_pending_attachment_tasks())
    });

    editor.read_with(cx, |e, _| {
        assert!(
            e.attachment_preview_path(&doc_id).is_none(),
            "stale vault-a preview completion must not poison vault-b cache"
        );
        assert!(
            e.message.is_empty(),
            "stale vault-a callbacks must not overwrite vault-b status: {}",
            e.message
        );
    });
}

#[gpui::test]
fn typing_projects_edited_and_new_blocks_synchronously_without_stale_frame_or_scroll_jump(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = fixture(cx, vec![paragraph("First"), paragraph("Hello")]);
    let editor = fixture.editor.clone();
    // Ensure initial layout is recorded and viewport sits at block 0.
    frame(cx);
    assert_eq!(
        editor.read_with(cx, |e, _| e.list.logical_scroll_top().item_ix),
        0
    );

    // Place caret at the end of the second paragraph and type without draining background tasks.
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let end = model.document.units() - 1;
        model.select(super::model::Selection::caret(end));
        let before = model.revision;
        let result = model.type_text(end..end, " world");
        editor.edited(before, result, cx);
    });
    // Typing at the end of an already-visible paragraph must not snap the viewport to that block.
    assert_eq!(
        editor.read_with(cx, |e, _| e.list.logical_scroll_top().item_ix),
        0
    );

    // Render a single frame (without running background tasks): the edited block must already be
    // projected and recorded in `layouts`, not waiting on `projecting`.
    frame(cx);
    editor.read_with(cx, |editor, _| {
        assert!(editor.projecting.is_empty());
        let model = editor.model.as_ref().unwrap();
        let node = model.document.root.children.get(1).unwrap();
        let projected = editor
            .projection
            .get(&node.id)
            .expect("edited block projected on first frame");
        assert!(std::sync::Arc::ptr_eq(&projected.source, node));
        let layout = editor
            .layouts
            .get(&node.id)
            .expect("edited block layout recorded on first frame");
        assert_eq!(layout.row.text.as_ref(), "Hello world");
    });

    // Splitting creates a brand-new block ID (uncached); typing into it must also render on frame 1
    // instead of flashing an empty 28px placeholder box.
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let before = model.revision;
        let result = model.split_block().and_then(|()| {
            let caret = model.selection.head;
            model.type_text(caret..caret, "Next")
        });
        editor.edited(before, result, cx);
    });
    frame(cx);
    editor.read_with(cx, |editor, _| {
        assert!(editor.projecting.is_empty());
        let model = editor.model.as_ref().unwrap();
        let node = model.document.root.children.get(2).unwrap();
        let projected = editor
            .projection
            .get(&node.id)
            .expect("new block projected on first frame");
        assert!(std::sync::Arc::ptr_eq(&projected.source, node));
        let layout = editor
            .layouts
            .get(&node.id)
            .expect("new block layout recorded on first frame");
        assert_eq!(layout.row.text.as_ref(), "Next");
    });

    // Cross-paragraph replace that shrinks the block count resets the list scroll anchor; the
    // caret in a tall document scrolled to the bottom must still be brought back onscreen.
    let many: Vec<Value> = (0..60).map(|i| paragraph(&format!("Line {i}"))).collect();
    let fragment =
        Document::parse(json!({"type": "doc", "content": many}).to_string().into()).expect("doc");
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let before = model.revision;
        let result = model.replace_all(fragment);
        editor.edited(before, result, cx);
    });
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let end = model.document.units() - 1;
        model.select(super::model::Selection::caret(end));
        editor.reveal_caret();
        cx.notify();
    });
    frame(cx);
    assert!(
        editor.read_with(cx, |e, _| e.list.logical_scroll_top().item_ix > 0),
        "editor should be scrolled down to the tail of the document"
    );
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let end = model.document.units() - 1;
        // Select from inside paragraph 58 across paragraph 59 and replace with a longer single line.
        let start = end - "Line 59".len() - 4;
        model.select(super::model::Selection {
            anchor: start,
            head: end,
        });
        let before = model.revision;
        let result = model.replace(start..end, "pasted replacement line longer than both");
        editor.edited(before, result, cx);
    });
    frame(cx);
    editor.read_with(cx, |editor, _| {
        let model = editor.model.as_ref().unwrap();
        let last = model.document.root.children.get(58).unwrap();
        assert!(
            editor.list.logical_scroll_top().item_ix > 0,
            "cross-paragraph replace must keep the viewport scrolled near the caret"
        );
        let layout = editor
            .layouts
            .get(&last.id)
            .expect("merged caret paragraph must remain visible after list reset");
        assert!(
            layout
                .row
                .text
                .contains("pasted replacement line longer than both")
        );
    });

    // Pruning past 128 cached blocks must keep offscreen tables cached and, when a background
    // projection completes on an anchored table, preserve the viewport's scroll offset inside it.
    let table = json!({
        "type": "table",
        "content": (0..25).map(|r| json!({
            "type": "tableRow",
            "content": [{"type": "tableCell", "content": [paragraph(&format!("Cell {r}"))]}]
        })).collect::<Vec<_>>()
    });
    let mut blocks = vec![table];
    blocks.extend((0..140).map(|i| paragraph(&format!("Paragraph {i}"))));
    let table_doc = Document::parse(json!({"type": "doc", "content": blocks}).to_string().into())
        .expect("table doc");
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let before = model.revision;
        let result = model.replace_all(table_doc);
        // Keep the caret outside the table so it takes the background-projection path.
        let end = model.document.units() - 1;
        model.select(super::model::Selection::caret(end));
        editor.edited(before, result, cx);
    });
    let table_id = editor.read_with(cx, |e, _| {
        e.model
            .as_ref()
            .unwrap()
            .document
            .root
            .children
            .get(0)
            .unwrap()
            .id
    });
    editor.update(cx, |editor, cx| {
        editor.list.scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
        cx.notify();
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| e.projection.contains_key(&table_id))
    });
    // Force cache eviction and verify an uncached background rebuild preserves scroll offset.
    editor.update(cx, |editor, cx| {
        editor.list.scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(120.),
        });
        editor.projection.remove(&table_id);
        cx.notify();
    });
    settle(cx, |cx| {
        editor.read_with(cx, |e, _| e.projection.contains_key(&table_id))
    });
    frame(cx);
    assert_eq!(
        editor.read_with(cx, |e, _| e.list.logical_scroll_top()),
        gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(120.),
        }
    );
}

#[test]
fn an_already_saved_remote_image_is_never_handed_to_the_loader() {
    use super::pane::loadable_image_source;
    for src in ["https://example.com/a.png", "HTTP://example.com/a.png"] {
        assert!(loadable_image_source(src).is_none(), "{src}");
    }
    assert!(loadable_image_source("/Users/me/a.png").is_some());
}
