use typst::layout::{Frame, FrameItem, PagedDocument};

use super::world::TypstWorld;

pub fn compile_to_pdf(content: &str) -> Result<Vec<u8>, crate::Error> {
    let world = TypstWorld::new(content.to_string())?;

    let document: PagedDocument = typst::compile(&world)
        .output
        .map_err(|errors| crate::Error::TypstCompile(format!("{:?}", errors)))?;
    // Typst draws a character no loaded font has as an empty box, without an error.
    let missing = missing_characters(&document);
    if !missing.is_empty() {
        return Err(crate::Error::Fonts(format!(
            "Some characters in this note, such as {missing}, have no font on this computer, so they can't go in a PDF."
        )));
    }

    let options = typst_pdf::PdfOptions::default();
    let pdf = typst_pdf::pdf(&document, &options)
        .map_err(|errors| crate::Error::TypstPdf(format!("{:?}", errors)))?;

    Ok(pdf)
}

/// Up to five distinct characters drawn as glyph 0, the empty box.
pub(crate) fn missing_characters(document: &PagedDocument) -> String {
    fn walk(frame: &Frame, out: &mut Vec<char>) {
        for (_, item) in frame.items() {
            match item {
                FrameItem::Group(group) => walk(&group.frame, out),
                FrameItem::Text(text) => {
                    for glyph in text.glyphs.iter().filter(|glyph| glyph.id == 0) {
                        let drawn = text.text.get(glyph.range()).unwrap_or_default();
                        for c in drawn.chars().filter(|c| !c.is_whitespace()) {
                            if !out.contains(&c) {
                                out.push(c);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    for page in &document.pages {
        walk(&page.frame, &mut out);
    }
    out.into_iter()
        .take(5)
        .collect::<Vec<_>>()
        .iter()
        .map(char::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn export(md: &str) -> Result<Vec<u8>, crate::Error> {
        compile_to_pdf(&crate::typst::build_typst_content(&crate::ExportInput {
            enhanced_md: md.into(),
            memo_md: None,
            transcript: None,
            metadata: None,
        }))
    }

    /// Braille has no font here (Typst's math font used to cover it): the export now says so
    /// instead of succeeding with empty boxes.
    #[test]
    fn a_character_no_font_has_fails_the_export_in_words() {
        let error = export("Notes ⠓⠑⠇⠇⠕").unwrap_err().to_string();
        assert!(
            error.contains("⠓") && error.contains("can't go in a PDF"),
            "{error}"
        );
        assert!(export("Plain notes, café, नमस्ते").is_ok());
    }

    /// A Chinese note with one katakana mark printed common Simplified characters as boxes and
    /// still reported success.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_chinese_note_with_a_stray_kana_mark_draws_every_character() {
        export("## 下一步\n\n我们・下周把报价单发给客户，这个会议说了ー认识。").unwrap();
        export("## 次のステップ\n\n来週までに見積書を送ります。我们这说认识话语东电为对时。")
            .unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn emoji_draw_in_the_system_emoji_font() {
        export("## Done ✅\n\nShipped 🎉 and reviewed 👍 in Japan 🇯🇵").unwrap();
    }

    /// Emoji outside the pictograph blocks, as AI summaries write them: clocks, an arrow and a
    /// shape with FE0F, a keycap. Nothing here is in the pictograph ranges on its own.
    #[cfg(target_os = "macos")]
    #[test]
    fn clock_arrow_and_keycap_emoji_draw_too() {
        export("## Next ⏰\n\nRedo ↩️, wait ⌛ ⏳, step 1️⃣, play ▶️").unwrap();
    }

    #[test]
    fn bold_and_italic_inside_a_word_export() {
        let md = "in**ter**national, follow*up* note, **a**(b), *c*.d";
        let typst = crate::typst::markdown::markdown_to_typst(md);
        assert!(!typst.contains(['*', '_']), "{typst}");
        export(md).unwrap();
    }

    /// Bold or italic letters pasted from social media have no glyph in the export fonts; they
    /// export as the plain letters, in the title, headings, body and code alike.
    #[test]
    fn styled_unicode_letters_export_as_plain_letters() {
        let input = crate::ExportInput {
            enhanced_md: "## 𝐐𝟒 𝐫𝐨𝐚𝐝𝐦𝐚𝐩\n\n𝘧𝘰𝘭𝘭𝘰𝘸 𝘶𝘱 on ℒ, `𝐜𝐨𝐝𝐞`, with ™ kept.".into(),
            memo_md: None,
            transcript: None,
            metadata: Some(crate::ExportMetadata {
                title: "𝐐𝟒 𝐫𝐨𝐚𝐝𝐦𝐚𝐩".into(),
                created_at: "18 Dec 2026".into(),
                participants: vec![],
                event_title: None,
                duration: None,
            }),
        };
        let content = crate::typst::build_typst_content(&input);
        assert!(
            content.contains("Q4 roadmap") && content.contains("follow up on L"),
            "{content}"
        );
        assert!(content.contains("code") && content.contains('™'));
        compile_to_pdf(&content).unwrap();
    }
}

#[cfg(test)]
/// PDF escaping (tester-fixes): slashes and bare URLs.
mod escape_tests {
    use typst::{
        layout::{Frame, FrameItem, PagedDocument},
        model::Destination,
    };

    use crate::{ExportInput, ExportMetadata, Transcript, TranscriptItem};

    fn text_of(frame: &Frame, out: &mut String, links: &mut Vec<String>) {
        for (_, item) in frame.items() {
            match item {
                FrameItem::Group(group) => text_of(&group.frame, out, links),
                FrameItem::Text(text) => out.push_str(&text.text),
                FrameItem::Link(Destination::Url(url), _) => links.push(url.to_string()),
                _ => {}
            }
        }
    }

    #[test]
    fn slashes_keep_the_text_after_them() {
        let input = ExportInput {
            metadata: Some(ExportMetadata {
                title: "Q3 // planning /* draft".to_string(),
                created_at: "Friday".to_string(),
                participants: vec![],
                event_title: None,
                duration: None,
            }),
            memo_md: Some("Owner: Sam // follow up Friday".to_string()),
            enhanced_md: "Docs at https://example.com/a/b and a // b".to_string(),
            transcript: Some(Transcript {
                items: vec![TranscriptItem {
                    speaker: Some("Sam".to_string()),
                    text: "see /* this part */ and a // b".to_string(),
                }],
            }),
        };
        let world = super::TypstWorld::new(super::super::build_typst_content(&input)).unwrap();
        let document: PagedDocument = typst::compile(&world).output.unwrap();
        let (mut text, mut links) = (String::new(), Vec::new());
        for page in &document.pages {
            text_of(&page.frame, &mut text, &mut links);
        }
        // A bare URL still turns into a link.
        assert!(
            links.iter().any(|url| url == "https://example.com/a/b"),
            "no link in {links:?}"
        );
        let text: String = text.split_whitespace().collect();
        for needle in [
            "Q3//planning/*draft",
            "Owner:Sam//followupFriday",
            "https://example.com/a/b",
            "anda//b",
            "see/*thispart*/anda//b",
        ] {
            assert!(text.contains(needle), "{needle} missing from {text}");
        }
    }
}
