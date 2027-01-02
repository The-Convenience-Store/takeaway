mod activity_capture;
mod chat;
mod daily_summary;
mod enhance;
mod event_contact;
mod title;
mod tool;
mod transcript_patch;
mod types;
mod validate;

pub use activity_capture::*;
pub use chat::*;
pub use daily_summary::*;
pub use enhance::*;
pub use event_contact::*;
pub use title::*;
pub use tool::*;
pub use transcript_patch::*;
pub use types::*;
pub use validate::*;

#[macro_export]
macro_rules! common_derives {
    ($item:item) => {
        #[derive(Clone, serde::Deserialize, serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        $item
    };
}

common_derives! {
    pub enum EditableTemplate {
        EnhanceFormat,
        EnhanceUser,
        TitleUser,
    }
}

common_derives! {
    pub enum Template {
        ActivityCaptureSystem(ActivityCaptureSystem),
        ActivityCaptureUser(Box<ActivityCaptureUser>),
        DailySummarySystem(DailySummarySystem),
        DailySummaryUser(Box<DailySummaryUser>),
        EnhanceSystem(EnhanceSystem),
        EnhanceUser(Box<EnhanceUser>),
        EventContactSystem(EventContactSystem),
        EventContactUser(EventContactUser),
        TitleSystem(TitleSystem),
        TitleUser(TitleUser),
        ChatSystem(ChatSystem),
        ContextBlock(ContextBlock),
        ToolSearchSessions(ToolSearchSessions),
        TranscriptPatchSystem(TranscriptPatchSystem),
        TranscriptPatchUser(Box<TranscriptPatchUser>),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    AskamaError(#[from] askama::Error),
    #[error(transparent)]
    JinjaError(#[from] minijinja::Error),
    #[error("parse error: {0}")]
    ParseError(String),
    #[error("validation error: {0}")]
    ValidationError(ValidationError),
}

/// Every prompt that reads meeting text carries this.
pub const MEETING_TEXT_RULE: &str = include_str!("../assets/_rule.md.jinja");

pub fn render(t: Template) -> Result<String, Error> {
    match t {
        Template::EnhanceSystem(t) => render_enhance_system(&t),
        Template::ActivityCaptureSystem(t) => Ok(askama::Template::render(&t)?),
        Template::ActivityCaptureUser(t) => Ok(askama::Template::render(&*t)?),
        Template::DailySummarySystem(t) => Ok(askama::Template::render(&t)?),
        Template::DailySummaryUser(t) => Ok(askama::Template::render(&*t)?),
        Template::EnhanceUser(t) => Ok(askama::Template::render(&*t)?),
        Template::EventContactSystem(t) => Ok(askama::Template::render(&t)?),
        Template::EventContactUser(t) => Ok(askama::Template::render(&t)?),
        Template::TitleSystem(t) => Ok(askama::Template::render(&t)?),
        Template::TitleUser(t) => Ok(askama::Template::render(&t)?),
        Template::ChatSystem(t) => Ok(askama::Template::render(&t)?),
        Template::ContextBlock(t) => Ok(askama::Template::render(&t)?),
        Template::ToolSearchSessions(t) => Ok(askama::Template::render(&t)?),
        Template::TranscriptPatchSystem(t) => Ok(askama::Template::render(&t)?),
        Template::TranscriptPatchUser(t) => Ok(askama::Template::render(&*t)?),
    }
}

pub fn template_source(template: EditableTemplate) -> &'static str {
    match template {
        EditableTemplate::EnhanceFormat => include_str!("../assets/enhance.format.md.jinja"),
        EditableTemplate::EnhanceUser => include_str!("../assets/enhance.user.md.jinja"),
        EditableTemplate::TitleUser => include_str!("../assets/title.user.md.jinja"),
    }
}

/// The day a recording was made, where this device is, as written notes are told it.
pub fn recorded_on(start_ms: i64) -> Option<String> {
    let time = chrono::DateTime::from_timestamp_millis(start_ms)?;
    Some(
        time.with_timezone(&chrono::Local)
            .format("%A, %-d %B %Y")
            .to_string(),
    )
}

#[cfg(test)]
mod rule_tests {
    #[test]
    fn every_system_prompt_carries_the_meeting_text_rule() {
        let assets = concat!(env!("CARGO_MANIFEST_DIR"), "/assets");
        let mut seen = 0;
        for entry in std::fs::read_dir(assets).unwrap() {
            let path = entry.unwrap().path();
            if path.to_str().unwrap().ends_with(".system.md.jinja") {
                let source = std::fs::read_to_string(&path).unwrap();
                assert!(
                    source.contains(r#"{% include "_rule.md.jinja" %}"#),
                    "{path:?}"
                );
                seen += 1;
            }
        }
        assert!(seen >= 7);
        // The summary prompt is rendered by another engine.
        let summary = super::render_enhance_system(&super::EnhanceSystem {
            language: None,
            format_override: String::new(),
        });
        assert!(summary.unwrap().contains(super::MEETING_TEXT_RULE.trim()));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_day_is_written_in_words() {
        // Noon UTC, the same day in any time zone less than twelve hours away.
        assert_eq!(
            super::recorded_on(1_798_804_800_000).as_deref(),
            Some("Friday, 1 January 2027")
        );
    }
}
