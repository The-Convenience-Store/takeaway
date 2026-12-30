use std::panic::AssertUnwindSafe;
use std::time::Duration;

use block2::RcBlock;
use objc2::runtime::Bool;
use objc2_event_kit::{EKEntityType, EKReminder};
use objc2_foundation::{NSError, NSString};

use crate::error::Error;

use super::handle::{CalendarAuthStatus, Handle, shared_event_store};

impl Handle {
    pub fn reminders_authorization_status() -> CalendarAuthStatus {
        Self::status_for(EKEntityType::Reminder)
    }

    pub fn request_reminders_access() -> bool {
        let (tx, rx) = std::sync::mpsc::channel();
        let block = RcBlock::new(move |granted: Bool, _error: *mut NSError| {
            let _ = tx.send(granted.as_bool());
        });
        unsafe {
            let ptr = &*block as *const block2::Block<_> as *mut block2::Block<_>;
            shared_event_store().requestFullAccessToRemindersWithCompletion(ptr);
        }
        rx.recv_timeout(Duration::from_secs(60)).unwrap_or(false)
    }

    /// Adds a reminder to the default Reminders list.
    pub fn create_reminder(title: &str, notes: &str) -> Result<(), Error> {
        if Self::reminders_authorization_status() != CalendarAuthStatus::Authorized {
            return Err(Error::PermissionDenied("reminders".into()));
        }
        let event_store = shared_event_store();
        let reminder = unsafe { EKReminder::reminderWithEventStore(event_store) };
        let event_store = AssertUnwindSafe(event_store);
        let reminder = AssertUnwindSafe(&reminder);
        let result = objc2::exception::catch(|| unsafe {
            let list = event_store
                .defaultCalendarForNewReminders()
                .ok_or(Error::CalendarNotFound)?;
            reminder.setTitle(Some(&NSString::from_str(title)));
            if !notes.is_empty() {
                reminder.setNotes(Some(&NSString::from_str(notes)));
            }
            reminder.setCalendar(Some(&list));
            event_store
                .saveReminder_commit_error(&reminder, true)
                .map_err(|error| {
                    Error::ObjectiveCException(error.localizedDescription().to_string())
                })
        });
        result.map_err(|_| Error::XpcConnectionFailed)?
    }
}
