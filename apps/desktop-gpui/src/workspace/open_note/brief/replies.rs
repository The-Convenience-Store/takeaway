//! What the brief asks for and how its reply is read.

use super::*;

#[test]
fn a_stray_brace_after_the_brief_is_ignored_streamed_and_final() {
    let reply = r#"{"opener":"a","bullets":["b","thread from Nov 30."]}}"#;
    let expected = "**a**\n\n- b\n- thread from Nov 30.";
    assert_eq!(final_brief(reply).as_deref(), Some(expected));
    assert_eq!(streamed_brief(reply), expected);
}

#[test]
fn a_plain_reply_is_read_or_refused_and_never_an_empty_note() {
    assert_eq!(
        final_brief("- one\n- two\n- three").as_deref(),
        Some("- one\n- two\n- three")
    );
    for reply in [
        "",
        "  ",
        "I could not write a brief.",
        "{\"opener\": \"Half",
    ] {
        assert_eq!(final_brief(reply), None, "{reply:?}");
    }
}

#[test]
fn the_brief_prompt_carries_the_meeting_text_rule() {
    let rule = takeaway_template_app::MEETING_TEXT_RULE.trim();
    assert!(super::system_prompt("English").ends_with(rule));
}

#[test]
fn the_brief_prompt_gives_today_and_guards_against_old_dates_and_open_guesses() {
    let event = BriefEvent {
        title: "Pricing sync".into(),
        started_at: String::new(),
        ended_at: String::new(),
        is_all_day: false,
        location: String::new(),
        description: String::new(),
        participants: vec![EventParticipant {
            name: "Maya Chen".into(),
            email: "maya@example.com".into(),
            is_current_user: false,
        }],
    };
    let note = PastNote {
        title: "Pricing sync".into(),
        date_label: "Mar 10, 2026".into(),
        participant_names: vec!["Maya Chen".into()],
        source_summary: "Key fact".into(),
        relationship: Relationship::MatchingTitle,
        summary: Some("Key fact".into()),
        date_ms: 1,
    };
    let prompt = user_prompt(&event, &[&note], "Dec 28, 2026");
    let today = "Today's date: Dec 28, 2026";
    let today_at = prompt.find(today).expect("today's date in the prompt");
    let upcoming_at = prompt
        .find("# Upcoming meeting")
        .expect("upcoming meeting heading");
    assert!(today_at < upcoming_at, "{prompt}");
    assert!(
        prompt.contains("## Pricing sync (Mar 10, 2026)"),
        "{prompt}"
    );
    let system = system_prompt("English");
    assert!(system.contains("- The user message gives today's date. Never write of an older meeting's date as today or as coming. When a date matters, give the date of the meeting the fact comes from."));
    assert!(system.contains("- Say something is still open only if the newest meeting note that mentions it says so. Do not guess what happened since."));
}

#[test]
fn streamed_json_reads_as_a_growing_brief_and_markdown_replies_need_three_bullets() {
    let reply = r#"{"opener": "Confirm the **pricing** decision", "bullets": ["- Ana owns the SKU list", "Legal review is open", "Listen for budget"]}"#;
    let shown: Vec<String> = (1..=reply.len())
        .filter(|end| reply.is_char_boundary(*end))
        .map(|end| streamed_brief(&reply[..end]))
        .collect();
    assert!(shown.contains(&"**Confirm the pri**".to_owned()));
    assert!(
        shown.contains(&"**Confirm the pricing decision**\n\n- Ana owns the SKU list".to_owned())
    );
    let brief = "**Confirm the pricing decision**\n\n- Ana owns the SKU list\n- Legal review is open\n- Listen for budget";
    assert_eq!(shown.last().unwrap(), brief);
    assert_eq!(final_brief(reply).unwrap(), brief);
    // The fallback keeps a Markdown reply only with exactly three bullets.
    let markdown = "## Recap:\nConfirm the pricing decision\n- Ana owns the SKU list\n- Legal review is open\n- Listen for budget";
    assert_eq!(final_brief(markdown).unwrap(), brief);
    assert_eq!(final_brief("Confirm pricing\n- One\n- Two"), None);
}
