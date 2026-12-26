//! Adds what a recovered or hosted piece heard to the saved transcript.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use desktop_runtime::{Reply, Result};
use serde_json::Value;
use takeaway_listener_core::actors::recorder::RecoveryAudioChunk;

use super::TranscriptStore;
use crate::meeting::model::{Interval, Word, recovered_additions};

/// Ids and text of the words pieces have saved. Two pieces can go up together, so one finds
/// words the other saved after its `before` was read; a word with other text was edited since.
// shortcut: one entry per recovered word for the life of the process.
static HEARD: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(Default::default);

impl TranscriptStore {
    #[cfg(test)]
    pub fn repair(
        &self,
        id: Arc<str>,
        before: Vec<Word>,
        recovered: Vec<Word>,
        hints: Vec<Value>,
        gaps: Vec<Interval>,
    ) -> Result<Reply<()>> {
        self.add_heard(id, before, recovered, hints, gaps, None)
    }

    pub fn repair_piece(
        &self,
        id: Arc<str>,
        before: Vec<Word>,
        recovered: Vec<Word>,
        hints: Vec<Value>,
        gaps: Vec<Interval>,
        chunk: &RecoveryAudioChunk,
    ) -> Result<Reply<()>> {
        // When the piece was recorded, and how much of the one before it starts with.
        let piece = (
            chunk.capture_started_at as i64 + chunk.audio_start_ms as i64,
            chunk.start_ms.saturating_sub(chunk.audio_start_ms) as i64,
        );
        self.add_heard(id, before, recovered, hints, gaps, Some(piece))
    }

    fn add_heard(
        &self,
        id: Arc<str>,
        before: Vec<Word>,
        recovered: Vec<Word>,
        hints: Vec<Value>,
        gaps: Vec<Interval>,
        piece: Option<(i64, i64)>,
    ) -> Result<Reply<()>> {
        self.mutate(id, move |snapshot| {
            let overlap = piece
                .filter(|&(_, repeated)| repeated > 0)
                .map(|(from, repeated)| Interval {
                    start: from - snapshot.started_at,
                    end: from - snapshot.started_at + repeated,
                });
            let (additions, replaced) = match overlap {
                Some(overlap) => {
                    let end = gaps.iter().map(|gap| gap.end).max().unwrap_or(overlap.end);
                    let heard = HEARD.lock().unwrap_or_else(|error| error.into_inner());
                    seam_additions(
                        recovered.clone(),
                        &before,
                        &snapshot.words,
                        overlap,
                        end,
                        &heard,
                    )
                }
                None => (
                    recovered_additions(recovered.clone(), &before, &snapshot.words, &gaps),
                    Default::default(),
                ),
            };
            let ids: HashSet<_> = additions.iter().map(|word| word.id.as_str()).collect();
            snapshot.words.retain(|word| !replaced.contains(&word.id));
            snapshot.hints.retain(|hint| {
                !hint["word_id"]
                    .as_str()
                    .is_some_and(|id| replaced.contains(id))
            });
            snapshot.hints.extend(
                hints
                    .iter()
                    .filter(|hint| hint["word_id"].as_str().is_some_and(|id| ids.contains(id)))
                    .cloned(),
            );
            if piece.is_some() {
                HEARD
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .extend(additions.iter().map(|w| (w.id.clone(), w.text.clone())));
            }
            snapshot.words.extend(additions);
            snapshot.words.sort_by_key(|word| word.start_ms);
            Ok(())
        })
    }
}

/// How far apart two pieces can time one word. The widest seen was 196 ms.
const SLIP_MS: i64 = 250;

/// How close another of the same word has to be for the two copies to be in doubt.
const NEAR_MS: i64 = 1_000;

/// A piece starts with the last seconds of the one before it, which was cut there,
/// mid-word if need be. From the middle of that overlap on, the later piece is the
/// one that heard each word whole: returns the words to add and the saved ids they
/// replace. Nothing is removed unless a new word takes its place.
// shortcut: a cut-off word longer than the whole overlap keeps its first half.
fn seam_additions(
    recovered: Vec<Word>,
    before: &[Word],
    current: &[Word],
    overlap: Interval,
    end: i64,
    heard: &HashSet<(String, String)>,
) -> (Vec<Word>, HashSet<String>) {
    let seam = (overlap.start + overlap.end) / 2;
    let mid = |word: &Word| (word.start_ms + word.end_ms) / 2;
    let plain = |word: &Word| {
        word.text
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let one_side = |a: &Word, b: &Word| a.channel == b.channel || a.channel == 2 || b.channel == 2;
    // The same stretch of one voice. A piece can put an echoed word on the other side, and
    // time a short word far enough off that only its edges touch the other copy.
    let meets = |a: &Word, b: &Word| {
        let touch = a.start_ms <= b.end_ms && b.start_ms <= a.end_ms;
        let inside =
            (b.start_ms..=b.end_ms).contains(&mid(a)) || (a.start_ms..=a.end_ms).contains(&mid(b));
        touch && (plain(a) == plain(b) || inside && one_side(a, b))
    };
    // A short word gets a sliver of time, so its two copies can miss each other altogether.
    // They are one word only when each piece heard it once around there: with a second one
    // nearby the times can't say which is which, and a doubled word beats a lost one.
    let apart = |a: &Word, b: &Word| (a.start_ms - b.end_ms).max(b.start_ms - a.end_ms);
    let alike = |word: &Word, old: &Word| {
        plain(word) == plain(old) && one_side(word, old) && apart(word, old) <= NEAR_MS
    };
    let saved = || {
        before.iter().chain(
            current
                .iter()
                .filter(|word| !before.iter().any(|old| old.id == word.id)),
        )
    };
    let mut twins: HashMap<String, &str> = HashMap::new();
    for old in saved().filter(|old| (overlap.start..overlap.end).contains(&mid(old))) {
        let mut heard = recovered.iter().filter(|word| alike(word, old));
        let (Some(twin), None) = (heard.next(), heard.next()) else {
            continue;
        };
        if apart(twin, old) <= SLIP_MS
            && saved().filter(|other| alike(other, old)).count() == 1
            && !saved().any(|other| meets(twin, other))
        {
            twins.insert(twin.id.clone(), &old.id);
        }
    }
    let same = |word: &Word, old: &Word| {
        meets(word, old) || twins.get(&word.id).is_some_and(|id| *id == old.id)
    };
    // Saved by the piece before, at its cut end, and untouched since.
    let cut_off = |saved: &Word| {
        (seam..overlap.end).contains(&mid(saved))
            && match before.iter().find(|old| old.id == saved.id) {
                Some(old) => old.text == saved.text,
                None => heard.contains(&(saved.id.clone(), saved.text.clone())),
            }
    };
    let kept: Vec<&Word> = before
        .iter()
        .chain(current)
        .filter(|saved| !(cut_off(saved) && current.iter().any(|word| word.id == saved.id)))
        .collect();
    let mut ids: HashSet<String> = before.iter().chain(current).map(|w| w.id.clone()).collect();
    let additions: Vec<Word> = recovered
        .into_iter()
        .filter(|word| {
            word.validate().is_ok()
                && mid(word) >= seam
                && word.start_ms < end
                && !kept.iter().any(|saved| same(word, saved))
                && ids.insert(word.id.clone())
        })
        .collect();
    let replaced = current
        .iter()
        .filter(|saved| cut_off(saved) && additions.iter().any(|word| same(word, saved)))
        .map(|saved| saved.id.clone())
        .collect();
    (additions, replaced)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(id: String, text: &str, start_ms: i64, end_ms: i64) -> Word {
        Word {
            id,
            text: text.into(),
            start_ms,
            end_ms,
            channel: 0,
            extra: Default::default(),
        }
    }

    /// The words left after the piece that starts 2 s before the one-minute mark.
    fn stitched(saved: &[(&str, i64, i64)], heard: &[(&str, i64, i64)]) -> Vec<String> {
        let words = |from: &str, list: &[(&str, i64, i64)]| {
            list.iter()
                .enumerate()
                .map(|(i, &(text, start_ms, end_ms))| {
                    word(format!("{from}{i}"), text, start_ms, end_ms)
                })
                .collect::<Vec<_>>()
        };
        let saved = words("saved", saved);
        let overlap = Interval {
            start: 58_000,
            end: 60_000,
        };
        let (additions, replaced) = seam_additions(
            words("heard", heard),
            &saved,
            &saved,
            overlap,
            120_000,
            &HashSet::new(),
        );
        let mut left: Vec<Word> = saved
            .into_iter()
            .filter(|word| !replaced.contains(&word.id))
            .chain(additions)
            .collect();
        left.sort_by_key(|word| word.start_ms);
        left.into_iter().map(|word| word.text).collect()
    }

    #[test]
    fn pieces_join_without_losing_or_doubling_a_word() {
        // A word right after the last one saved, across the cut.
        assert_eq!(
            stitched(
                &[("number", 59_400, 59_950)],
                &[("number", 59_410, 59_940), ("269", 60_000, 60_900)],
            ),
            ["number", "269"]
        );
        // A number cut in two: the later piece heard it whole.
        assert_eq!(
            stitched(
                &[
                    ("sentence", 58_200, 58_700),
                    ("number", 58_800, 59_200),
                    ("200", 59_300, 60_000)
                ],
                &[
                    ("sentence", 58_210, 58_700),
                    ("number", 58_810, 59_190),
                    ("215.", 59_300, 60_600)
                ],
            ),
            ["sentence", "number", "215."]
        );
        // A word on the seam, timed a little differently by each piece.
        for (saved, heard) in [(58_790, 58_810), (58_810, 58_790)] {
            assert_eq!(
                stitched(
                    &[("seam", saved, saved + 400)],
                    &[("seam", heard, heard + 400)],
                ),
                ["seam"]
            );
        }
        // The later piece heard nothing there, so nothing is taken away.
        assert_eq!(stitched(&[("yes", 59_500, 59_900)], &[]), ["yes"]);
    }

    #[test]
    fn a_short_word_timed_apart_by_the_two_pieces_is_kept_once() {
        // Neither copy's middle lies inside the other.
        for (text, saved, heard) in [
            ("sentence", (59_310, 59_550), (59_490, 59_730)),
            ("sam", (59_610, 59_670), (59_670, 59_730)),
            ("before", (58_750, 58_990), (58_930, 59_170)),
        ] {
            assert_eq!(
                stitched(&[(text, saved.0, saved.1)], &[(text, heard.0, heard.1)]),
                [text]
            );
        }
        // Said twice, and heard twice by both pieces.
        let twice = [("no", 59_100, 59_300), ("no", 59_400, 59_600)];
        assert_eq!(stitched(&twice, &twice), ["no", "no"]);
        // Said twice, the first before the seam.
        let twice = [("no", 58_700, 58_950), ("no", 59_100, 59_300)];
        assert_eq!(stitched(&twice, &twice), ["no", "no"]);
        // Times seen on a long recording: 60 ms words whose copies don't even touch.
        for (saved, heard) in [(59_010, 59_084), (58_754, 59_010), (59_264, 59_444)] {
            assert_eq!(
                stitched(&[("the", saved, saved + 60)], &[("the", heard, heard + 60)]),
                ["the"],
                "{saved} {heard}"
            );
        }
        // A word either piece heard twice is never cut to one, however far the clocks slip.
        let once = [("very", 58_850, 58_910)];
        let twice = [("very", 58_920, 58_980), ("very", 59_100, 59_160)];
        for slip in (-130..=200).step_by(10) {
            let slipped = twice.map(|(text, start, end)| (text, start + slip, end + slip));
            assert!(stitched(&once, &slipped).len() >= 2, "later slipped {slip}");
        }
        let saved = [("very", 59_010, 59_070), ("very", 59_200, 59_260)];
        let heard = [("very", 59_100, 59_160), ("very", 59_290, 59_350)];
        // Two heard by each, out of step: in doubt, nothing is taken away.
        assert_eq!(stitched(&saved, &heard), ["very"; 4]);
        for slip in (-200..=200).step_by(10) {
            let slipped = saved.map(|(text, start, end)| (text, start + slip, end + slip));
            assert!(
                stitched(&slipped, &heard[..1]).len() >= 2,
                "earlier slipped {slip}"
            );
        }
        // One piece's own repeat is never merged, nor a word further apart than a slip.
        assert_eq!(stitched(&[], &heard), ["very", "very"]);
        assert_eq!(
            stitched(&[("no", 58_500, 58_560)], &[("no", 59_100, 59_160)]),
            ["no", "no"]
        );
        // The other side saying the same word is not a copy.
        let mine = vec![word("mine".into(), "yes", 59_010, 59_070)];
        let mut theirs = word("theirs".into(), "yes", 59_100, 59_160);
        theirs.channel = 1;
        let overlap = Interval {
            start: 58_000,
            end: 60_000,
        };
        let (additions, replaced) = seam_additions(
            vec![theirs],
            &mine,
            &mine,
            overlap,
            120_000,
            &HashSet::new(),
        );
        assert_eq!((additions.len(), replaced.len()), (1, 0));
    }

    #[test]
    fn an_earlier_piece_retried_after_the_later_one_adds_only_what_is_missing() {
        let saved = vec![
            word("saved0".into(), "number", 58_810, 59_190),
            word("saved1".into(), "215.", 59_300, 60_600),
        ];
        let heard = vec![
            word("heard0".into(), "sentence", 58_200, 58_700),
            word("heard1".into(), "number", 58_800, 59_200),
            word("heard2".into(), "200", 59_300, 60_000),
        ];
        // What the earlier piece itself repeats lies a minute before this join.
        let overlap = Interval {
            start: 0,
            end: 2_000,
        };
        let (additions, replaced) =
            seam_additions(heard, &saved, &saved, overlap, 60_000, &HashSet::new());
        let added: Vec<_> = additions.into_iter().map(|word| word.text).collect();
        assert_eq!(added, ["sentence"]);
        assert!(replaced.is_empty());
    }

    #[test]
    fn a_cut_word_saved_by_the_piece_alongside_is_replaced_unless_a_person_touched_it() {
        let overlap = Interval {
            start: 58_000,
            end: 60_000,
        };
        let cut = |text: &str| vec![word("first".into(), text, 59_300, 60_000)];
        let whole = vec![word("second".into(), "215.", 59_300, 60_600)];
        let by_a_piece = HashSet::from([("first".to_owned(), "200".to_owned())]);
        // Saved after `before` was read, so only `current` has it.
        let left = |current: Vec<Word>, heard: &HashSet<(String, String)>| {
            seam_additions(whole.clone(), &[], &current, overlap, 120_000, heard)
        };
        let (additions, replaced) = left(cut("200"), &by_a_piece);
        assert_eq!(additions.len(), 1);
        assert!(replaced.contains("first"));
        // Edited since, or never a piece's word.
        for (current, heard) in [
            (cut("two hundred"), &by_a_piece),
            (cut("200"), &HashSet::new()),
        ] {
            let (additions, replaced) = left(current, heard);
            assert!(additions.is_empty() && replaced.is_empty());
        }
    }
}
