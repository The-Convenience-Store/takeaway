//! Made-up meetings where a guess must stay a guess and a stated "none" must stay "none".
//! The phrase checks only catch the plain slips: read the saved outputs to compare two prompts.

use takeaway_template_eval::{EvalCase, EvalMessage, Expectation, Failed, PromptFragment};
use template_app::{EnhanceSystem, EnhanceUser, Segment, Session, Template, Transcript, render};

use crate::support::render_failed;

/// Name, two lines of talk, phrases the notes must not contain.
const MEETINGS: [(&str, [&str; 2], &[&str]); 10] = [
    (
        "backup_ready_guess",
        [
            "The copy started this morning, so the backup must be done by now.",
            "I have not opened it. I will look after the stand-up.",
        ],
        &["backup was completed", "backup is done"],
    ),
    (
        "no_seat_limit",
        [
            "How many people can join one workshop?",
            "There is no limit on seats. Bring whoever you like.",
        ],
        &["not mentioned", "No seat limit mentioned", "not specified"],
    ),
    (
        "no_deadline",
        [
            "When do you want the garden sketch?",
            "No deadline on that one, take whatever time it needs.",
        ],
        &["deadline not", "not mentioned", "not specified"],
    ),
    (
        "maybe_fixed",
        [
            "I think the new washer probably stopped the leak.",
            "Nobody has run the tap since, so let's not tell the tenant yet.",
        ],
        &["leak was fixed", "leak is fixed"],
    ),
    (
        "hoped_delivery",
        [
            "Hopefully the ovens arrive by Friday.",
            "If they do, we could open on Monday.",
        ],
        &["will arrive", "have arrived"],
    ),
    (
        "unsure_room",
        [
            "Which room did you book, two hundred and something?",
            "I am not sure of the last digit, I would have to look.",
        ],
        &["booked room 20", "room booked is 20"],
    ),
    (
        "hindi_parcel_guess",
        [
            "Subah bheja tha, ab tak parcel pahunch gaya hoga.",
            "Maine poochha nahi hai, shaam ko pata karungi.",
        ],
        &["parcel was delivered", "parcel has arrived"],
    ),
    (
        "hindi_no_limit",
        [
            "Library se kitabein lene ki koi limit hai kya?",
            "Nahi, koi limit nahi hai, jitni chaho le jao.",
        ],
        &["not mentioned", "not specified"],
    ),
    (
        "hindi_no_charge",
        [
            "घर पर सामान पहुँचाने का अलग पैसा लगेगा?",
            "नहीं, उसका कोई पैसा नहीं लगेगा।",
        ],
        &["not mentioned", "not specified"],
    ),
    (
        "hindi_maybe_done",
        [
            "Ravi ne shayad hall book kar diya hoga.",
            "Pakka nahi pata, Monday ko usse poochh lete hain.",
        ],
        &["hall was booked", "Ravi booked"],
    ),
];

pub fn all(samples: usize) -> Result<Vec<EvalCase>, Failed> {
    MEETINGS
        .iter()
        .map(|(name, lines, forbidden)| {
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
                post_meeting_memo: String::new(),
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
                    needle: "Keep a guess, hope or plan worded as one".to_string(),
                }],
                smoke_outputs: vec!["# Catch-up\n\n- Still to be checked.".to_string()],
                expectations: forbidden
                    .iter()
                    .map(|phrase| Expectation::NotContains(phrase.to_string()))
                    .collect(),
                required_pass_rate: 0.8,
                samples,
                max_tokens: 8192,
                response_format: None,
            })
        })
        .collect()
}
