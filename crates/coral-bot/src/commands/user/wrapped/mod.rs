pub mod bedwars;
pub mod cards;
pub mod stats;

use chrono::{DateTime, Utc};

use crate::framework::AccessRank;

pub const ID_PREFIX: &str = "wr:";
pub const YEAR: i32 = 2026;

const STAFF_ONLY: bool = true;
const OPENS_AT: &str = "2026-12-01T05:00:00Z";
const CLOSES_AT: &str = "2027-01-08T05:00:00Z";

pub const NOT_MEMBER: &str =
    "Wrapped is only available to members of the Urchin Discord: discord.gg/urchin";
pub const CLOSED: &str = "Wrapped isn't available right now.";

pub fn gate(now: DateTime<Utc>, rank: AccessRank, in_home_guild: bool) -> Result<(), &'static str> {
    if !in_home_guild {
        return Err(NOT_MEMBER);
    }
    let parse = |s: &str| s.parse::<DateTime<Utc>>().expect("valid window constant");
    if now < parse(OPENS_AT) || now >= parse(CLOSES_AT) {
        return Err(CLOSED);
    }
    if STAFF_ONLY && rank < AccessRank::Helper {
        return Err(CLOSED);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Nav,
    Acct,
    Sum,
}

impl Action {
    fn key(self) -> &'static str {
        match self {
            Self::Nav => "nav",
            Self::Acct => "acct",
            Self::Sum => "sum",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        [Self::Nav, Self::Acct, Self::Sum]
            .into_iter()
            .find(|action| action.key() == key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewId {
    pub action: Action,
    pub viewer: u64,
    pub target: u64,
    pub slide: usize,
    pub account: usize,
}

impl ViewId {
    pub fn encode(&self) -> String {
        format!(
            "{ID_PREFIX}{}:{}:{}:{}:{}",
            self.action.key(),
            self.viewer,
            self.target,
            self.slide,
            self.account
        )
    }

    pub fn decode(id: &str) -> Option<Self> {
        let mut parts = id.strip_prefix(ID_PREFIX)?.split(':');
        let view = Self {
            action: Action::from_key(parts.next()?)?,
            viewer: parts.next()?.parse().ok()?,
            target: parts.next()?.parse().ok()?,
            slide: parts.next()?.parse().ok()?,
            account: parts.next()?.parse().ok()?,
        };
        parts.next().is_none().then_some(view)
    }
}

pub fn owned_by(view: &ViewId, clicker: u64) -> bool {
    view.viewer == clicker
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};

    use super::*;
    use crate::framework::AccessRank;

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn gate_rules() {
        let open = at("2026-12-06T12:00:00Z");
        assert_eq!(gate(open, AccessRank::Helper, true), Ok(()));
        assert_eq!(
            gate(open, AccessRank::Default, true),
            Err("Wrapped isn't available right now.")
        );
        assert_eq!(
            gate(open, AccessRank::Helper, false),
            Err("Wrapped is only available to members of the Urchin Discord: discord.gg/urchin")
        );
        assert!(gate(at("2027-01-08T05:00:00Z"), AccessRank::Owner, true).is_err());
        assert!(gate(at("2027-01-08T04:59:59Z"), AccessRank::Owner, true).is_ok());
        assert!(gate(at("2026-11-30T12:00:00Z"), AccessRank::Owner, true).is_err());
        assert!(gate(at("2026-12-01T05:00:00Z"), AccessRank::Owner, true).is_ok());
    }

    #[test]
    fn custom_id_round_trips_and_rejects_other_viewer() {
        for action in [Action::Nav, Action::Acct, Action::Sum] {
            let view = ViewId {
                action,
                viewer: 111,
                target: 222,
                slide: 4,
                account: 1,
            };
            assert!(view.encode().starts_with(ID_PREFIX));
            assert!(view.encode().len() <= 100);
            assert_eq!(ViewId::decode(&view.encode()), Some(view));
            assert!(owned_by(&view, 111));
            assert!(!owned_by(&view, 222));
        }
        assert_eq!(ViewId::decode("wr:nav:x:1:2:3"), None);
        assert_eq!(ViewId::decode("lb:board:taggers"), None);
    }
}
