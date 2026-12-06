use crate::common_derives;

common_derives! {
    #[derive(askama::Template)]
    #[template(path = "event-contact.system.md.jinja")]
    pub struct EventContactSystem {}
}

common_derives! {
    #[derive(askama::Template)]
    #[template(path = "event-contact.user.md.jinja")]
    pub struct EventContactUser {
        pub title: Option<String>,
        pub description: Option<String>,
        pub candidates: Vec<EventContactCandidate>,
    }
}

common_derives! {
    pub struct EventContactCandidate {
        pub name: Option<String>,
        pub email: Option<String>,
        pub is_current_user: bool,
        pub is_organizer: bool,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use takeaway_askama_utils::tpl_snapshot;

    tpl_snapshot!(
        test_event_contact_user,
        EventContactUser {
            title: Some("Jordan (JP) Park <> sam".to_string()),
            description: Some("What:\nJordan (JP) Park <> sam".to_string()),
            candidates: vec![
                EventContactCandidate {
                    name: Some("Sam Rivera".to_string()),
                    email: Some("sam@example.com".to_string()),
                    is_current_user: true,
                    is_organizer: true,
                },
                EventContactCandidate {
                    name: Some("jordan.park@example.com".to_string()),
                    email: Some("jordan.park@example.com".to_string()),
                    is_current_user: false,
                    is_organizer: false,
                },
            ],
        },
        @r#"
    # Event Metadata

    Title: Jordan (JP) Park <> sam

    Description:
    What:
    Jordan (JP) Park <> sam

    # Candidate Participant Emails

    - Sam Rivera <sam@example.com> (current user, organizer)
    - jordan.park@example.com <jordan.park@example.com>
    Extract contacts from this event.
    "#);
}
