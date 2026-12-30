use crate::ExportInput;

use super::markdown::markdown_to_typst;
use super::utils::{escape_typst_literal, escape_typst_string};

// Palette: warm stone scale + the brand's ink blue. No gradients.
fn build_preamble() -> String {
    r##"
#let ink = rgb("#332d23")
#let muted = rgb("#57534e")
#let subtle = rgb("#b7b6b5")
#let hairline = rgb("#e5e5e3")
#let surface = rgb("#f2f0ed")
#let accent = rgb("#1f4fb8")
#let bright = rgb("#8a7d69")

// The ring-and-dot mark, drawn so the PDF needs no image.
#let mark(size: 10pt) = box(baseline: 15%, width: size, height: size, {
  place(circle(radius: size / 2, stroke: (size * 0.16) + accent))
  place(center + horizon, circle(radius: size * 0.14, fill: accent))
})
#let brand(size: 9pt) = box[#mark(size: size) #h(0.35em) #text(size: size, weight: "semibold", fill: ink)[Takeaway]]

#set page(
  paper: "a4",
  margin: (top: 2.4cm, bottom: 2.4cm, left: 2.2cm, right: 2.2cm),
  // Page one carries the brand in its title block; later pages repeat it small.
  header: context [
    #if here().page() > 1 [
      #grid(
        columns: (1fr, auto),
        text(size: 8pt, fill: muted)[#session-title],
        brand(size: 8pt),
      )
      #v(5pt)
      #line(length: 100%, stroke: 0.5pt + hairline)
    ]
  ],
  footer: context [
    #line(length: 100%, stroke: 0.5pt + hairline)
    #v(4pt)
    #grid(
      columns: (1fr, auto),
      text(size: 7.5pt, fill: subtle)[Made with #text(fill: muted)[Takeaway]],
      text(size: 7.5pt, fill: subtle)[#counter(page).display("1 / 1", both: true)],
    )
  ],
)

#set text(
  font: (
    "Pretendard", "Hiragino Sans", "Hiragino Sans GB", "Heiti TC", "Noto Sans Devanagari",
    "Kohinoor Bangla", "MuktaMahee", "Kohinoor Gujarati", "Noto Sans Oriya", "Tamil Sangam MN",
    "Kohinoor Telugu", "Noto Sans Kannada", "Malayalam Sangam MN", "Thonburi",
    "Noto Sans Ol Chiki", "Noto Sans MeeteiMayek",
  ),
  size: 10.5pt,
  fill: ink,
  lang: "en",
)

#set par(
  justify: false,
  leading: 0.8em,
  spacing: 1.1em,
)

#set list(
  marker: (text(fill: accent)[•], text(fill: muted)[–], text(fill: muted)[·]),
  indent: 2pt,
  body-indent: 8pt,
  spacing: 0.7em,
)

#set enum(
  indent: 6pt,
  body-indent: 0.55em,
  spacing: 0.55em,
)

// A document part: Notes, My notes, Transcript. A small label, not a headline.
#let part(name) = block(above: 2em, below: 1.1em)[
  #text(size: 8pt, weight: "semibold", fill: accent, tracking: 0.14em)[#upper(name)]
  #v(-4pt)
  #line(length: 100%, stroke: 0.6pt + accent.lighten(55%))
]

#show heading.where(level: 1): it => block(above: 1.6em, below: 0.7em)[
  #text(size: 13.5pt, weight: "semibold", fill: ink, it.body)
]

#show heading.where(level: 2): it => block(above: 1.3em, below: 0.55em)[
  #text(size: 11.5pt, weight: "semibold", fill: ink, it.body)
]

#show heading.where(level: 3): it => block(above: 1.1em, below: 0.5em)[
  #text(size: 10.5pt, weight: "semibold", fill: muted, it.body)
]

#show heading.where(level: 4): it => block(
  above: 1.2em,
  below: 0.5em,
  text(size: 10.5pt, weight: "semibold", fill: muted, it.body)
)

#show heading.where(level: 5): it => block(
  above: 1.2em,
  below: 0.5em,
  text(size: 10pt, weight: "semibold", fill: muted, it.body)
)

#show link: it => underline(
  offset: 2.5pt,
  stroke: (paint: subtle, thickness: 0.4pt),
  text(fill: ink, it),
)

#show quote.where(block: true): it => block(
  width: 100%,
  fill: surface,
  stroke: (left: 2pt + bright),
  inset: (left: 12pt, right: 12pt, top: 8pt, bottom: 8pt),
  it.body,
)

#show raw.where(block: false): it => box(
  fill: surface,
  radius: 3pt,
  inset: (x: 4pt),
  outset: (y: 2.5pt),
  text(font: "DejaVu Sans Mono", size: 8.5pt, fill: ink, it),
)

#show raw.where(block: true): it => block(
  width: 100%,
  fill: surface,
  radius: 6pt,
  inset: (x: 12pt, y: 10pt),
  text(font: "DejaVu Sans Mono", size: 8.5pt, fill: ink, it),
)

"##
    .to_string()
}

fn build_cover_page(
    title: &str,
    created_at: &str,
    participants: &[String],
    event_title: Option<&str>,
    duration: Option<&str>,
) -> String {
    // A title block at the top of page one, not a page of its own.
    let mut block = String::new();
    block.push_str("#brand(size: 10pt)\n#v(14pt)\n");
    block.push_str(&format!(
        "#text(font: (\"Libertinus Serif\", \"Noto Sans Devanagari\"), size: 28pt, weight: \"bold\", fill: ink)[{}]\n#v(10pt)\n",
        escape_typst_string(title)
    ));
    // Details as a small two-column table, like the head of a memo.
    let mut rows = vec![("Date", escape_typst_string(created_at))];
    if let Some(duration) = duration.filter(|duration| !duration.is_empty()) {
        rows.push(("Length", escape_typst_string(duration)));
    }
    if let Some(event) = event_title.filter(|event| !event.is_empty() && *event != title) {
        rows.push(("Meeting", escape_typst_string(event)));
    }
    if !participants.is_empty() {
        rows.push((
            "Attendees",
            participants
                .iter()
                .map(|p| escape_typst_string(p))
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    block.push_str("#v(4pt)\n#grid(columns: (22mm, 1fr), row-gutter: 6pt,\n");
    for (label, value) in rows {
        block.push_str(&format!(
            "  text(size: 8pt, weight: \"semibold\", fill: subtle, tracking: 0.1em)[{}], text(size: 9.5pt, fill: ink)[{}],\n",
            label.to_uppercase(),
            value
        ));
    }
    block.push_str(")\n");
    block.push_str("#v(14pt)\n#line(length: 100%, stroke: 1.2pt + accent)\n#v(4pt)\n\n");
    block
}

fn build_transcript_item(speaker: &str, text: &str) -> String {
    let escaped_speaker = escape_typst_string(speaker);
    let escaped_text = escape_typst_string(text);
    format!(
        concat!(
            "#block(width: 100%, stroke: (bottom: 0.5pt + hairline), inset: (bottom: 7pt))[\n",
            "  #grid(columns: (30mm, 1fr), column-gutter: 10pt,\n",
            "    [#text(size: 8.5pt, weight: \"bold\", fill: muted, tracking: 0.05em)[#upper[{}]]],\n",
            "    [#text(size: 10.5pt, fill: ink)[{}]],\n",
            "  )\n",
            "]\n",
            "#v(7pt)\n"
        ),
        escaped_speaker, escaped_text
    )
}

pub fn build_typst_content(input: &ExportInput) -> String {
    let mut content = String::new();

    let session_title = input
        .metadata
        .as_ref()
        .map(|m| m.title.replace(['\n', '\r'], " "))
        .unwrap_or_default();
    content.push_str(&format!(
        "#let session-title = \"{}\"\n",
        escape_typst_literal(&session_title)
    ));

    content.push_str(&build_preamble());

    if let Some(metadata) = &input.metadata {
        let cover = build_cover_page(
            &metadata.title,
            &metadata.created_at,
            &metadata.participants,
            metadata.event_title.as_deref(),
            metadata.duration.as_deref(),
        );
        content.push_str(&cover);
    }

    if let Some(memo_md) = &input.memo_md {
        let memo_content = markdown_to_typst(memo_md);
        if !memo_content.trim().is_empty() {
            content.push_str("#part(\"My notes\")\n\n");
            content.push_str(&memo_content);
            content.push_str("\n\n");
        }
    }

    let typst_content = markdown_to_typst(&input.enhanced_md);
    if !typst_content.trim().is_empty() {
        content.push_str("#part(\"Notes\")\n\n");
        content.push_str(&typst_content);
    }

    if let Some(transcript) = &input.transcript
        && !transcript.items.is_empty()
    {
        if input.metadata.is_some()
            || !input.enhanced_md.trim().is_empty()
            || input.memo_md.as_ref().is_some_and(|m| !m.trim().is_empty())
        {
            content.push_str("\n#pagebreak()\n\n");
        }
        content.push_str("#part(\"Transcript\")\n\n");

        for item in &transcript.items {
            let speaker = item.speaker.as_deref().unwrap_or("Unknown");
            content.push_str(&build_transcript_item(speaker, &item.text));
        }
    }

    content
}
