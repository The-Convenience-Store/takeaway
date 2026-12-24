use std::{io::Write, path::Path};

use desktop_runtime::Result;
use serde_json::{Value, json};

use super::{data::CanonicalMeeting, failure};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    Pdf,
    Markdown,
    Text,
    Org,
    Canonical,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Markdown => "md",
            Self::Text => "txt",
            Self::Org => "org",
            Self::Canonical => "json",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub format: Format,
    pub memo: bool,
    pub summary: bool,
    pub transcript: bool,
    pub summary_id: Option<String>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: Format::Pdf,
            memo: false,
            summary: true,
            transcript: false,
            summary_id: None,
        }
    }
}

pub fn export(meeting: &CanonicalMeeting, options: &ExportOptions, path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| failure("Export path has no parent"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(failure)?;
    if options.format == Format::Canonical {
        serde_json::to_writer_pretty(&mut temporary, meeting).map_err(failure)?;
    } else {
        let input = content(meeting, options)?;
        match options.format {
            Format::Pdf => {
                takeaway_export_core::export_pdf(temporary.path(), input).map_err(failure)?
            }
            format => {
                let text = render_text(&input, format);
                temporary.write_all(text.as_bytes()).map_err(failure)?;
            }
        }
    }
    temporary.as_file().sync_all().map_err(failure)?;
    temporary.persist(path).map_err(failure)?;
    Ok(())
}

pub fn content(
    meeting: &CanonicalMeeting,
    options: &ExportOptions,
) -> Result<takeaway_export_core::ExportInput> {
    let mut memo = String::new();
    let mut summary = String::new();
    for document in &meeting.documents {
        let is_note = document["kind"].as_str().unwrap_or("note") == "note";
        if (is_note && !options.memo) || (!is_note && !options.summary) {
            continue;
        }
        if !is_note
            && options
                .summary_id
                .as_ref()
                .is_some_and(|id| document["id"].as_str() != Some(id))
        {
            continue;
        }
        let body = document["body"]
            .as_str()
            .ok_or_else(|| failure("Document lacks body"))?;
        // Generated summaries can be stored as Markdown, which exports as written.
        let markdown = match document["body_format"].as_str() {
            Some("markdown") => body.trim().to_owned(),
            Some("prosemirror_json") => {
                let value: Value = serde_json::from_str(body).map_err(failure)?;
                let value = readable(value);
                ensure_renderable(&value)?;
                takeaway_tiptap::tiptap_json_to_md(&value).map_err(failure)?
            }
            _ => {
                return Err(failure(
                    "Document format cannot be rendered. Use canonical JSON to preserve it.",
                ));
            }
        };
        let output = if is_note { &mut memo } else { &mut summary };
        if !output.is_empty() {
            output.push_str("\n\n");
        }
        output.push_str(&markdown);
    }
    let items = if options.transcript {
        super::transcript::render(meeting)?
    } else {
        Vec::new()
    };
    let mut first = None;
    let mut last = None;
    for transcript in &meeting.transcripts {
        if let Some(start) = transcript["started_at_ms"].as_i64() {
            first = Some(first.map_or(start, |value: i64| value.min(start)));
        }
        if let Some(end) = transcript["ended_at_ms"].as_i64() {
            last = Some(last.map_or(end, |value: i64| value.max(end)));
        }
    }
    Ok(takeaway_export_core::ExportInput {
        enhanced_md: summary,
        memo_md: options.memo.then_some(memo),
        transcript: options
            .transcript
            .then_some(takeaway_export_core::Transcript { items }),
        metadata: Some(takeaway_export_core::ExportMetadata {
            title: meeting.title().into(),
            created_at: formatted_date(meeting.session["created_at"].as_str().unwrap_or("")),
            participants: meeting
                .participants
                .iter()
                .filter_map(|participant| {
                    let human = participant["human_id"].as_str().and_then(|id| {
                        meeting
                            .humans
                            .iter()
                            .find(|human| human["id"].as_str() == Some(id))
                    });
                    human
                        .and_then(|human| human["name"].as_str())
                        .filter(|name| !name.is_empty())
                        .or_else(|| participant["display_name"].as_str())
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                })
                .collect(),
            event_title: meeting.session["event_json"]
                .as_str()
                .and_then(|event| serde_json::from_str::<Value>(event).ok())
                .and_then(|event| event["title"].as_str().map(str::to_owned)),
            duration: first
                .zip(last)
                .and_then(|(start, end)| duration_label(end - start)),
        }),
    })
}

/// "40s" under a minute, else rounded minutes; `None` drops the row for empty recordings.
fn duration_label(ms: i64) -> Option<String> {
    let seconds = (ms + 500) / 1000;
    let minutes = (ms + 30_000) / 60_000;
    match seconds {
        ..=0 => None,
        1..60 => Some(format!("{seconds}s")),
        _ if minutes >= 60 => Some(format!("{}h {}m", minutes / 60, minutes % 60)),
        _ => Some(format!("{minutes}m")),
    }
}

/// What the Markdown writer can't say, said as plain text: a mention as its label, an attached
/// file as its name, a table as one line per row, underline as ordinary words.
fn readable(mut node: Value) -> Value {
    let kind = node["type"].as_str().unwrap_or_default().to_owned();
    if kind.starts_with("mention-") {
        return json!({"type": "text", "text": node["attrs"]["label"].as_str().unwrap_or_default()});
    }
    if kind == "fileAttachment" {
        let name = node["attrs"]["name"]
            .as_str()
            .filter(|name| !name.is_empty());
        return paragraph(name.unwrap_or("Attached file"));
    }
    if let Some(marks) = node["marks"].as_array_mut() {
        marks.retain(|mark| mark["type"] != "underline");
    }
    if let Some(children) = node["content"].as_array_mut() {
        *children = std::mem::take(children).into_iter().map(readable).collect();
    }
    if kind == "table" {
        let rows = node["content"].as_array().into_iter().flatten();
        let lines: Vec<Value> = rows.map(|row| paragraph(&line(row))).collect();
        return json!({"type": "blockquote", "content": lines});
    }
    node
}

fn paragraph(text: &str) -> Value {
    let content = (!text.is_empty()).then(|| json!({"type": "text", "text": text}));
    json!({"type": "paragraph", "content": content.into_iter().collect::<Vec<_>>()})
}

/// A table row's cells, separated by bars.
fn line(row: &Value) -> String {
    fn words(node: &Value, out: &mut String) {
        out.push_str(node["text"].as_str().unwrap_or_default());
        for child in node["content"].as_array().into_iter().flatten() {
            words(child, out);
        }
    }
    let cells = row["content"].as_array().into_iter().flatten();
    let cells = cells.map(|cell| {
        let mut text = String::new();
        words(cell, &mut text);
        text
    });
    cells.collect::<Vec<_>>().join(" | ")
}

fn ensure_renderable(value: &Value) -> Result<()> {
    if let Some(kind) = value["type"].as_str()
        && ![
            "doc",
            "paragraph",
            "text",
            "heading",
            "bulletList",
            "orderedList",
            "listItem",
            "blockquote",
            "codeBlock",
            "hardBreak",
            "horizontalRule",
            "taskList",
            "taskItem",
            "image",
        ]
        .contains(&kind)
    {
        return Err(failure(format!(
            "Cannot render document node {kind}; export canonical JSON to preserve it"
        )));
    }
    if let Some(marks) = value["marks"].as_array() {
        for mark in marks {
            if !["bold", "italic", "strike", "code", "link"]
                .contains(&mark["type"].as_str().unwrap_or(""))
            {
                return Err(failure(
                    "Cannot render this document mark; export canonical JSON to preserve it",
                ));
            }
        }
    }
    if let Some(children) = value["content"].as_array() {
        for child in children {
            ensure_renderable(child)?;
        }
    }
    Ok(())
}

fn formatted_date(value: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|date| {
            date.with_timezone(&chrono::Local)
                .format("%A, %B %-d, %Y at %-I:%M %p")
                .to_string()
        })
        .unwrap_or_else(|_| value.to_string())
}

fn render_text(input: &takeaway_export_core::ExportInput, format: Format) -> String {
    let Some(metadata) = &input.metadata else {
        return String::new();
    };
    let mut lines = match format {
        Format::Text => vec![
            metadata.title.clone(),
            "=".repeat(metadata.title.encode_utf16().count()),
        ],
        Format::Org => vec![format!("#+TITLE: {}", metadata.title)],
        _ => vec![format!("# {}", metadata.title)],
    };
    if format == Format::Org {
        if !metadata.created_at.is_empty() {
            lines.push(format!("#+DATE: {}", metadata.created_at));
        }
        lines.extend([String::new(), "* Metadata".into()]);
    }
    for (key, value) in [
        ("Created", metadata.created_at.clone()),
        ("Participants", metadata.participants.join(", ")),
        ("Duration", metadata.duration.clone().unwrap_or_default()),
    ] {
        if value.is_empty() {
            continue;
        }
        lines.push(match format {
            Format::Text if key == "Created" => value,
            Format::Text => format!("{key}: {value}"),
            Format::Org => format!("- {key} :: {value}"),
            _ => format!("- {key}: {value}"),
        });
    }
    let transcript = input
        .transcript
        .as_ref()
        .map(|transcript| {
            transcript
                .items
                .iter()
                .map(|item| match &item.speaker {
                    Some(speaker) => format!("{speaker}: {}", item.text),
                    None => item.text.clone(),
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        })
        .unwrap_or_default();
    for (title, body) in [
        ("My notes", input.memo_md.as_deref().unwrap_or("")),
        ("Notes", input.enhanced_md.as_str()),
        ("Transcript", transcript.as_str()),
    ] {
        if body.is_empty() {
            continue;
        }
        lines.push(String::new());
        match format {
            Format::Text => {
                lines.push(title.into());
                lines.push("-".repeat(title.len()));
            }
            Format::Org => lines.push(format!("* {title}")),
            _ => lines.push(format!("## {title}")),
        }
        lines.push(if title == "Transcript" {
            body.into()
        } else {
            match format {
                Format::Text => markdown_to_text(body),
                Format::Org => markdown_to_org(&nest_headings(body, 1)),
                _ => nest_headings(body, 2),
            }
        });
    }
    // Every export says where it came from, in its own format's style.
    lines.push(String::new());
    lines.push(match format {
        Format::Text => "--\nMade with Takeaway".into(),
        Format::Org => "-----\n/Made with Takeaway/".into(),
        _ => "---\n\n*Made with Takeaway*".into(),
    });
    lines.join("\n")
}

/// Re-levels Markdown headings so the shallowest sits one level under a `section`-level heading.
/// Lines inside ``` or ~~~ fences are the user's code and stay untouched.
fn nest_headings(markdown: &str, section: usize) -> String {
    let mut fence: Option<&str> = None;
    let lines: Vec<(&str, Option<usize>)> = markdown
        .split_inclusive('\n')
        .map(|line| {
            let trimmed = line.trim_start();
            let marker = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m));
            match (fence, marker) {
                (None, Some(marker)) => fence = Some(marker),
                (Some(open), Some(marker)) if open == marker => fence = None,
                (Some(_), _) => {}
                (None, None) => {
                    let hashes = line.bytes().take_while(|&b| b == b'#').count();
                    let spaced = line[hashes..].starts_with(|c: char| c.is_whitespace());
                    if (1..=6).contains(&hashes) && spaced {
                        return (line, Some(hashes));
                    }
                }
            }
            (line, None)
        })
        .collect();
    let Some(shallowest) = lines.iter().filter_map(|(_, level)| *level).min() else {
        return markdown.into();
    };
    let shift = (section + 1).saturating_sub(shallowest);
    lines
        .into_iter()
        .map(|(line, level)| match level {
            Some(level) => format!("{}{}", "#".repeat((level + shift).min(6)), &line[level..]),
            None => line.into(),
        })
        .collect()
}

fn markdown_to_text(markdown: &str) -> String {
    let mut output = markdown.to_owned();
    for (pattern, replacement) in [
        (r"(?m)^#{1,6}\s+", ""),
        (r"\[([^\]]+)\]\(([^)]+)\)", "$1 ($2)"),
        (r"(?m)^\s*[-*+]\s+", "• "),
        (r"(?m)^\s*\d+\.\s+", ""),
        (r"\*\*(.*?)\*\*", "$1"),
        (r"\*(.*?)\*", "$1"),
        (r"__(.*?)__", "$1"),
        (r"_(.*?)_", "$1"),
        (r"`([^`]+)`", "$1"),
        (r"\n{3,}", "\n\n"),
    ] {
        output = regex::Regex::new(pattern)
            .expect("constant expression")
            .replace_all(&output, replacement)
            .into_owned();
    }
    output.trim().into()
}

fn markdown_to_org(markdown: &str) -> String {
    let mut output = regex::Regex::new(r"(?m)^(#{1,6})\s+")
        .expect("constant expression")
        .replace_all(markdown, |captures: &regex::Captures<'_>| {
            format!("{} ", "*".repeat(captures[1].len()))
        })
        .into_owned();
    for (pattern, replacement) in [
        (r"\[([^\]]+)\]\(([^)]+)\)", "[[$2][$1]]"),
        (r"\*\*(.*?)\*\*", "*$1*"),
        (r"__(.*?)__", "*$1*"),
        (r"`([^`]+)`", "~$1~"),
    ] {
        output = regex::Regex::new(pattern)
            .expect("constant expression")
            .replace_all(&output, replacement)
            .into_owned();
    }
    output.trim().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One note whose body is this JSON document.
    fn meeting(body: serde_json::Value) -> CanonicalMeeting {
        CanonicalMeeting {
            version: 1,
            session: json!({"title": "Sync", "created_at": "2026-01-05T10:00:00Z"}),
            documents: vec![json!({
                "id": "d1",
                "kind": "note",
                "body_format": "prosemirror_json",
                "body": body.to_string(),
            })],
            transcripts: Vec::new(),
            participants: Vec::new(),
            humans: Vec::new(),
            self_human_id: None,
        }
    }

    #[test]
    fn every_text_format_exports_mentions_tables_attachments_and_underline() {
        let meeting = meeting(json!({
            "type": "doc",
            "content": [
                {"type": "paragraph", "content": [
                    {"type": "text", "text": "Met "},
                    {"type": "mention-@", "attrs": {"id": "h1", "type": "human", "label": "Ada"}},
                    {"type": "text", "text": " about "},
                    {"type": "text", "text": "this", "marks": [{"type": "underline"}]},
                ]},
                {"type": "table", "content": [
                    {"type": "tableRow", "content": [
                        {"type": "tableCell", "content": [
                            {"type": "paragraph", "content": [{"type": "text", "text": "A"}]},
                        ]},
                        {"type": "tableCell", "content": [
                            {"type": "paragraph", "content": [{"type": "text", "text": "B"}]},
                        ]},
                    ]},
                    {"type": "tableRow", "content": [
                        {"type": "tableCell", "content": [
                            {"type": "paragraph", "content": [{"type": "text", "text": "C"}]},
                        ]},
                        {"type": "tableCell", "content": [
                            {"type": "paragraph", "content": [{"type": "text", "text": "D"}]},
                        ]},
                    ]},
                ]},
                {"type": "fileAttachment", "attrs": {"attachmentId": "att-1", "name": "slides.pdf"}},
            ],
        }));
        let root = tempfile::tempdir().unwrap();
        for (format, extension) in [
            (Format::Text, "txt"),
            (Format::Markdown, "md"),
            (Format::Org, "org"),
            (Format::Pdf, "pdf"),
        ] {
            let path = root.path().join(format!("export.{extension}"));
            export(
                &meeting,
                &ExportOptions {
                    format,
                    memo: true,
                    ..Default::default()
                },
                &path,
            )
            .unwrap_or_else(|error| panic!("{format:?}: {error}"));
            let bytes = std::fs::read(&path).unwrap();
            assert!(!bytes.is_empty(), "{format:?} wrote nothing");
            if format == Format::Pdf {
                assert!(bytes.starts_with(b"%PDF"), "PDF export is not a PDF");
                continue;
            }
            let text = String::from_utf8(bytes).unwrap();
            for wanted in ["Met Ada about this", "A", "B", "C", "D", "slides.pdf"] {
                assert!(text.contains(wanted), "{format:?} lacks {wanted:?}: {text}");
            }
        }
    }

    #[test]
    fn duration_label_shows_seconds_under_a_minute_and_rounds_minutes() {
        assert_eq!(duration_label(0), None);
        assert_eq!(duration_label(-5), None);
        assert_eq!(duration_label(40_000).as_deref(), Some("40s"));
        assert_eq!(duration_label(89_000).as_deref(), Some("1m"));
        assert_eq!(duration_label(90_000).as_deref(), Some("2m"));
        assert_eq!(duration_label(3_720_000).as_deref(), Some("1h 2m"));
    }

    #[test]
    fn markdown_and_org_nest_note_headings_under_their_section() {
        let input = takeaway_export_core::ExportInput {
            enhanced_md: "# Discussion\n## Detail\ntext".into(),
            memo_md: Some("# Mine".into()),
            transcript: None,
            metadata: Some(takeaway_export_core::ExportMetadata {
                title: "Sync".into(),
                created_at: String::new(),
                participants: Vec::new(),
                event_title: None,
                duration: None,
            }),
        };
        let markdown = render_text(&input, Format::Markdown);
        assert!(markdown.contains("## My notes\n### Mine"), "{markdown}");
        assert!(
            markdown.contains("## Notes\n### Discussion\n#### Detail"),
            "{markdown}"
        );
        let org = render_text(&input, Format::Org);
        assert!(org.contains("* My notes\n** Mine"), "{org}");
        assert!(org.contains("* Notes\n** Discussion\n*** Detail"), "{org}");
    }

    #[test]
    fn nest_headings_skips_fenced_code_and_closes_level_gaps() {
        assert_eq!(
            nest_headings(
                "## Plan\n```sh\n# install deps\n```\n### Step\n~~~\n## kept\n~~~\n",
                2
            ),
            "### Plan\n```sh\n# install deps\n```\n#### Step\n~~~\n## kept\n~~~\n"
        );
        assert_eq!(nest_headings("#hashtag\ntext", 2), "#hashtag\ntext");
    }
}
