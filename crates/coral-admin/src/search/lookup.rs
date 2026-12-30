use std::net::IpAddr;

use uuid::Uuid;

use super::input::Kind;
use crate::permissions::Permission;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Exact,
    Prefix,
    Contains,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Account(i64),
    BotLookups(i64),
    MemberNumber(i64),
    StarfishNumber(i64),
    Player { uuid: Uuid, dashed: bool },
    PlayerRequests(Uuid),
    Request(Uuid),
    ApiKey(Uuid),
    Guild(String),
    KeyPrefix(String),
    Ip(IpAddr),
    NameHolders { name: String, history: bool },
    NamedRequests(String),
    DiscordName(String, Reach),
    Plugin(String, Reach),
    GuildName(String, Reach),
}

impl Lookup {
    /// Traffic, key prefixes, IPs and Starfish stay with the owner, so other staff never probe
    /// them. A full key is already a secret its holder has, so admins may look up its owner.
    pub fn permission(&self) -> Permission {
        match self {
            Self::Account(_)
            | Self::MemberNumber(_)
            | Self::DiscordName(..)
            | Self::NameHolders { .. } => Permission::MembersRead,
            Self::Player { .. } | Self::Guild(_) | Self::GuildName(..) => Permission::PlayersRead,
            Self::BotLookups(_)
            | Self::PlayerRequests(_)
            | Self::Request(_)
            | Self::Ip(_)
            | Self::NamedRequests(_) => Permission::Traffic,
            Self::ApiKey(_) => Permission::KeysLookup,
            Self::KeyPrefix(_) => Permission::KeysManage,
            Self::StarfishNumber(_) | Self::Plugin(..) => Permission::Starfish,
        }
    }

    /// Lookups whose question or answer can hold an API key, an IP or a logged request.
    pub fn is_private(&self) -> bool {
        matches!(
            self,
            Self::ApiKey(_)
                | Self::KeyPrefix(_)
                | Self::Ip(_)
                | Self::Request(_)
                | Self::PlayerRequests(_)
                | Self::NamedRequests(_)
        )
    }

    pub fn kinds(&self) -> &'static [Kind] {
        match self {
            Self::Account(_)
            | Self::BotLookups(_)
            | Self::MemberNumber(_)
            | Self::StarfishNumber(_) => &[Kind::Account],
            Self::DiscordName(..) => &[Kind::Account],
            Self::Player { .. } | Self::PlayerRequests(_) | Self::NameHolders { .. } => {
                &[Kind::Player]
            }
            Self::Request(_) => &[Kind::Request],
            Self::ApiKey(_) | Self::KeyPrefix(_) => &[Kind::Key],
            Self::Guild(_) | Self::GuildName(..) => &[Kind::Guild],
            Self::Ip(_) => &[Kind::Ip],
            Self::NamedRequests(_) => &[Kind::Name],
            Self::Plugin(..) => &[Kind::Plugin],
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Account(_) => "account by Discord id",
            Self::BotLookups(_) => "bot lookups by Discord id",
            Self::MemberNumber(_) => "account by member number",
            Self::StarfishNumber(_) => "account by Starfish user number",
            Self::Player { .. } => "player by UUID",
            Self::PlayerRequests(_) => "requests naming the UUID",
            Self::Request(_) => "request by id",
            Self::ApiKey(_) => "API key",
            Self::Guild(_) => "guild by id",
            Self::KeyPrefix(_) => "key prefix",
            Self::Ip(_) => "IP address",
            Self::NameHolders { .. } => "players holding the name",
            Self::NamedRequests(_) => "requests naming the name",
            Self::DiscordName(..) => "Discord username",
            Self::Plugin(..) => "plugin",
            Self::GuildName(..) => "guild by name",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::input::Input;

    #[test]
    fn apps_never_look_up_a_pasted_key_ip_or_request() {
        for q in [
            "1b2c3d4e-5f60-4a7b-8c9d-0e1f2a3b4c5d",
            "1b2c3d4e5f604a7b8c9d0e1f2a3b4c5d",
            "1b2c3d4e",
            "203.0.113.9",
            "oJugg",
        ] {
            let open: Vec<Lookup> = Input::parse(q)
                .lookups()
                .into_iter()
                .filter(|lookup| !lookup.is_private())
                .collect();
            let private = open.iter().any(|lookup| {
                lookup
                    .kinds()
                    .iter()
                    .any(|kind| matches!(kind, Kind::Key | Kind::Ip | Kind::Request | Kind::Name))
            });
            assert!(!private, "{q}: {open:?}");
        }
    }
}
