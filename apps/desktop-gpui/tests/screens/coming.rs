//! A note with some words and the rest still on its way: 62 of 86 minutes written.

use super::*;

pub(super) fn capture_rest(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    profile: &std::path::Path,
    out: &std::path::Path,
) {
    let waiting = profile.join("vault/sessions/s-retro/audio-recovery");
    std::fs::create_dir_all(&waiting).unwrap();
    for minute in 62..86 {
        let (start, end) = (minute * 60_000, (minute + 1) * 60_000);
        std::fs::write(waiting.join(format!("1-{start}-{end}-{start}.mp3")), b"x").unwrap();
    }
    // The view counts every two seconds.
    cx.advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    capture(cx, window, out, "transcript-rest");
    std::fs::remove_dir_all(waiting).unwrap();
}

/// `TAKEAWAY_SCREENS_ONLY=note-end` captures only this (`top-bar`: see [`top_bar`]): long clean notes scrolled to the end,
/// their last line and the caret above the Ask box. `false` for any other run.
pub(super) fn only_one_scene(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) -> bool {
    match std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() {
        Ok("top-bar") => {
            top_bar(cx, window, runtime, out);
            return true;
        }
        Ok("note-end") => {}
        _ => return false,
    }
    script(runtime, include_str!("late/long-notes.sql"));
    open(cx, window, Route::Session(SessionId("s-long".into())));
    click(cx, window, 600., 300.);
    type_text(cx, window, &["cmd-down"]);
    capture(cx, window, out, "note-end-above-ask");
    true
}

/// Every screen with a top bar, a hosted note while recording, and that note at the smallest window.
fn top_bar(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    sql(
        runtime,
        "INSERT OR REPLACE INTO app_settings (id, value_json) VALUES
            ('current_stt_provider', '\"takeaway\"'), ('current_stt_model', '\"cloud\"')",
    );
    for (route, name) in [
        (Route::Empty, "top-bar-home"),
        (Route::Calendar, "top-bar-calendar"),
        (Route::Folders, "top-bar-folders"),
        (Route::Templates, "top-bar-templates"),
        (Route::Settings("app".into()), "top-bar-settings"),
    ] {
        open(cx, window, route);
        capture(cx, window, out, name);
    }
    let standup = SessionId("s-standup".into());
    set_live(cx, Some(recording(standup.clone(), SessionMode::Active)));
    open(cx, window, Route::Session(standup));
    capture(cx, window, out, "top-bar-recording");
    cx.update_window(window.into(), |_, window, cx| {
        window.resize(size(px(500.), px(500.)));
        window.bounds_changed(cx);
    })
    .unwrap();
    settle(cx);
    capture(cx, window, out, "top-bar-smallest");
}
