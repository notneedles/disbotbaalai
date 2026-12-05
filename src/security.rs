use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

/// The bot's owner, also used for historical records and the background repair poller.
pub const OWNER_ID: u64 = 259970753938587648;
pub const OWNER_IDS: [u64; 1] = [OWNER_ID];
pub fn is_owner_id(user: u64) -> bool {
    OWNER_IDS.contains(&user)
}
pub(crate) fn is_owner_record(user: &str) -> bool {
    user.parse::<u64>().is_ok_and(is_owner_id)
}
/// SQLite JSON1 is already used by the job journal; bind strings to preserve snowflake precision.
pub(crate) fn owner_ids_json() -> String {
    serde_json::json!(OWNER_IDS.map(|id| id.to_string())).to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Actor {
    pub user: u64,
    pub channel: u64,
    pub guild: Option<u64>,
}

impl Actor {
    pub fn is_owner(self) -> bool {
        is_owner_id(self.user)
    }
    pub fn require_owner(self) -> Result<()> {
        ensure!(
            self.is_owner(),
            "Only the bot owner can perform this action."
        );
        Ok(())
    }
}

#[derive(Default)]
pub struct RateLimit {
    requests: HashMap<u64, VecDeque<Instant>>,
}
impl RateLimit {
    pub fn check(&mut self, user: u64, now: Instant) -> Result<()> {
        self.requests.retain(|_, times| {
            times
                .back()
                .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(60))
        });
        let times = self.requests.entry(user).or_default();
        while times
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            times.pop_front();
        }
        ensure!(
            times.len() < 10,
            "Rate limit reached. Try again in a minute."
        );
        times.push_back(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn actor(user: u64) -> Actor {
        Actor {
            user,
            channel: 1,
            guild: Some(2),
        }
    }
    #[test]
    fn management_requires_a_listed_owner() {
        for owner in OWNER_IDS {
            assert!(actor(owner).require_owner().is_ok());
        }
        assert!(actor(1).require_owner().is_err());
    }
    #[test]
    fn limits_are_per_user_and_reset() {
        let mut rate = RateLimit::default();
        let now = Instant::now();
        for _ in 0..10 {
            rate.check(1, now).unwrap();
        }
        assert!(rate.check(1, now).is_err());
        rate.check(2, now).unwrap();
        rate.check(1, now + Duration::from_secs(60)).unwrap();
    }
}
