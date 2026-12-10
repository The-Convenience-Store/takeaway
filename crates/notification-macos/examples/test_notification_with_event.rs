mod common;

use notification_macos::*;

use std::time::Duration;

fn main() {
    common::run_app(|| {
        std::thread::sleep(Duration::from_millis(200));

        setup_expanded_accept_handler(|id, _tag| {
            println!("expanded_accept: {}", id);
        });
        setup_collapsed_confirm_handler(|id, _tag| {
            println!("collapsed_confirm: {}", id);
        });
        setup_dismiss_handler(|id, _tag| {
            println!("dismiss: {}", id);
        });
        setup_collapsed_timeout_handler(|id, _tag| {
            println!("collapsed_timeout: {}", id);
        });

        let participants = vec![
            Participant {
                name: None,
                email: "someone@example.com".to_string(),
                status: ParticipantStatus::Accepted,
            },
            Participant {
                name: Some("John Smith".to_string()),
                email: "john@team.example.com".to_string(),
                status: ParticipantStatus::Accepted,
            },
            Participant {
                name: Some("Morgan Lee".to_string()),
                email: "morganlee@team.example.com".to_string(),
                status: ParticipantStatus::Maybe,
            },
            Participant {
                name: Some("Tony Stark".to_string()),
                email: "tony@team.example.com".to_string(),
                status: ParticipantStatus::Declined,
            },
        ];

        let event_details = EventDetails {
            what: "Discovery call - Apple <> Takeaway".to_string(),
            timezone: Some("America/Cupertino".to_string()),
            location: Some("https://zoom.us/j/123456789".to_string()),
        };

        let start_time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 70;

        let icon = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../apps/desktop-gpui/packaging/resources/notification-icons/zoom.svg"
        );
        let mut notification = Notification::builder()
            .key("event:apple-discovery-call")
            .title("Discovery call")
            .message("8:30 – 10:00 PM")
            .source(NotificationSource::CalendarEvent {
                event_id: "apple-discovery-call".to_string(),
            })
            .participants(participants)
            .event_details(event_details)
            .action_label("Join Zoom & record")
            .action(NotificationAction::JoinAndRecord)
            .icon(NotificationIcon::Path { path: icon.into() })
            .accent_color("#9fe1e7")
            .start_time(start_time)
            .build();
        notification.action_menu = Some(NotificationActionMenu {
            label: "Open meeting".into(),
            action: NotificationAction::OpenMeeting,
        });

        show(&notification);
        std::thread::sleep(Duration::from_secs(100));
        std::process::exit(0);
    });
}
