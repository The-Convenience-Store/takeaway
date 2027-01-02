//! A meeting's written notes: what the hosted model is asked and what is kept of its answer. The
//! Mac and the phone apps share the prompts and the document from here; each sends the request itself.

use serde_json::{Value, json};
use takeaway_transcript::template_app::{
    self, EnhanceSystem, EnhanceUser, Participant, Segment, Session, Template, Transcript,
};

use crate::MeetingExport;

/// Enough transcript to summarize.
pub const MIN_WORDS: usize = 5;
pub const MIN_CHARACTERS: usize = 160;
const MAX_PROMPT: usize = 1_000_000;

/// The body of `POST /llm/messages`. None when too little was said, or far too much.
pub fn request(export: &MeetingExport) -> Result<Option<String>, String> {
    let lines = export.transcript_lines();
    let words: usize = lines
        .iter()
        .map(|l| l.text.split_whitespace().count())
        .sum();
    let characters: usize = lines.iter().map(|l| l.text.trim().chars().count()).sum();
    if words < MIN_WORDS || characters < MIN_CHARACTERS {
        return Ok(None);
    }
    let meeting = &export.meeting;
    // Only when all of it was recorded here: an imported file's day is not known.
    let recorded_on = export
        .transcripts
        .iter()
        .all(|transcript| transcript.source == "live_capture")
        .then(|| export.transcripts.iter().map(|one| one.started_at_ms).min())
        .flatten()
        .and_then(template_app::recorded_on);
    let some = |value: &str| (!value.trim().is_empty()).then(|| value.to_owned());
    let system = template_app::render(Template::EnhanceSystem(EnhanceSystem {
        language: some(&meeting.language),
        format_override: String::new(),
    }))
    .map_err(|error| error.to_string())?;
    let user = template_app::render(Template::EnhanceUser(Box::new(EnhanceUser {
        session: Session {
            title: some(&meeting.title),
            started_at: some(&meeting.started_at),
            ended_at: some(&meeting.ended_at),
            event: None,
            recorded_on,
        },
        participants: meeting
            .participants
            .iter()
            .filter(|person| !person.display_name.trim().is_empty())
            .map(|person| Participant {
                name: person.display_name.clone(),
                job_title: some(&person.job_title),
            })
            .collect(),
        template: None,
        transcripts: vec![Transcript {
            segments: lines
                .into_iter()
                .map(|line| {
                    let (speaker, start_ms) = line.speaker.unzip();
                    Segment {
                        text: line.text,
                        speaker: speaker.unwrap_or_default(),
                        start_ms,
                    }
                })
                .collect(),
            started_at: None,
            ended_at: None,
            now_ms: None,
        }],
        pre_meeting_memo: String::new(),
        post_meeting_memo: meeting
            .note
            .as_ref()
            .map(|memo| memo.markdown.clone())
            .unwrap_or_default(),
        recording_pauses: String::new(),
    })))
    .map_err(|error| error.to_string())?;
    if system.len() + user.len() > MAX_PROMPT {
        return Ok(None);
    }
    Ok(Some(
        json!({
            "model": "Auto",
            "stream": true,
            "max_tokens": 8192,
            "system": system,
            "messages": [{ "role": "user", "content": [{ "type": "text", "text": user }] }],
        })
        .to_string(),
    ))
}

/// The text of a streamed answer. None unless the stream arrived whole. One that reached the
/// reply limit is kept up to its last whole line, as on the Mac.
pub fn reply_text(body: &[u8]) -> Option<String> {
    let mut text = String::new();
    let mut whole = false;
    let mut cut = false;
    for line in std::str::from_utf8(body).ok()?.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let Ok(event) = serde_json::from_str::<Value>(data.trim()) else {
            continue;
        };
        match event["type"].as_str() {
            Some("content_block_delta") => {
                text.push_str(event["delta"]["text"].as_str().unwrap_or_default());
            }
            Some("message_delta") => cut |= event["delta"]["stop_reason"] == "max_tokens",
            Some("message_stop") => whole = true,
            Some("error") => return None,
            _ => {}
        }
    }
    if cut {
        text.truncate(text.rfind('\n').map_or(0, |end| end + 1));
    }
    (whole && !text.trim().is_empty()).then_some(text)
}

/// A generated summary as the editor's document, with an empty paragraph before each heading
/// that follows content: the blank line people otherwise type between sections, which
/// Markdown can't carry.
pub fn summary_document(markdown: &str) -> Result<Value, String> {
    let mut document = untrusted_markdown_document(markdown)?;
    if let Some(blocks) = document.get_mut("content").and_then(Value::as_array_mut) {
        let mut spaced = Vec::with_capacity(blocks.len());
        for block in blocks.drain(..) {
            if block["type"] == "heading"
                && spaced
                    .last()
                    .is_some_and(|previous: &Value| previous["type"] != "heading")
            {
                spaced.push(json!({ "type": "paragraph" }));
            }
            spaced.push(block);
        }
        *blocks = spaced;
    }
    Ok(document)
}

/// Markdown someone else wrote, such as a model or an import. Remote images are dropped: one
/// tells its owner when, where and from what IP the note was opened.
pub fn untrusted_markdown_document(markdown: &str) -> Result<Value, String> {
    let mut document =
        takeaway_tiptap::md_to_tiptap_json(markdown).map_err(|error| error.to_string())?;
    drop_remote_images(&mut document);
    give_task_ids(&mut document);
    Ok(document)
}

/// Markdown can't carry a task's identity, so a checkbox that came from Markdown has none. The
/// Action items page mirrors only tasks that have one, so each gets the ids and the status the
/// editor gives a task it creates itself. A task that already has an id keeps it.
pub fn give_task_ids(node: &mut Value) {
    if node["type"] == "taskItem" {
        let checked = node["attrs"]["checked"].as_bool().unwrap_or(false);
        if !node["attrs"].is_object() {
            node["attrs"] = json!({});
        }
        let attrs = node["attrs"].as_object_mut().expect("attrs is an object");
        let missing = |attrs: &serde_json::Map<String, Value>, key: &str| {
            attrs
                .get(key)
                .and_then(Value::as_str)
                .is_none_or(|id| id.trim().is_empty())
        };
        if missing(attrs, "taskId") {
            attrs.insert("taskId".into(), json!(uuid::Uuid::new_v4().to_string()));
        }
        if missing(attrs, "taskItemId") {
            attrs.insert("taskItemId".into(), json!(uuid::Uuid::new_v4().to_string()));
        }
        if !attrs.contains_key("status") {
            attrs.insert(
                "status".into(),
                json!(if checked { "done" } else { "todo" }),
            );
        }
        attrs.insert("checked".into(), json!(checked));
    }
    if let Some(children) = node.get_mut("content").and_then(Value::as_array_mut) {
        children.iter_mut().for_each(give_task_ids);
    }
}

fn drop_remote_images(node: &mut Value) {
    let Some(content) = node.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    content.retain(|child| {
        let attrs = &child["attrs"];
        child["type"] != "image"
            || attrs["attachmentId"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
            || attrs["src"]
                .as_str()
                .is_none_or(|src| src.to_ascii_lowercase().starts_with("data:image/"))
    });
    content.iter_mut().for_each(drop_remote_images);
}

/// The text of the first heading, trimmed and capped. An untitled note takes it as its name.
pub fn first_heading(document: &Value) -> Option<String> {
    fn text(node: &Value, out: &mut String) {
        if let Some(t) = node["text"].as_str() {
            out.push_str(t);
        }
        for child in node["content"].as_array().into_iter().flatten() {
            text(child, out);
        }
    }
    if document["type"] == "heading" {
        let mut out = String::new();
        text(document, &mut out);
        let out = out.trim();
        return (!out.is_empty()).then(|| out.chars().take(80).collect());
    }
    document["content"]
        .as_array()?
        .iter()
        .find_map(first_heading)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_reply_cut_at_its_limit_keeps_its_whole_lines() {
        let body = concat!(
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"- Ship it\\n- Tell the te\"}}\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"}}\n",
            "data: {\"type\":\"message_stop\"}\n",
        );
        assert_eq!(super::reply_text(body.as_bytes()).unwrap(), "- Ship it\n");
    }

    #[test]
    fn images_that_never_leave_the_device_are_kept() {
        use super::drop_remote_images;
        use serde_json::json;
        // An image stored on this Mac, and a data: image, are kept.
        let mut kept = json!({"type": "doc", "content": [
            {"type": "image", "attrs": {"attachmentId": "att_1", "src": "https://t.example/a.png"}},
            {"type": "image", "attrs": {"src": "data:image/png;base64,AAAA"}}
        ]});
        drop_remote_images(&mut kept);
        assert_eq!(kept["content"].as_array().unwrap().len(), 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript_render::tests::{export, transcript};

    fn asked(source: &str) -> String {
        let said = "We agreed the price list goes to every customer on Friday. ".repeat(4);
        let mut heard = transcript(vec![json!({ "text": said })], Vec::new());
        heard.source = source.into();
        heard.started_at_ms = 1_798_804_800_000;
        request(&export(vec![heard], Vec::new())).unwrap().unwrap()
    }

    #[test]
    fn a_recording_made_here_tells_the_model_its_day() {
        let body = asked("live_capture");
        assert!(body.contains("Recorded: Friday, 1 January 2027"), "{body}");
    }

    #[test]
    fn an_imported_file_gets_no_day() {
        assert!(!asked("batch_transcription").contains("Recorded: "));
    }
}
