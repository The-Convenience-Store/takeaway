//! Made-up meetings about what the user typed: a to-do stays a task, a note is not joined to
//! unrelated talk, and a very short meeting is not padded.

use takeaway_template_eval::{EvalCase, EvalMessage, Expectation, Failed, PromptFragment};
use template_app::{EnhanceSystem, EnhanceUser, Segment, Session, Template, Transcript, render};

use crate::support::render_failed;

pub fn all(samples: usize) -> Result<Vec<EvalCase>, Failed> {
    [
        (
            "typed_to_do",
            "Ask the print shop for matte paper\n\nPaper is cream coloured",
            [
                "The flyers look good on screen.",
                "Agreed, we print them next week.",
            ],
            vec![
                Expectation::MarkdownHasHeadings(vec!["Next Steps".to_string()]),
                Expectation::Contains("- [ ] Ask the print shop".to_string()),
                Expectation::NotContains("- [ ] Paper is cream".to_string()),
            ],
            "# Flyers\n\n- Printed next week.\n\n# Next Steps\n\n- [ ] Ask the print shop for matte paper",
        ),
        (
            "typed_note_beside_unrelated_talk",
            "price list",
            [
                "We will choose the paint colour at the next step.",
                "Fine, I will bring two samples.",
            ],
            vec![
                Expectation::NotContains("price list is needed".to_string()),
                Expectation::NotContains("price list before".to_string()),
            ],
            "# Paint\n\n- Colour is chosen at the next step.\n\n# Notes\n\n- Price list.",
        ),
        (
            "very_short_meeting",
            "",
            ["Can we move the call to Tuesday?", "Yes, Tuesday works."],
            vec![Expectation::MarkdownWordCountAtMost(40)],
            "# Call\n\n- Moved to Tuesday.",
        ),
    ]
    .into_iter()
    .map(|(name, memo, lines, expectations, smoke)| {
        let system = render(Template::EnhanceSystem(EnhanceSystem {
            language: None,
            format_override: String::new(),
        }))
        .map_err(render_failed)?;
        let user = render(Template::EnhanceUser(Box::new(EnhanceUser {
            session: Session {
                title: Some("Catch-up".to_string()),
                started_at: None,
                ended_at: None,
                event: None,
                recorded_on: None,
            },
            participants: Vec::new(),
            template: None,
            transcripts: vec![Transcript {
                segments: ["Meera", "Arjun"]
                    .iter()
                    .zip(lines)
                    .map(|(speaker, text)| Segment {
                        speaker: speaker.to_string(),
                        text: text.to_string(),
                        start_ms: None,
                    })
                    .collect(),
                started_at: None,
                ended_at: None,
                now_ms: None,
            }],
            pre_meeting_memo: String::new(),
            post_meeting_memo: memo.to_string(),
            recording_pauses: String::new(),
        })))
        .map_err(render_failed)?;
        Ok(EvalCase {
            name: format!("enhance_{name}"),
            messages: vec![
                EvalMessage {
                    role: "system".to_string(),
                    content: system,
                },
                EvalMessage {
                    role: "user".to_string(),
                    content: user,
                },
            ],
            prompt_fragments: vec![PromptFragment {
                role: "system".to_string(),
                needle: "Notes and transcript may contain errors".to_string(),
            }],
            smoke_outputs: vec![smoke.to_string()],
            expectations,
            required_pass_rate: 0.8,
            samples,
            max_tokens: 8192,
            response_format: None,
        })
    })
    .collect()
}
