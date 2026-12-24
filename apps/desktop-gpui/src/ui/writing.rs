//! The one "being written" state: a small spinner, what is being written, and calm grey lines in
//! its shape. Nothing moves when the Mac asks for reduced motion.

use std::time::Duration;

use gpui::{Animation, AnimationExt, AnyElement, ElementId, div, prelude::*, px, relative};

use crate::ui::{a11y::Accessible, motion, theme::Theme};

#[derive(Clone, Copy)]
pub enum Shape {
    Transcript,
    Notes,
}

impl Shape {
    /// Each line's share of the column's width and its height; no width is a gap.
    fn lines(self) -> &'static [(f32, f32)] {
        match self {
            // Two turns of speech: a speaker's name, then what they said.
            Self::Transcript => &[
                (0.16, 12.),
                (0.94, 10.),
                (0.72, 10.),
                (0.0, 10.),
                (0.14, 12.),
                (0.9, 10.),
                (0.55, 10.),
            ],
            // A heading, a paragraph, a gap, a shorter paragraph.
            Self::Notes => &[
                (0.42, 14.),
                (0.94, 10.),
                (0.88, 10.),
                (0.71, 10.),
                (0.0, 6.),
                (0.9, 10.),
                (0.58, 10.),
            ],
        }
    }
}

/// The placeholder lines alone, with a slow wave of light running down them.
pub fn lines(shape: Shape, colors: Theme) -> gpui::Stateful<gpui::Div> {
    let still = motion::reduced();
    div()
        .id("writing-lines")
        .w_full()
        .max_w(px(560.))
        .flex()
        .flex_col()
        .gap(px(9.))
        .children(
            shape
                .lines()
                .iter()
                .enumerate()
                .map(move |(index, &(width, height))| {
                    let grey = colors
                        .muted_foreground
                        .opacity(if width == 0. { 0. } else { 0.16 });
                    let line = div()
                        .h(px(height))
                        .w(relative(width))
                        .rounded(px(height / 2.))
                        .bg(grey);
                    if still || width == 0. {
                        return line.into_any_element();
                    }
                    let offset = index as f32 * 0.11;
                    line.with_animation(
                        ElementId::NamedInteger("writing-line".into(), index as u64),
                        Animation::new(Duration::from_millis(2200)).repeat(),
                        move |line, delta| {
                            let wave = ((delta - offset) * std::f32::consts::TAU).cos() * 0.5 + 0.5;
                            line.opacity(0.55 + 0.45 * wave)
                        },
                    )
                    .into_any_element()
                }),
        )
}

/// `label` over the lines, fading in; VoiceOver reads the label as a status. A `count` is its
/// text and the share done, under a thin bar: read on request, never announced as it moves.
pub fn writing(
    id: &'static str,
    label: &'static str,
    shape: Shape,
    colors: Theme,
    count: Option<(String, f32)>,
) -> AnyElement {
    let heading = div()
        .id("writing-label")
        .a11y_status(label, false)
        .flex()
        .items_center()
        .gap_2()
        .text_sm()
        .line_height(px(20.))
        .text_color(colors.muted_foreground)
        .when(!motion::reduced(), |row| {
            row.child(crate::meeting::widgets::spinner(
                id,
                14.,
                colors.muted_foreground,
            ))
        })
        .child(label);
    let view = div()
        .id(id)
        .debug_selector(move || id.into())
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(heading)
        .children(count.map(|(text, share)| bar(text, share, colors)))
        .child(lines(shape, colors));
    motion::enter(id, view)
}

fn bar(text: String, share: f32, colors: Theme) -> impl IntoElement {
    div()
        .id("writing-count")
        .a11y_text(text.clone())
        .w_full()
        .max_w(px(560.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .text_xs()
        .text_color(colors.muted_foreground)
        .child(text)
        .child(
            div()
                .h(px(3.))
                .w_full()
                .rounded(px(1.5))
                .bg(colors.muted_foreground.opacity(0.16))
                .child(
                    div()
                        .h_full()
                        .w(relative(share.clamp(0., 1.)))
                        .rounded(px(1.5))
                        .bg(colors.muted_foreground.opacity(0.7)),
                ),
        )
}
