//! The Edit review tab, the note's pending-edits banner and their shared apply/decline
//! actions.

use std::{sync::Arc, time::Duration};

use desktop_runtime::{CancellationToken, Result, RuntimeHandle};
use gpui::{
    App, Context, Div, EventEmitter, Global, Render, SharedString, Stateful, Task, WeakEntity,
    Window, div, prelude::*, px,
};
use serde_json::json;

use super::{
    navigation::Route,
    proposals::{self, Proposal},
    shell::WorkspaceView,
};
use crate::ui::a11y::Accessible;
use crate::{
    meeting::{ai_view::AiViewServices, model::failure, tools::Approvals},
    ui::theme::{MEDIUM, Theme, radius, theme},
};

/// Bumped whenever a proposal is created, applied or declined, so banners refresh at once.
#[derive(Default)]
pub struct ProposalRevision(pub u64);
impl Global for ProposalRevision {}

pub fn bump(cx: &mut App) {
    cx.default_global::<ProposalRevision>().0 += 1;
}

fn approvals(cx: &App) -> Option<Approvals> {
    cx.try_global::<AiViewServices>()
        .map(|services| services.approvals.clone())
}

/// A small button: outline, or the primary fill.
pub fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
    enabled: bool,
    colors: &Theme,
) -> Stateful<Div> {
    let colors = *colors;
    div()
        .id(id.into())
        .h_7()
        .px_3()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .gap_2()
        .rounded(radius::CONTROL)
        .text_xs()
        .line_height(px(16.))
        .font_weight(MEDIUM)
        .map(|button| {
            if primary {
                button
                    .bg(colors.primary)
                    .text_color(colors.primary_foreground)
                    .when(enabled, |button| {
                        button.hover(move |style| style.bg(colors.primary.opacity(0.9)))
                    })
            } else {
                button
                    .border_1()
                    .border_color(colors.input)
                    .bg(colors.background)
                    .text_color(colors.foreground)
                    .when(enabled, |button| {
                        button.hover(move |style| {
                            style.bg(colors.accent).text_color(colors.accent_foreground)
                        })
                    })
            }
        })
        .when(enabled, |button| button.cursor_pointer())
        .when(!enabled, |button| button.opacity(0.5))
        .a11y_disabled(!enabled)
        .map(|button| {
            let label = label.into();
            button.a11y_button(label.clone()).child(label)
        })
}

/// Updates the proposal, answers a
/// waiting chat edit, then closes its review tab.
pub fn decide(
    runtime: RuntimeHandle,
    workspace: WeakEntity<WorkspaceView>,
    id: Arc<str>,
    approved: bool,
    cx: &mut App,
) -> Task<Result<()>> {
    let approvals = approvals(cx);
    // A chat action has no stored proposal; the waiting tool writes once approved.
    let action = approvals
        .as_ref()
        .and_then(|approvals| approvals.get(&id))
        .is_some_and(|edit| edit.source.as_ref() == crate::meeting::tools::ACTION_SOURCE);
    cx.spawn(async move |cx| {
        if action {
        } else if approved {
            proposals::apply(&runtime, id.clone()).await?;
        } else {
            proposals::decline(&runtime, id.clone()).await?;
        }
        if let Some(approvals) = approvals {
            approvals.resolve(&id, approved);
        }
        cx.update(|cx| {
            bump(cx);
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.close_route(&Route::Edit(id), cx)
            });
        });
        Ok(())
    })
}

#[derive(Clone, Debug, PartialEq)]
struct Edit {
    session_id: Arc<str>,
    memo: bool,
    action: bool,
    target_id: Arc<str>,
    current: Arc<str>,
    proposed: Arc<str>,
    source: Arc<str>,
}

impl Edit {
    fn from_proposal(proposal: Proposal) -> Option<Self> {
        (proposal.status.as_ref() == "pending").then(|| Self {
            memo: proposal.memo(),
            action: false,
            session_id: proposal.session_id,
            target_id: proposal.target_id,
            current: proposal.current,
            proposed: proposal.proposed,
            source: proposal.source,
        })
    }
}

pub struct EditReview {
    pub id: Arc<str>,
    runtime: RuntimeHandle,
    workspace: WeakEntity<WorkspaceView>,
    loading: bool,
    edit: Option<Edit>,
    session_title: Option<String>,
    summary_title: Option<String>,
    lines: Vec<DiffLine>,
    busy: bool,
    error: Option<String>,
}

impl EditReview {
    pub fn new(
        id: Arc<str>,
        runtime: RuntimeHandle,
        workspace: WeakEntity<WorkspaceView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let pending = approvals(cx).and_then(|approvals| approvals.get(&id));
        let edit = pending.map(|edit| Edit {
            session_id: edit.session_id,
            memo: edit.target == crate::meeting::tools::EditTarget::Memo,
            action: edit.source.as_ref() == crate::meeting::tools::ACTION_SOURCE,
            target_id: match edit.target {
                crate::meeting::tools::EditTarget::Summary(id) => id,
                crate::meeting::tools::EditTarget::Memo => "".into(),
            },
            current: edit.current,
            proposed: edit.proposed,
            source: edit.source,
        });
        // Leaving the review declines a
        // chat edit that is still waiting; CLI and MCP proposals stay pending.
        cx.on_release(|this: &mut Self, cx| {
            if let Some(approvals) = approvals(cx)
                && approvals
                    .get(&this.id)
                    .is_some_and(|edit| !matches!(edit.source.as_ref(), "cli" | "mcp"))
            {
                approvals.resolve(&this.id, false);
            }
        })
        .detach();
        let mut review = Self {
            id,
            runtime,
            workspace,
            loading: edit.is_none(),
            lines: Vec::new(),
            edit,
            session_title: None,
            summary_title: None,
            busy: false,
            error: None,
        };
        review.load(cx);
        review
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let (runtime, id, known) = (self.runtime.clone(), self.id.clone(), self.edit.clone());
        if let Some(edit) = &self.edit {
            self.lines = diff(&edit.current, &edit.proposed);
        }
        cx.spawn(async move |this, cx| {
            let edit = match known {
                Some(edit) => Some(edit),
                None => proposals::load(&runtime, id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(Edit::from_proposal),
            };
            let titles = match &edit {
                Some(edit) => titles(&runtime, edit).await.unwrap_or_default(),
                None => (None, None),
            };
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                if let Some(edit) = &edit {
                    this.lines = diff(&edit.current, &edit.proposed);
                }
                this.edit = edit;
                (this.session_title, this.summary_title) = titles;
                cx.notify();
            });
        })
        .detach();
    }

    fn review(&mut self, approved: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let task = decide(
            self.runtime.clone(),
            self.workspace.clone(),
            self.id.clone(),
            approved,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if let Err(error) = task.await {
                let _ = this.update(cx, |this, cx| {
                    this.busy = false;
                    this.error = Some(error.to_string());
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }
}

async fn titles(runtime: &RuntimeHandle, edit: &Edit) -> Result<(Option<String>, Option<String>)> {
    let (session, target) = (edit.session_id.clone(), edit.target_id.clone());
    let rows = runtime
        .read(CancellationToken::new(), move |services| async move {
            services
                .executor
                .execute(
                    "SELECT (SELECT title FROM sessions WHERE id = ?1 AND deleted_at IS NULL AND (locked = 0 OR id IN (SELECT value FROM json_each(?3)))) AS session_title, (SELECT title FROM session_documents WHERE id = ?2 AND deleted_at IS NULL AND session_id IN (SELECT id FROM sessions WHERE locked = 0 OR id IN (SELECT value FROM json_each(?3)))) AS summary_title".into(),
                    vec![json!(session), json!(target), crate::meeting::access::param()],
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    let title = |key: &str| {
        rows.first()
            .and_then(|row| row[key].as_str())
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
    };
    Ok((title("session_title"), title("summary_title")))
}

impl Render for EditReview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let centered = |text: &'static str| {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(colors.muted_foreground)
                .child(text)
        };
        let Some(edit) = self.edit.clone() else {
            return if self.loading {
                centered(crate::i18n::t("Loading edit…", cx))
            } else {
                centered(crate::i18n::t("This edit is no longer pending.", cx))
            };
        };
        let untitled_session = crate::i18n::t("Untitled session", cx);
        let subtitle = if edit.action {
            crate::i18n::t("Proposed change", cx).to_owned()
        } else if edit.memo {
            crate::i18n::t("Memo", cx).to_owned()
        } else {
            self.summary_title
                .clone()
                .unwrap_or_else(|| crate::i18n::t("Clean notes", cx).to_owned())
        };
        let decline_label = crate::i18n::t("Decline", cx);
        let apply_label = if edit.action {
            crate::i18n::t("Apply", cx)
        } else if edit.memo {
            crate::i18n::t("Apply to memo", cx)
        } else {
            crate::i18n::t("Apply to summary", cx)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_3()
                    .border_b_1()
                    .border_color(colors.border)
                    .px_4()
                    .py_3()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(19.5))
                                    .font_weight(MEDIUM)
                                    .text_color(colors.foreground)
                                    .child(
                                        self.session_title
                                            .clone()
                                            .unwrap_or_else(|| untitled_session.to_owned()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .text_color(colors.muted_foreground)
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .gap_2()
                            .child(
                                button("edit-decline", decline_label, false, !self.busy, &colors)
                                    .when(!self.busy, |button| {
                                        button.on_click(
                                            cx.listener(|this, _, _, cx| this.review(false, cx)),
                                        )
                                    }),
                            )
                            .child(
                                button("edit-apply", apply_label, true, !self.busy, &colors).when(
                                    !self.busy,
                                    |button| {
                                        button.on_click(
                                            cx.listener(|this, _, _, cx| this.review(true, cx)),
                                        )
                                    },
                                ),
                            ),
                    ),
            )
            .when_some(self.error.clone(), |view, error| {
                view.child(
                    div()
                        .bg(colors.alert)
                        .px_4()
                        .py_2()
                        .text_size(px(13.))
                        .line_height(px(19.5))
                        .text_color(colors.alert_foreground)
                        .child(error),
                )
            })
            .child(
                div()
                    .id("edit-diff")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(diff_view(&self.lines, colors, cx)),
            )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Change {
    Same,
    Removed,
    Added,
}

#[derive(Clone, Debug, PartialEq)]
struct DiffLine {
    change: Change,
    text: SharedString,
}

/// A line diff (longest common subsequence after trimming the shared ends).
fn diff(old: &str, new: &str) -> Vec<DiffLine> {
    let (a, b) = (
        old.lines().collect::<Vec<_>>(),
        new.lines().collect::<Vec<_>>(),
    );
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (middle_a, middle_b) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    let mut changes = vec![Change::Same; prefix];
    let (n, m) = (middle_a.len(), middle_b.len());
    if n * m <= 4_000_000 {
        let mut table = vec![0u32; (n + 1) * (m + 1)];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                table[i * (m + 1) + j] = if middle_a[i] == middle_b[j] {
                    table[(i + 1) * (m + 1) + j + 1] + 1
                } else {
                    table[(i + 1) * (m + 1) + j].max(table[i * (m + 1) + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && middle_a[i] == middle_b[j] {
                changes.push(Change::Same);
                i += 1;
                j += 1;
            } else if j == m
                || (i < n && table[(i + 1) * (m + 1) + j] >= table[i * (m + 1) + j + 1])
            {
                changes.push(Change::Removed);
                i += 1;
            } else {
                changes.push(Change::Added);
                j += 1;
            }
        }
    } else {
        changes.extend(std::iter::repeat_n(Change::Removed, n));
        changes.extend(std::iter::repeat_n(Change::Added, m));
    }
    changes.extend(std::iter::repeat_n(Change::Same, suffix));
    let (mut old_line, mut new_line) = (0, 0);
    changes
        .into_iter()
        .map(|change| {
            let text = match change {
                Change::Same => {
                    old_line += 1;
                    new_line += 1;
                    b[new_line - 1]
                }
                Change::Removed => {
                    old_line += 1;
                    a[old_line - 1]
                }
                Change::Added => {
                    new_line += 1;
                    b[new_line - 1]
                }
            };
            DiffLine {
                change,
                text: text.to_owned().into(),
            }
        })
        .collect()
}

/// The deepest nesting drawn, so indentation cannot push a line out of view.
const MAX_DEPTH: usize = 8;

/// A Markdown line as a reader sees it: its nesting, whether it is a heading, its bullet
/// (a task's shows whether it is ticked) and its text without markers.
pub(crate) fn plain_line(line: &str) -> (usize, bool, Option<String>, String) {
    let trimmed = line.trim_start();
    let depth = ((line.len() - trimmed.len()) / 2).min(MAX_DEPTH);
    let heading = trimmed.starts_with('#');
    let (bullet, rest) = if heading {
        (None, trimmed.trim_start_matches('#'))
    } else if let Some(rest) = ["- ", "* ", "+ "]
        .iter()
        .find_map(|marker| trimmed.strip_prefix(marker))
    {
        (Some("•".to_owned()), rest)
    } else if let Some(rest) = trimmed.strip_prefix("> ") {
        (None, rest)
    } else {
        let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
        match trimmed[digits..].strip_prefix(". ") {
            // Markdown numbers have at most nine digits; a longer run is shown as text.
            Some(rest) if (1..=9).contains(&digits) => {
                (Some(trimmed[..digits + 1].to_owned()), rest)
            }
            _ => (None, trimmed),
        }
    };
    let task = [("[ ] ", "☐"), ("[x] ", "☑"), ("[X] ", "☑")]
        .iter()
        .find_map(|(marker, symbol)| Some((rest.strip_prefix(marker)?, *symbol)));
    let (bullet, rest) = match task {
        Some((rest, symbol)) => {
            let bullet = match bullet {
                Some(number) if number != "•" => format!("{number} {symbol}"),
                _ => symbol.to_owned(),
            };
            (Some(bullet), rest)
        }
        None => (bullet, rest),
    };
    let text = rest
        .trim()
        .replace("**", "")
        .replace("__", "")
        .replace('`', "");
    (depth, heading, bullet, text)
}

/// Words and the whitespace between them, as the diff's word highlights split a line.
fn tokens(line: &str) -> Vec<std::ops::Range<usize>> {
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut kind = None;
    for (index, character) in line.char_indices() {
        let next = if character.is_alphanumeric() {
            0
        } else if character.is_whitespace() {
            1
        } else {
            2
        };
        // Punctuation stands alone; words and whitespace runs group.
        if kind.is_some() && (kind != Some(next) || next == 2) {
            tokens.push(start..index);
            start = index;
        }
        kind = Some(next);
    }
    if start < line.len() {
        tokens.push(start..line.len());
    }
    tokens
}

/// The parts of a replaced line missing from its partner, by word.
fn changed_ranges(line: &str, other: &str) -> Vec<std::ops::Range<usize>> {
    let (a, b) = (tokens(line), tokens(other));
    let (n, m) = (a.len(), b.len());
    if n * m > 250_000 {
        return std::iter::once(0..line.len()).collect();
    }
    let same = |i: usize, j: usize| line[a[i].clone()] == other[b[j].clone()];
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * (m + 1) + j] = if same(i, j) {
                table[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                table[(i + 1) * (m + 1) + j].max(table[i * (m + 1) + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    while i < n {
        if j < m && same(i, j) {
            i += 1;
            j += 1;
        } else if j < m && table[(i + 1) * (m + 1) + j] < table[i * (m + 1) + j + 1] {
            j += 1;
        } else {
            match ranges.last_mut() {
                Some(range) if range.end == a[i].start => range.end = a[i].end,
                _ => ranges.push(a[i].clone()),
            }
            i += 1;
        }
    }
    ranges
}

/// The proposed change as the note reads: removed text struck through, added text
/// highlighted, in the note's own type, with no Markdown markers or line numbers.
fn diff_view(lines: &[DiffLine], colors: Theme, cx: &App) -> Div {
    let plain = lines
        .iter()
        .map(|line| plain_line(&line.text))
        .collect::<Vec<_>>();
    // Pair each run of removed lines with the added run after it, for word highlights.
    let mut partners = vec![None; lines.len()];
    let mut index = 0;
    while index < lines.len() {
        let removed_start = index;
        while index < lines.len() && lines[index].change == Change::Removed {
            index += 1;
        }
        let added_start = index;
        while index < lines.len() && lines[index].change == Change::Added {
            index += 1;
        }
        let pairs = (added_start - removed_start).min(index - added_start);
        for offset in 0..pairs {
            partners[removed_start + offset] = Some(added_start + offset);
            partners[added_start + offset] = Some(removed_start + offset);
        }
        if index == removed_start {
            index += 1;
        }
    }
    let row = |index: usize| {
        let line = &lines[index];
        let (depth, heading, bullet, text) = plain[index].clone();
        if text.is_empty() && bullet.is_none() {
            return div().h(px(8.));
        }
        let style = match line.change {
            Change::Same => None,
            Change::Removed => Some(gpui::HighlightStyle {
                color: Some(colors.destructive),
                background_color: Some(colors.destructive.opacity(0.12)),
                strikethrough: Some(gpui::StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(colors.destructive),
                }),
                ..Default::default()
            }),
            Change::Added => Some(gpui::HighlightStyle {
                background_color: Some(colors.success.opacity(0.2)),
                ..Default::default()
            }),
        };
        let highlights: Vec<_> = style
            .map(|style| {
                // A line with no partner is new or gone end to end.
                let ranges = match partners[index] {
                    Some(partner) => changed_ranges(&text, &plain[partner].3),
                    None => std::iter::once(0..text.len()).collect(),
                };
                ranges.into_iter().map(|range| (range, style)).collect()
            })
            .unwrap_or_default();
        div()
            .flex()
            .gap_2()
            .pl(px(depth as f32 * 20.))
            .when(heading, |row| {
                row.mt_3()
                    .text_size(px(17.))
                    .line_height(px(26.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
            })
            .children(bullet.map(|bullet| {
                let task = bullet.ends_with(['☐', '☑']);
                let ticked = bullet.ends_with('☑');
                // Marked when the box or the bullet itself is what changed.
                let changed =
                    partners[index].is_some_and(|partner| plain[partner].2 != plain[index].2);
                div()
                    .id(("diff-bullet", index))
                    .flex_shrink_0()
                    .min_w(px(12.))
                    .text_color(colors.muted_foreground)
                    .when(changed && line.change == Change::Added, |bullet| {
                        bullet.bg(colors.success.opacity(0.2))
                    })
                    .when(changed && line.change == Change::Removed, |bullet| {
                        bullet.text_color(colors.destructive)
                    })
                    .when(task, |bullet| bullet.a11y_checkbox(text.clone(), ticked))
                    .child(bullet)
            }))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .when(line.change == Change::Removed, |text| {
                        text.text_color(colors.muted_foreground)
                    })
                    .child(gpui::StyledText::new(text).with_highlights(highlights)),
            )
    };
    div()
        .max_w(px(720.))
        .px_6()
        .py_5()
        .flex()
        .flex_col()
        .gap_1()
        .font_family(crate::ui::theme::system_font(cx))
        .text_size(px(15.))
        .line_height(px(24.))
        .text_color(colors.foreground)
        .children((0..lines.len()).map(row))
}

/// Opens a proposal's review from the note banner.
pub struct OpenReview(pub Arc<str>);

/// The pending-edits banner, refreshed every four seconds, since
/// the CLI and MCP write proposals from other processes.
pub struct PendingEdits {
    runtime: RuntimeHandle,
    session: Option<Arc<str>>,
    proposals: Vec<Proposal>,
    generation: u64,
    _poll: Option<Task<()>>,
    _revision: gpui::Subscription,
}

impl EventEmitter<OpenReview> for PendingEdits {}

impl PendingEdits {
    pub fn new(runtime: RuntimeHandle, cx: &mut Context<Self>) -> Self {
        cx.default_global::<ProposalRevision>();
        Self {
            runtime,
            session: None,
            proposals: Vec::new(),
            generation: 0,
            _poll: None,
            _revision: cx.observe_global::<ProposalRevision>(|this, cx| this.refresh(cx)),
        }
    }

    pub fn set_session(&mut self, session: Option<Arc<str>>, cx: &mut Context<Self>) {
        if self.session == session {
            return;
        }
        self.session = session;
        self.proposals.clear();
        self._poll = self.session.as_ref().map(|_| {
            cx.spawn(async move |this, cx| {
                loop {
                    if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                        break;
                    }
                    cx.background_executor().timer(Duration::from_secs(4)).await;
                }
            })
        });
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.generation += 1;
        let (generation, runtime) = (self.generation, self.runtime.clone());
        cx.spawn(async move |this, cx| {
            let Ok(proposals) = proposals::pending(&runtime, session).await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation && this.proposals != proposals {
                    this.proposals = proposals;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for PendingEdits {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        if self.proposals.is_empty() {
            return div();
        }
        let count = self.proposals.len();
        // 4px of padding inside the note body's 8px inset.
        div().flex_shrink_0().px_3().pt_1().pb_2().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .rounded(radius::LG)
                .border_1()
                .border_color(colors.border)
                .bg(colors.card.opacity(0.8))
                .px_3()
                .py_2()
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(19.5))
                        .font_weight(MEDIUM)
                        .text_color(colors.foreground)
                        .child(if count == 1 {
                            crate::i18n::t("1 pending edit", cx).to_owned()
                        } else {
                            let count_str = count.to_string();
                            crate::i18n::tf("{0} pending edits", &[("0", count_str.as_str())], cx)
                        }),
                )
                .child(div().flex().flex_wrap().justify_end().gap_2().children(
                    self.proposals.iter().map(|proposal| {
                        let id = proposal.id.clone();
                        button(
                            format!("review-{id}"),
                            if proposal.memo() {
                                crate::i18n::t("Review memo", cx)
                            } else {
                                crate::i18n::t("Review clean notes", cx)
                            },
                            false,
                            true,
                            &colors,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenReview(id.clone()))))
                    }),
                )),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_lines_highlight_only_the_changed_words() {
        let line = "Ship the simplified onboarding in the next release.";
        let ranges = changed_ranges(line, "Ship the simplified onboarding next release.");
        assert_eq!(
            ranges
                .iter()
                .map(|range| &line[range.clone()])
                .collect::<Vec<_>>(),
            ["in the "]
        );
        assert_eq!(changed_ranges("Old", "New").len(), 1);
        assert!(changed_ranges("Ship next", "Ship the next").is_empty());
    }

    #[test]
    fn plain_lines_drop_markdown_markers() {
        assert_eq!(
            plain_line("## Decisions"),
            (0, true, None, "Decisions".to_owned())
        );
        assert_eq!(
            plain_line("  - Ship **Friday**"),
            (1, false, Some("•".to_owned()), "Ship Friday".to_owned())
        );
        assert_eq!(
            plain_line("2. Ask Ben"),
            (0, false, Some("2.".to_owned()), "Ask Ben".to_owned())
        );
    }

    #[test]
    fn a_task_shows_whether_it_is_ticked() {
        let bullet = |line| plain_line(line).2;
        assert_eq!(bullet("- [ ] Send contract"), Some("☐".to_owned()));
        assert_eq!(bullet("- [x] Send contract"), Some("☑".to_owned()));
        assert_eq!(bullet("* [X] Send contract"), Some("☑".to_owned()));
        assert_eq!(bullet("2. [x] Send contract"), Some("2. ☑".to_owned()));
        assert_eq!(bullet("- Send contract"), Some("•".to_owned()));
    }

    #[test]
    fn indent_and_numbers_cannot_push_text_out_of_view() {
        let deep = format!("{}- Wire the money", " ".repeat(400));
        assert_eq!(plain_line(&deep).0, 8);
        let long = format!("{}. Wire the money", "1".repeat(400));
        assert_eq!(plain_line(&long).2, None);
        assert_eq!(plain_line(&long).3, long);
    }

    #[test]
    fn diff_keeps_shared_lines_and_orders_removals_before_additions() {
        let lines = diff(
            "# Plan\nShip Friday\nAsk Ben\n",
            "# Plan\nShip Monday\nAsk Ben\nAdd QA\n",
        );
        let changes = lines
            .iter()
            .map(|line| (line.change, line.text.as_ref()))
            .collect::<Vec<_>>();
        assert_eq!(
            changes,
            vec![
                (Change::Same, "# Plan"),
                (Change::Removed, "Ship Friday"),
                (Change::Added, "Ship Monday"),
                (Change::Same, "Ask Ben"),
                (Change::Added, "Add QA"),
            ]
        );
    }

    #[tokio::test]
    async fn a_proposal_on_a_locked_note_is_hidden_until_the_note_is_revealed() {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("locked-proposal.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        runtime
            .submit(|services| async move {
                services.executor.execute("INSERT INTO sessions (id, title, locked) VALUES ('lp-note', 'Layoffs plan', 0)".into(), vec![]).await.map_err(failure)?;
                services.executor.execute(r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('lp-doc', 'lp-note', 'summary', 'Secret summary', '{"type":"doc","content":[]}', '2026-11-01T00:00:00.000Z')"#.into(), vec![]).await.map_err(failure)
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        proposals::persist_chat(
            &runtime,
            proposals::NewProposal {
                id: "lp-prop".into(),
                session_id: "lp-note".into(),
                kind: proposals::SUMMARY,
                target_id: "lp-doc".into(),
                current: "Old".into(),
                proposed: "New".into(),
            },
        )
        .await
        .unwrap();
        let shown = |runtime: RuntimeHandle| async move {
            let loaded = proposals::load(&runtime, "lp-prop".into()).await.unwrap();
            let pending = proposals::pending(&runtime, "lp-note".into())
                .await
                .unwrap();
            let titles = match loaded.clone().and_then(Edit::from_proposal) {
                Some(edit) => titles(&runtime, &edit).await.unwrap(),
                None => (None, None),
            };
            (loaded.is_some(), pending.len(), titles)
        };
        assert_eq!(
            shown(runtime.clone()).await,
            (
                true,
                1,
                (Some("Layoffs plan".into()), Some("Secret summary".into()))
            )
        );
        runtime
            .submit(|services| async move {
                services
                    .executor
                    .execute(
                        "UPDATE sessions SET locked = 1 WHERE id = 'lp-note'".into(),
                        vec![],
                    )
                    .await
                    .map_err(failure)
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(shown(runtime.clone()).await, (false, 0, (None, None)));
        // Titles are checked on their own too, as the review tab asks for them after loading.
        let edit = Edit {
            session_id: "lp-note".into(),
            memo: false,
            action: false,
            target_id: "lp-doc".into(),
            current: "Old".into(),
            proposed: "New".into(),
            source: "".into(),
        };
        assert_eq!(titles(&runtime, &edit).await.unwrap(), (None, None));
        crate::meeting::access::open("lp-note");
        let revealed = shown(runtime.clone()).await;
        crate::meeting::access::close("lp-note");
        assert_eq!(
            revealed,
            (
                true,
                1,
                (Some("Layoffs plan".into()), Some("Secret summary".into()))
            )
        );
        runtime.shutdown().await.unwrap();
    }
}
