use std::{collections::VecDeque, sync::Arc};

use url::Url;

use crate::{Result, ServiceError};

#[derive(Clone, Debug)]
pub enum DeepLink {
    OnboardingComplete,
}

fn invalid() -> ServiceError {
    ServiceError::Failed("Invalid or unsupported deep link".into())
}

impl DeepLink {
    pub fn parse(raw: &str) -> Result<Self> {
        let raw = raw.trim_matches(|c: char| c.is_ascii_whitespace());
        if raw.len() > 512 {
            return Err(invalid());
        }
        let url = Url::parse(raw).map_err(|_| invalid())?;
        let path = format!(
            "{}/{}",
            url.host_str().unwrap_or(""),
            url.path().trim_start_matches('/')
        );
        match path.as_str() {
            "onboarding-demo/complete" => Ok(Self::OnboardingComplete),
            _ => Err(invalid()),
        }
    }
}

/// Callbacks stay queued until the domain handler acknowledges them.
#[derive(Default)]
pub struct DeepLinkInbox {
    pending: VecDeque<(u64, Arc<DeepLink>)>,
    next_id: u64,
}

impl DeepLinkInbox {
    pub fn push(&mut self, raw: &str) -> Result<u64> {
        if self.pending.len() == 64 {
            return Err(ServiceError::Busy);
        }
        let link = DeepLink::parse(raw)?;
        self.next_id = self.next_id.checked_add(1).ok_or(ServiceError::Busy)?;
        self.pending.push_back((self.next_id, Arc::new(link)));
        Ok(self.next_id)
    }

    pub fn acknowledge(&mut self, id: u64) -> bool {
        let Some(index) = self.pending.iter().position(|(pending, _)| *pending == id) else {
            return false;
        };
        self.pending.remove(index);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "takeaway://onboarding-demo/complete";

    #[test]
    fn only_known_routes_parse() {
        assert!(DeepLink::parse(LINK).is_ok());
        assert!(DeepLink::parse("takeaway://unknown/route").is_err());
        assert!(DeepLink::parse(&format!("{LINK}?{}", "x=1&".repeat(200))).is_err());
    }

    #[test]
    fn links_stay_queued_until_acknowledged() {
        let mut inbox = DeepLinkInbox::default();
        let first = inbox.push(LINK).unwrap();
        assert!(inbox.acknowledge(first));
        assert!(!inbox.acknowledge(first));
        for _ in 0..64 {
            inbox.push(LINK).unwrap();
        }
        assert!(matches!(inbox.push(LINK), Err(ServiceError::Busy)));
    }
}
