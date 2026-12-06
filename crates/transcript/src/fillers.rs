//! Cleaned transcripts: filler sounds are removed and nothing else is rewritten.
//!
//! shortcut: Deepgram is asked with `filler_words=false`, so its transcripts arrive with most
//! fillers already gone; request them for meetings only (dictation shares the adapters) when the
//! full transcript has to be verbatim.

const TERMINATORS: [char; 6] = ['.', '?', '!', '。', '？', '！'];
const PUNCTUATION: [char; 15] = [
    ',', '.', '?', '!', ';', ':', '…', '-', '–', '—', '。', '，', '？', '！', '、',
];
const ENGLISH: [&str; 16] = [
    "the", "and", "you", "that", "this", "with", "have", "what", "they", "there", "would", "about",
    "think", "just", "it's", "i'm",
];

/// "um" is a word in German and Portuguese, so it is only a filler in a transcript that reads as
/// English.
///
/// shortcut: guessed from common words over the whole transcript because writers store no language;
/// use `transcripts.language` once it is filled.
pub fn reads_as_english<'a>(texts: impl IntoIterator<Item = &'a str>) -> bool {
    let (mut english, mut total) = (0usize, 0usize);
    for word in texts.into_iter().flat_map(str::split_whitespace) {
        let core = word.trim_matches(|c: char| !c.is_alphanumeric());
        total += 1;
        english += usize::from(ENGLISH.contains(&core.to_lowercase().as_str()));
    }
    english > 0 && english * 12 >= total
}

/// One entry per word: `None` for a filler, otherwise the word, which takes over the sentence mark
/// or capital of a filler removed beside it.
pub fn remove_filler_words(words: &[&str], english: bool) -> Vec<Option<String>> {
    let mut cleaned: Vec<Option<String>> = Vec::with_capacity(words.len());
    let mut previous: Option<usize> = None;
    let mut capitalize = false;
    for word in words {
        let token = word.trim();
        let core = token.trim_matches(PUNCTUATION);
        let before = previous.and_then(|index| cleaned[index].as_deref());
        let millimetres = core.starts_with("mm")
            && before.is_some_and(|text| text.trim_end().ends_with(|c: char| c.is_ascii_digit()));
        if is_filler(core, english) && !millimetres {
            let sentence_start = before.is_none_or(|text| text.trim_end().ends_with(TERMINATORS));
            capitalize |= sentence_start && core.starts_with(char::is_uppercase);
            let tail = &token[token.find(core).unwrap_or(0) + core.len()..];
            // A trailing ellipsis is the pause itself, not the end of a sentence.
            let mark = (!tail.contains("..") && !tail.contains('…'))
                .then(|| tail.chars().find(|c| TERMINATORS.contains(c)))
                .flatten();
            if let (false, Some(mark), Some(index)) = (sentence_start, mark, previous)
                && let Some(text) = cleaned[index].as_mut()
            {
                text.truncate(text.trim_end_matches([',', ';', ':', ' ']).len());
                text.push(mark);
            }
            cleaned.push(None);
            continue;
        }
        let mut word = word.to_string();
        if !token.is_empty() {
            if std::mem::take(&mut capitalize)
                && !token.chars().any(char::is_uppercase)
                && let Some((start, first)) = word.char_indices().find(|(_, c)| c.is_alphanumeric())
            {
                word.replace_range(
                    start..start + first.len_utf8(),
                    &first.to_uppercase().to_string(),
                );
            }
            previous = Some(cleaned.len());
        }
        cleaned.push(Some(word));
    }
    cleaned
}

/// [`remove_filler_words`] over running text. Lines without a filler are returned as they were.
pub fn remove_filler_text(text: &str, english: bool) -> String {
    text.split('\n')
        .map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let cleaned = remove_filler_words(&words, english);
            if cleaned.iter().all(Option::is_some) {
                line.to_string()
            } else {
                cleaned.into_iter().flatten().collect::<Vec<_>>().join(" ")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_filler(core: &str, english: bool) -> bool {
    // All caps is an acronym ("UM", "MM"), not a sound.
    if core.chars().count() < 2 || core.chars().skip(1).any(char::is_uppercase) {
        return false;
    }
    // Stretched sounds ("ummm", "hmm") compare with repeated letters collapsed.
    let mut letters: Vec<char> = core.to_lowercase().chars().collect();
    letters.dedup();
    match letters.iter().collect::<String>().as_str() {
        "um" => english,
        "uh" | "uhm" | "erm" | "hm" | "m" | "ah" => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_filler_sounds_and_tidies_their_punctuation() {
        for (full, cleaned) in [
            (
                "Um, we should, uh, ship the build.",
                "We should, ship the build.",
            ),
            ("Erm... hmm, mm. Ahh, okay.", "Okay."),
            ("Can we move it, umm? Yes.", "Can we move it? Yes."),
            ("That is done. Uhm. next one", "That is done. Next one"),
            ("I was thinking uh... maybe", "I was thinking maybe"),
            ("So. Um, iPhone sales", "So. iPhone sales"),
            ("Hmmm.", ""),
        ] {
            assert_eq!(remove_filler_text(full, true), cleaned, "{full}");
        }
    }

    #[test]
    fn leaves_words_answers_units_and_quotes_alone() {
        for text in [
            "The umbrella drum hummed, ahead of the summer.",
            "Mm-hmm, uh-huh, mhm.",
            "UM and MM are acronyms; to err is human.",
            "It is 5 mm wide.",
            "He typed \"um\" (uh) there.",
            "two  spaces\nand a second line",
        ] {
            assert_eq!(remove_filler_text(text, true), text);
        }
    }

    #[test]
    fn keeps_um_outside_english() {
        let german = "Ähm, wir treffen uns um zehn Uhr, und dann um die Ecke.";
        let portuguese = "Isto é um teste, hmm, um bom teste.";
        let english = "So, um, I think we should ship the build.";
        assert!(!reads_as_english([german]));
        assert!(!reads_as_english([portuguese]));
        assert!(reads_as_english([english]));
        assert!(!reads_as_english([""]));
        assert_eq!(remove_filler_text(german, false), german);
        assert_eq!(
            remove_filler_text(portuguese, false),
            "Isto é um teste, um bom teste."
        );
        assert_eq!(
            remove_filler_text("今日は会議です。", false),
            "今日は会議です。"
        );
    }

    #[test]
    fn word_lists_keep_their_spacing_and_positions() {
        assert_eq!(
            remove_filler_words(&[" Uh,", " we", " agree,", " um."], true),
            [
                None,
                Some(" We".to_string()),
                Some(" agree.".to_string()),
                None
            ]
        );
    }
}
