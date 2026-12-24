//! What the open-note dialog lists:
//! "Go to" pages, recently opened notes and all notes, filtered by title, with the same group
//! order, separators and spacing, and cmdk's keyboard movement between the items.

use std::sync::Arc;

use desktop_runtime::SessionId;

use super::navigation::Route;
use crate::product::navigation::{PAGES, Page, opens_workspace};

/// Recently opened notes kept (and persisted), newest first; the dialog shows the first five.
pub const MAX_RECENT: usize = 10;
const MAX_RECENT_DISPLAY: usize = 5;

/// The app appends this entry to the settings navigation in its page results.
const SETTINGS: Page = Page {
    id: "settings",
    group: "Go to",
    label: "Settings",
    icon: "product/Settings02Icon.svg",
    terms: &[],
};

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub route: Route,
    pub title: Arc<str>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// A group heading, with the separator line above it when another group precedes it.
    Heading {
        label: &'static str,
        separator: bool,
    },
    Page(Page),
    Note {
        note: Note,
        recent: bool,
    },
    /// A note whose transcript or notes contain the query, with the matching line.
    Match {
        note: Note,
        snippet: Arc<str>,
    },
    /// The gap closing a group that another group follows.
    Gap,
}

impl Row {
    pub fn selectable(&self) -> bool {
        matches!(self, Self::Page(_) | Self::Note { .. } | Self::Match { .. })
    }

    /// cmdk's item value, so a selection survives a reload of the same results.
    pub fn key(&self) -> Option<String> {
        Some(match self {
            Self::Page(page) => format!("page-{}", page.id),
            Self::Note { note, recent } => match &note.route {
                Route::Session(id) if *recent => format!("recent-{}", id.0),
                Route::Session(id) => format!("session-{}", id.0),
                _ => return None,
            },
            Self::Match { note, .. } => match &note.route {
                Route::Session(id) => format!("match-{}", id.0),
                _ => return None,
            },
            Self::Heading { .. } | Self::Gap => return None,
        })
    }

    /// Where choosing the row goes, and whether it opens in a new tab: pages open a new tab,
    /// notes replace the current one.
    pub fn destination(&self) -> Option<(Route, bool)> {
        match self {
            Self::Page(page) => Some((page_route(*page), true)),
            Self::Note { note, .. } | Self::Match { note, .. } => Some((note.route.clone(), false)),
            Self::Heading { .. } | Self::Gap => None,
        }
    }
}

/// Settings pages carry a "Settings" hint; pages that open a workspace view do not.
pub fn hint(page: Page) -> Option<&'static str> {
    (page.id != SETTINGS.id && !opens_workspace(page)).then_some("Settings")
}

fn page_route(page: Page) -> Route {
    match page.id {
        "settings" => Route::Settings("app".into()),
        "folders" => Route::Folders,
        "action-items" => Route::ActionItems,
        "calendar" => Route::Calendar,
        "templates" => Route::Templates,
        "changelog" => Route::Changelog,
        id => Route::Settings(id.into()),
    }
}

/// The dialog's rows for `query`. `notes` are newest first; `recent` is newest first.
#[cfg(test)]
pub fn rows(notes: &[Note], recent: &[SessionId], query: &str) -> Vec<Row> {
    rows_for_locale(notes, recent, query, crate::i18n::SOURCE_LOCALE)
}

pub fn rows_for_locale(
    notes: &[Note],
    recent: &[SessionId],
    query: &str,
    locale: &str,
) -> Vec<Row> {
    let locale = crate::i18n::resolve_display_locale(locale);
    let trimmed = query.trim().to_lowercase();
    let empty = trimmed.is_empty();
    let pages = PAGES
        .iter()
        .copied()
        .chain([SETTINGS])
        .filter(|page| {
            if empty {
                page.id == SETTINGS.id || opens_workspace(*page)
            } else {
                [Some(page.label), Some(page.group), hint(*page)]
                    .into_iter()
                    .flatten()
                    .any(|text| {
                        text.to_lowercase().contains(&trimmed)
                            || crate::i18n::t_static(locale, text)
                                .to_lowercase()
                                .contains(&trimmed)
                    })
            }
        })
        .collect::<Vec<_>>();
    // The app matches note titles against the untrimmed query.
    let lower = query.to_lowercase();
    let untitled = crate::i18n::t_static(locale, "Untitled").to_lowercase();
    let matches = |note: &&Note| {
        empty
            || if note.title.is_empty() {
                untitled.contains(&lower) || "untitled".contains(&lower)
            } else {
                note.title.to_lowercase().contains(&lower)
            }
    };
    let recent = recent
        .iter()
        .take(MAX_RECENT_DISPLAY)
        .filter_map(|id| {
            let route = Route::Session(id.clone());
            notes.iter().find(|note| note.route == route)
        })
        .collect::<Vec<_>>();
    let others = notes
        .iter()
        .filter(|note| !recent.iter().any(|recent| recent.route == note.route))
        .filter(matches)
        .collect::<Vec<_>>();
    let recent = recent.into_iter().filter(matches).collect::<Vec<_>>();

    let mut rows = Vec::new();
    let go_to = |rows: &mut Vec<Row>, separator: bool, gap: bool| {
        if pages.is_empty() {
            return;
        }
        rows.push(Row::Heading {
            label: "Go to",
            separator,
        });
        rows.extend(pages.iter().copied().map(Row::Page));
        if gap {
            rows.push(Row::Gap);
        }
    };
    if !empty {
        go_to(&mut rows, false, !recent.is_empty() || !others.is_empty());
    }
    if !recent.is_empty() {
        rows.push(Row::Heading {
            label: "Recent",
            separator: !empty && !pages.is_empty(),
        });
        rows.extend(recent.iter().map(|note| Row::Note {
            note: (*note).clone(),
            recent: true,
        }));
        if !others.is_empty() || (empty && !pages.is_empty()) {
            rows.push(Row::Gap);
        }
    }
    if empty {
        go_to(&mut rows, !recent.is_empty(), !others.is_empty());
    }
    if !others.is_empty() {
        rows.push(Row::Heading {
            label: "All notes",
            separator: !pages.is_empty() || !recent.is_empty(),
        });
        rows.extend(others.into_iter().map(|note| Row::Note {
            note: note.clone(),
            recent: false,
        }));
    }
    rows
}

/// Adds the notes whose content matched, after the title results, leaving out notes the
/// title results already list.
pub fn with_content_matches(mut rows: Vec<Row>, matches: Vec<(Note, Arc<str>)>) -> Vec<Row> {
    let listed = |note: &Note| {
        rows.iter()
            .any(|row| matches!(row, Row::Note { note: shown, .. } if shown.route == note.route))
    };
    let matches: Vec<_> = matches
        .into_iter()
        .filter(|(note, _)| !listed(note))
        .collect();
    if matches.is_empty() {
        return rows;
    }
    let separator = !rows.is_empty();
    if separator {
        rows.push(Row::Gap);
    }
    rows.push(Row::Heading {
        label: "In meetings",
        separator,
    });
    rows.extend(
        matches
            .into_iter()
            .map(|(note, snippet)| Row::Match { note, snippet }),
    );
    rows
}

/// What the dialog says when nothing is listed: content search may still find something.
pub fn empty_text(content_pending: bool) -> &'static str {
    if content_pending {
        "Searching…"
    } else {
        "No results found."
    }
}

/// Byte ranges in `text` where a word starts with any word of `query`, ignoring case, sorted
/// and merged.
/// Matches compare whole characters, so ranges always fall on character boundaries.
pub fn match_ranges(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    for word in query.split_whitespace() {
        let word: Vec<char> = word.chars().flat_map(char::to_lowercase).collect();
        let mut before = None;
        for (start, ch) in text.char_indices() {
            let inside_word = before.is_some_and(char::is_alphanumeric);
            before = Some(ch);
            if inside_word {
                continue;
            }
            if let Some(end) = match_at(text, start, &word) {
                ranges.push(start..end);
            }
        }
    }
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// Where `word` (already lowercased) ends if it starts at `start`, on a character boundary.
fn match_at(text: &str, start: usize, word: &[char]) -> Option<usize> {
    let mut want = word.iter();
    let mut next = want.next();
    for (offset, ch) in text[start..].char_indices() {
        if next.is_none() {
            return Some(start + offset);
        }
        for lower in ch.to_lowercase() {
            if next != Some(&lower) {
                return None;
            }
            next = want.next();
        }
    }
    next.is_none().then_some(text.len())
}

#[derive(Clone, Copy, Debug)]
pub enum Move {
    Next,
    Previous,
    First,
    Last,
    /// Alt+arrow: the first item of the next or previous group.
    NextGroup,
    PreviousGroup,
}

/// cmdk's selection movement: no wrapping, and group jumps fall back to a single step.
pub fn step(rows: &[Row], selected: Option<usize>, movement: Move) -> Option<usize> {
    let items = (0..rows.len())
        .filter(|&index| rows[index].selectable())
        .collect::<Vec<_>>();
    // The pointer can leave a row of the last frame selected.
    let selected = selected.filter(|selected| items.contains(selected));
    let position = selected.and_then(|selected| items.iter().position(|&index| index == selected));
    let by = |offset: isize| {
        let target = position.map_or(offset - 1, |position| position as isize + offset);
        usize::try_from(target)
            .ok()
            .and_then(|target| items.get(target).copied())
            .or(selected)
    };
    let heading = |index: usize| {
        (0..=index)
            .rev()
            .find(|&row| matches!(rows[row], Row::Heading { .. }))
    };
    let first_after = |row: usize| items.iter().copied().find(|&item| item > row);
    match movement {
        Move::Next => by(1),
        Move::Previous => by(-1),
        Move::First => items.first().copied().or(selected),
        Move::Last => items.last().copied().or(selected),
        Move::NextGroup => selected
            .and_then(|selected| {
                (selected..rows.len()).find(|&row| matches!(rows[row], Row::Heading { .. }))
            })
            .and_then(first_after)
            .or_else(|| by(1)),
        Move::PreviousGroup => selected
            .and_then(heading)
            .and_then(|current| current.checked_sub(1))
            .and_then(heading)
            .and_then(first_after)
            .or_else(|| by(-1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: &str, title: &str) -> Note {
        Note {
            route: Route::Session(SessionId(id.into())),
            title: title.into(),
        }
    }

    fn library() -> Vec<Note> {
        vec![
            note("a", "Weekly product sync"),
            note("d", "Roadmap review"),
            note("b", "Customer call"),
            note("c", "Hiring debrief"),
        ]
    }

    fn outline(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::Heading { label, separator } => {
                    format!("{}{label}", if *separator { "--" } else { "" })
                }
                Row::Page(page) => format!("page:{}", page.id),
                Row::Note { note, .. } => format!("{}", note.title),
                Row::Match { note, .. } => format!("match:{}", note.title),
                Row::Gap => "gap".into(),
            })
            .collect()
    }

    #[test]
    fn empty_query_lists_recent_then_top_level_pages_then_the_remaining_notes() {
        let rows = rows(
            &library(),
            &[SessionId("c".into()), SessionId("gone".into())],
            "",
        );
        assert_eq!(
            outline(&rows),
            [
                "Recent",
                "Hiring debrief",
                "gap",
                "--Go to",
                "page:folders",
                "page:calendar",
                "page:templates",
                "page:settings",
                "gap",
                "--All notes",
                "Weekly product sync",
                "Roadmap review",
                "Customer call",
            ]
        );
        assert_eq!(rows[1].key().unwrap(), "recent-c");
        assert_eq!(
            rows[4].destination(),
            Some((Route::Folders, true)),
            "pages open a new tab"
        );
        assert_eq!(
            rows[10].destination(),
            Some((Route::Session(SessionId("a".into())), false))
        );
    }

    #[test]
    fn query_matches_page_labels_groups_and_hints_before_notes_by_title() {
        let recent = [SessionId("a".into())];
        assert_eq!(
            outline(&rows(&library(), &recent, "SYNC")),
            ["Recent", "Weekly product sync"]
        );
        // Pages match the trimmed query; notes match it untrimmed.
        assert_eq!(
            outline(&rows(&library(), &recent, " meetings ")),
            ["Go to", "page:meetings"]
        );
        assert!(rows(&library(), &recent, " sync ").is_empty());
        assert_eq!(
            outline(&rows(&library(), &recent, "roadmap")),
            ["All notes", "Roadmap review"]
        );
        let settings = rows(&library(), &[], "settings");
        assert_eq!(settings.iter().filter(|row| row.selectable()).count(), 16);
        assert_eq!(
            settings[1].destination(),
            Some((Route::Settings("app".into()), true))
        );
        assert!(rows(&library(), &recent, "nothing like this").is_empty());
    }

    #[test]
    fn keyboard_moves_like_cmdk_without_wrapping() {
        let rows = rows(&library(), &[SessionId("c".into())], "");
        let first = step(&rows, None, Move::Next);
        assert_eq!(first, Some(1));
        assert_eq!(step(&rows, first, Move::Previous), first);
        assert_eq!(step(&rows, first, Move::Next), Some(4));
        assert_eq!(step(&rows, Some(4), Move::NextGroup), Some(10));
        assert_eq!(step(&rows, Some(10), Move::PreviousGroup), Some(4));
        assert_eq!(step(&rows, Some(4), Move::PreviousGroup), Some(1));
        assert_eq!(step(&rows, Some(12), Move::NextGroup), Some(12));
        assert_eq!(step(&rows, Some(4), Move::Last), Some(12));
        assert_eq!(step(&rows, Some(12), Move::Next), Some(12));
        assert_eq!(step(&rows, Some(12), Move::First), Some(1));
    }

    #[test]
    fn rows_for_locale_matches_english_page_labels_in_every_locale() {
        for locale in ["en", "ko", "es"] {
            assert_eq!(
                outline(&rows_for_locale(&[], &[], "Meetings", locale)),
                ["Go to", "page:meetings"]
            );
            assert!(outline(&rows_for_locale(&[], &[], "회의", locale)).is_empty());
        }
    }

    #[test]
    fn match_ranges_ignore_case_and_stay_on_character_boundaries() {
        assert_eq!(
            match_ranges("Two Blockers, one blocker", "blocker"),
            [4..11, 18..25]
        );
        // Every word of the query, merged where they overlap.
        assert_eq!(match_ranges("ship the release", "the ship"), [0..4, 5..8]);
        assert_eq!(match_ranges("roadmap", "road roadm"), vec![0..5]);
        // Only where a word starts: "the" never lights up inside "other".
        assert_eq!(match_ranges("other theme, the", "the"), [6..9, 13..16]);
        // Multi-byte text: byte offsets, never inside a character.
        let text = "Café Zoë ÜBER über";
        let ranges = match_ranges(text, "über");
        assert_eq!(ranges.len(), 2);
        for range in &ranges {
            assert_eq!(text[range.clone()].to_lowercase(), "über");
        }
        assert_eq!(&text[match_ranges(text, "zoë")[0].clone()], "Zoë");
        // A letter whose lowercase is two characters never matches half of itself.
        assert!(match_ranges("İ", "i").is_empty());
        assert!(match_ranges("anything", "  ").is_empty());
        assert!(match_ranges("", "x").is_empty());
    }

    #[test]
    fn content_matches_follow_titles_without_repeating_them() {
        let notes = library();
        let rows = rows(&notes, &[], "roadmap");
        let shown = notes
            .iter()
            .find(|note| note.title.as_ref() == "Roadmap review")
            .unwrap()
            .clone();
        let other = notes
            .iter()
            .find(|note| note.title.as_ref() != "Roadmap review")
            .unwrap()
            .clone();
        let rows = with_content_matches(
            rows,
            vec![
                (shown, "already listed".into()),
                (other.clone(), "said roadmap".into()),
            ],
        );
        let matches: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Match { note, snippet } => Some((note.title.clone(), snippet.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(matches, vec![(other.title, "said roadmap".into())]);
        assert!(rows.iter().any(|row| matches!(
            row,
            Row::Heading {
                label: "In meetings",
                ..
            }
        )));
    }
}
