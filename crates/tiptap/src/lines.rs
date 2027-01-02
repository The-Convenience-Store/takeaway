//! A note as plain text, one line per block, and plain-text edits put back into the note without
//! rebuilding the blocks nobody touched.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::merge::longest_common_subsequence;

/// A line break inside a block, which must not look like the end of the block.
const INNER_BREAK: char = '\u{2028}';

struct Line {
    path: Vec<usize>,
    text: String,
}

fn is_line(node: &Value) -> bool {
    matches!(
        node["type"].as_str(),
        Some("paragraph" | "heading" | "codeBlock")
    )
}

fn children(node: &Value) -> &[Value] {
    node["content"].as_array().map_or(&[], Vec::as_slice)
}

/// Has as many characters as the node's own text, if it is text.
fn inline_text(node: &Value) -> String {
    match node["text"].as_str() {
        Some(text) => text.replace('\n', &INNER_BREAK.to_string()),
        None if node["type"] == "hardBreak" => INNER_BREAK.into(),
        None => node["attrs"]["label"]
            .as_str()
            .unwrap_or_default()
            .replace('\n', " "),
    }
}

fn lines(node: &Value, path: &mut Vec<usize>, found: &mut Vec<Line>) {
    if is_line(node) {
        found.push(Line {
            path: path.clone(),
            text: children(node).iter().map(inline_text).collect(),
        });
        return;
    }
    for (index, child) in children(node).iter().enumerate() {
        path.push(index);
        lines(child, path, found);
        path.pop();
    }
}

fn document_lines(doc: &Value) -> Vec<Line> {
    let mut found = Vec::new();
    lines(doc, &mut Vec::new(), &mut found);
    found
}

pub fn document_text(doc: &Value) -> String {
    document_lines(doc)
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Changes `doc` so that [`document_text`] gives exactly `text`. A line that stays keeps its block,
/// an edited line keeps its block and the style around the edit, and a line added inside a list
/// becomes an item of it. `task_id` makes the id of a new task.
pub fn with_document_text(doc: &Value, text: &str, task_id: &mut dyn FnMut() -> String) -> Value {
    let old = document_lines(doc);
    let before: Vec<_> = old.iter().map(|line| line.text.clone()).collect();
    let after: Vec<_> = text.split('\n').map(str::to_owned).collect();
    let mut changes = Changes {
        lines: HashMap::new(),
        added: HashMap::new(),
        task_id,
    };
    let (mut a, mut c) = (0, 0);
    let mut same = same_lines(&before, &after);
    same.push((before.len(), after.len()));
    for (b, d) in same {
        // Changed lines are paired in order, so a reworded task stays the same task.
        let edited = (b - a).min(d - c);
        for (line, text) in old[a..b].iter().zip(&after[c..]).take(edited) {
            changes.lines.insert(line.path.clone(), Some(text.clone()));
        }
        for line in &old[a + edited..b] {
            changes.lines.insert(line.path.clone(), None);
        }
        if c + edited < d {
            let previous = (a + edited).checked_sub(1).map(|at| &old[at]);
            let place = place(doc, previous, old.get(b));
            changes.added.insert(place, after[c + edited..d].to_vec());
        }
        (a, c) = (b + 1, d + 1);
    }
    rebuild(doc, &mut Vec::new(), &mut changes).unwrap_or_else(|| json!({ "type": "doc" }))
}

/// Pairs of lines that stay, in order.
fn same_lines(before: &[String], after: &[String]) -> Vec<(usize, usize)> {
    // shortcut: beyond this many comparisons the changed middle counts as rewritten; use a
    // linear-space diff if notes get that long.
    const MOST: usize = 4_000_000;
    let head = before
        .iter()
        .zip(after)
        .take_while(|(old, new)| old == new)
        .count();
    let tail = before[head..]
        .iter()
        .rev()
        .zip(after[head..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    let (old, new) = (
        &before[head..before.len() - tail],
        &after[head..after.len() - tail],
    );
    let mut same: Vec<_> = (0..head).map(|at| (at, at)).collect();
    if old.len().saturating_mul(new.len()) <= MOST {
        let middle = longest_common_subsequence(old, new);
        same.extend(middle.into_iter().map(|(a, b)| (a + head, b + head)));
    }
    same.extend(
        (1..=tail)
            .rev()
            .map(|at| (before.len() - at, after.len() - at)),
    );
    same
}

/// Where new lines go: into the innermost block that holds both neighbours, before this child.
fn place(doc: &Value, previous: Option<&Line>, next: Option<&Line>) -> (Vec<usize>, usize) {
    let Some(previous) = previous else {
        return (Vec::new(), 0);
    };
    let path = &previous.path;
    let shared = next.map_or(0, |next| {
        path.iter()
            .zip(&next.path)
            .take_while(|(a, b)| a == b)
            .count()
    });
    let mut parent = path[..shared]
        .iter()
        .fold(doc, |node, at| &node["content"][at]);
    let mut depth = shared;
    // Between two cells there is no room for text, so it goes at the end of the first one.
    while matches!(parent["type"].as_str(), Some("table" | "tableRow")) {
        parent = &parent["content"][path[depth]];
        depth += 1;
    }
    (path[..depth].to_vec(), path[depth] + 1)
}

struct Changes<'a> {
    /// The new text of a line, or None for one that was deleted.
    lines: HashMap<Vec<usize>, Option<String>>,
    added: HashMap<(Vec<usize>, usize), Vec<String>>,
    task_id: &'a mut dyn FnMut() -> String,
}

fn rebuild(node: &Value, path: &mut Vec<usize>, changes: &mut Changes) -> Option<Value> {
    let mut node = node.clone();
    if is_line(&node) {
        return match changes.lines.get(path) {
            None => Some(node),
            Some(None) => None,
            Some(Some(text)) => {
                let content = edited(children(&node), text, node["type"] == "codeBlock");
                set_content(&mut node, content);
                Some(node)
            }
        };
    }
    let old = children(&node).to_vec();
    let mut new = Vec::with_capacity(old.len());
    for at in 0..=old.len() {
        let added = changes.added.remove(&(path.clone(), at));
        for text in added.unwrap_or_default() {
            new.push(block(node["type"].as_str(), &text, changes.task_id));
        }
        if let Some(child) = old.get(at) {
            path.push(at);
            new.extend(rebuild(child, path, changes));
            path.pop();
        }
    }
    let cell = matches!(node["type"].as_str(), Some("tableCell" | "tableHeader"));
    if new.is_empty() && !old.is_empty() && !path.is_empty() && !cell {
        return None;
    }
    if new != old {
        set_content(&mut node, new);
    }
    Some(node)
}

fn set_content(node: &mut Value, content: Vec<Value>) {
    if content.is_empty() {
        node.as_object_mut().map(|node| node.remove("content"));
    } else {
        node["content"] = content.into();
    }
}

fn block(parent: Option<&str>, text: &str, task_id: &mut dyn FnMut() -> String) -> Value {
    let mut line = json!({ "type": "paragraph" });
    if !text.is_empty() {
        line["content"] = json!([{ "type": "text", "text": text }]);
    }
    match parent {
        Some("bulletList" | "orderedList") => json!({ "type": "listItem", "content": [line] }),
        Some("taskList") => json!({
            "type": "taskItem",
            "attrs": { "taskId": task_id(), "taskItemId": task_id(), "status": "todo", "checked": false },
            "content": [line],
        }),
        _ => line,
    }
}

/// Replaces only what differs between the line and `text`, so links, mentions and styles outside
/// the edit stay.
fn edited(content: &[Value], text: &str, code: bool) -> Vec<Value> {
    let old: Vec<char> = content
        .iter()
        .flat_map(|node| inline_text(node).chars().collect::<Vec<_>>())
        .collect();
    let new: Vec<char> = text.chars().collect();
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let end = old.len() - tail;
    let mut typed: String = new[start..new.len() - tail].iter().collect();
    if code {
        typed = typed.replace(INNER_BREAK, "\n");
    }
    let mut typed = Some(typed);
    let plain = json!({ "type": "text" });
    let mut kept = Vec::new();
    let mut at = 0;
    for node in content {
        let length = inline_text(node).chars().count();
        let from = at;
        at += length;
        let Some(text) = node["text"].as_str() else {
            if at > start
                && let Some(typed) = typed.take()
            {
                push_text(&mut kept, &plain, &typed);
            }
            if at <= start || from >= end {
                kept.push(node.clone());
            }
            continue;
        };
        let part = |from: usize, to: usize| text.chars().skip(from).take(to.saturating_sub(from));
        push_text(
            &mut kept,
            node,
            &part(0, start.saturating_sub(from)).collect::<String>(),
        );
        if at > start
            && let Some(typed) = typed.take()
        {
            let style = if from < start { node } else { &plain };
            push_text(&mut kept, style, &typed);
        }
        push_text(
            &mut kept,
            node,
            &part(end.saturating_sub(from), length).collect::<String>(),
        );
    }
    if let Some(typed) = typed {
        push_text(&mut kept, &plain, &typed);
    }
    kept
}

fn push_text(nodes: &mut Vec<Value>, like: &Value, text: &str) {
    if text.is_empty() {
        return;
    }
    let mut node = like.clone();
    if let Some(last) = nodes.last_mut()
        && let Some(before) = last["text"].as_str().map(str::to_owned)
    {
        node["text"] = before.as_str().into();
        if *last == node {
            last["text"] = (before + text).into();
            return;
        }
    }
    node["text"] = text.into();
    nodes.push(node);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Value {
        json!({ "type": "text", "text": text })
    }

    fn paragraph(content: Vec<Value>) -> Value {
        json!({ "type": "paragraph", "content": content })
    }

    fn task(id: &str, content: Vec<Value>) -> Value {
        json!({ "type": "taskItem", "attrs": { "taskId": id, "status": "done" }, "content": content })
    }

    fn note() -> Value {
        json!({ "type": "doc", "content": [
            { "type": "heading", "attrs": { "level": 2 }, "content": [text("Plan")] },
            { "type": "horizontalRule" },
            { "type": "taskList", "content": [
                task("a", vec![paragraph(vec![text("Call Riya")]), json!({ "type": "taskList", "content": [
                    task("a1", vec![paragraph(vec![text("Find her number")])]),
                ]})]),
                task("b", vec![paragraph(vec![
                    text("Ask "),
                    json!({ "type": "mention-@", "attrs": { "id": "h", "label": "Maya" } }),
                    text(" about "),
                    json!({ "type": "text", "text": "the deck", "marks": [{ "type": "bold" }] }),
                ])]),
            ]},
            { "type": "table", "content": [{ "type": "tableRow", "content": [
                { "type": "tableCell", "content": [paragraph(vec![text("left")])] },
                { "type": "tableCell", "content": [paragraph(vec![text("right")])] },
            ]}]},
            { "type": "codeBlock", "content": [text("one\ntwo")] },
        ]})
    }

    fn save(doc: &Value, text: &str) -> Value {
        let mut made = 0;
        let saved = with_document_text(doc, text, &mut || {
            made += 1;
            format!("new-{made}")
        });
        assert_eq!(document_text(&saved), text);
        saved
    }

    const NOTE: &str =
        "Plan\nCall Riya\nFind her number\nAsk Maya about the deck\nleft\nright\none\u{2028}two";

    #[test]
    fn every_edit_reads_back_exactly_as_typed() {
        assert_eq!(document_text(&note()), NOTE);
        assert_eq!(save(&note(), NOTE), note());
        // Every line deleted, reworded or followed by new ones, alone and with its neighbour.
        let lines: Vec<_> = NOTE.split('\n').collect();
        for from in 0..=lines.len() {
            for to in from..=lines.len() {
                for new in [&[][..], &["x"], &["", " y ", "z"]] {
                    let text = [&lines[..from], new, &lines[to..]].concat().join("\n");
                    let saved = save(&note(), &text);
                    save(&saved, NOTE);
                }
            }
        }
        for text in ["", "\n", "\n\na\n", "  a  \n"] {
            save(&note(), text);
            save(&json!({ "type": "doc" }), text);
        }
    }

    #[test]
    fn untouched_lines_keep_their_blocks_and_edited_ones_their_style() {
        let edited = NOTE
            .replace("Call Riya", "Call Riya today\nCall Sam")
            .replace("the deck", "the new deck")
            .replace("left", "left\nmore")
            .replace("two", "two\nafter");
        let saved = save(&note(), &edited);
        let mut expected = note();
        let tasks = &mut expected["content"][2]["content"];
        tasks[0]["content"][0]["content"][0] = text("Call Riya today");
        tasks[0]["content"]
            .as_array_mut()
            .unwrap()
            .insert(1, paragraph(vec![text("Call Sam")]));
        tasks[1]["content"][0]["content"][3]["text"] = json!("the new deck");
        let cells = &mut expected["content"][3]["content"][0]["content"];
        cells[0]["content"] = json!([paragraph(vec![text("left")]), paragraph(vec![text("more")])]);
        expected["content"]
            .as_array_mut()
            .unwrap()
            .push(paragraph(vec![text("after")]));
        assert_eq!(saved, expected);

        // A line between two tasks is a new, open task.
        let list = json!({ "type": "doc", "content": [{ "type": "taskList", "content": [
            task("a", vec![paragraph(vec![text("one")])]),
            task("b", vec![paragraph(vec![text("two")])]),
        ]}]});
        let saved = save(&list, "one\nmiddle\ntwo");
        let tasks = &saved["content"][0]["content"];
        assert_eq!(tasks[1]["attrs"]["taskId"], "new-1");
        assert_eq!(tasks[1]["attrs"]["status"], "todo");
        assert_eq!(
            (&tasks[0], &tasks[2]),
            (
                &list["content"][0]["content"][0],
                &list["content"][0]["content"][1]
            )
        );
    }
}
