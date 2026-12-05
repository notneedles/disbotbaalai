use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::OnceLock,
    time::{Duration, Instant},
};

static OWNERS: OnceLock<Vec<u64>> = OnceLock::new();

/// Stand-in owner for unit tests, which never read `OWNER_IDS`.
#[cfg(test)]
pub const OWNER_ID: u64 = 100000000000000001;

/// Parse the comma-separated `OWNER_IDS` setting.
pub fn parse_owners(value: &str) -> Result<Vec<u64>> {
    let mut owners = Vec::new();
    for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let id = part.parse::<u64>().map_err(|_| {
            anyhow::anyhow!("OWNER_IDS must be Discord user IDs separated by commas.")
        })?;
        if !owners.contains(&id) {
            owners.push(id);
        }
    }
    ensure!(
        !owners.is_empty(),
        "Set at least one Discord user ID in OWNER_IDS."
    );
    Ok(owners)
}
/// Fix the owner allowlist for this process. It cannot be replaced afterwards.
pub fn set_owners(owners: &[u64]) -> Result<()> {
    ensure!(!owners.is_empty(), "Configure at least one owner.");
    ensure!(
        OWNERS.get_or_init(|| owners.to_vec()) == owners,
        "Owners are already configured for this process."
    );
    Ok(())
}
/// Nobody is an owner until `set_owners` runs.
pub fn owner_ids() -> &'static [u64] {
    #[cfg(test)]
    return OWNERS.get_or_init(|| vec![OWNER_ID]);
    #[cfg(not(test))]
    OWNERS.get().map_or(&[], Vec::as_slice)
}
pub fn is_owner_id(user: u64) -> bool {
    owner_ids().contains(&user)
}
pub(crate) fn is_owner_record(user: &str) -> bool {
    user.parse::<u64>().is_ok_and(is_owner_id)
}
/// SQLite JSON1 is already used by the job journal; bind strings to preserve snowflake precision.
pub(crate) fn owner_ids_json() -> String {
    serde_json::json!(owner_ids().iter().map(u64::to_string).collect::<Vec<_>>()).to_string()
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
        for owner in owner_ids() {
            assert!(actor(*owner).require_owner().is_ok());
        }
        assert!(actor(1).require_owner().is_err());
        assert!(set_owners(&[1]).is_err());
        assert!(!actor(1).is_owner());
    }
    #[test]
    fn owner_setting_accepts_only_discord_ids() {
        assert_eq!(parse_owners(" 12, 34,12 ").unwrap(), vec![12, 34]);
        for invalid in ["", " , ", "abc", "12;34", "-5"] {
            assert!(parse_owners(invalid).is_err(), "{invalid}");
        }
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
