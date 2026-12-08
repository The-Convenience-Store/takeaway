//! The app's one motion vocabulary: how new content arrives. Every animation uses these
//! timings and the same deceleration, and all of it stops when macOS asks to reduce motion.

use std::{cell::Cell, time::Duration, time::Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, ElementId, IntoElement, Styled, ease_out_quint, px,
};

/// Menus and popovers: quick enough to feel instant.
pub const FAST: Duration = Duration::from_millis(120);
/// Pages and panels.
pub const BASE: Duration = Duration::from_millis(200);
/// How far arriving content rises, in points.
const RISE: f32 = 6.;

/// A page, panel or step arriving: fades in while rising a few points. Give it an id that
/// changes with the content, so each new page animates and a re-render does not.
pub fn enter<E: IntoElement + Styled + 'static>(
    id: impl Into<ElementId>,
    element: E,
) -> AnyElement {
    if reduced() {
        return element.into_any_element();
    }
    element
        .with_animation(
            id,
            Animation::new(BASE).with_easing(ease_out_quint()),
            |element, progress| {
                element
                    .opacity(progress)
                    .relative()
                    .top(px(RISE * (1. - progress)))
            },
        )
        .into_any_element()
}

/// A menu or popover arriving: a short fade, with no movement that could shift its anchor.
pub fn fade<E: IntoElement + Styled + 'static>(id: impl Into<ElementId>, element: E) -> AnyElement {
    if reduced() {
        return element.into_any_element();
    }
    element
        .with_animation(
            id,
            Animation::new(FAST).with_easing(ease_out_quint()),
            |element, progress| element.opacity(progress),
        )
        .into_any_element()
}

/// Whether macOS has Reduce motion on. Read at most once a second, since rendering asks
/// often and the setting rarely changes.
pub fn reduced() -> bool {
    thread_local! {
        static CACHE: Cell<Option<(Instant, bool)>> = const { Cell::new(None) };
    }
    CACHE.with(|cache| match cache.get() {
        Some((read, value)) if read.elapsed() < Duration::from_secs(1) => value,
        _ => {
            let value = system_reduce_motion();
            cache.set(Some((Instant::now(), value)));
            value
        }
    })
}

#[cfg(target_os = "macos")]
fn system_reduce_motion() -> bool {
    use objc2::{class, msg_send, runtime::AnyObject, runtime::Bool};
    // SAFETY: NSWorkspace's shared instance and this property exist on every supported macOS.
    unsafe {
        let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        if workspace.is_null() {
            return false;
        }
        let reduce: Bool = msg_send![workspace, accessibilityDisplayShouldReduceMotion];
        reduce.as_bool()
    }
}

#[cfg(not(target_os = "macos"))]
fn system_reduce_motion() -> bool {
    false
}
