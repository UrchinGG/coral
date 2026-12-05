use crate::Error;

const REPLAY_NOT_FOUND: [&str; 2] = [
    "couldn't find a replay by that uuid",
    "couldnt find a replay by that uuid",
];
const NO_PERMISSION: [&str; 6] = [
    "you don't have permission to view that replay",
    "you don't have permission to view this replay",
    "you dont have permission to view that replay",
    "you dont have permission to view this replay",
    "you do not have permission to view that replay",
    "you do not have permission to view this replay",
];
const KICKED_TO_LOBBY: &str = "a kick occurred in your connection";
const BANNED: [&str; 2] = ["banned", "has been blocked"];
const CLIENT_ERRORS: std::ops::Range<u16> = 400..500;
const LOGGED_IN_ELSEWHERE: &str = "logged in from another location";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Permanent,
    Rank,
    Account,
    Transient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureCode {
    InvalidReplay,
    ReplayRankTooLow,
    AccountBanned,
    AccountInUse,
    SignInNeeded,
    KickedToLobby,
    Kicked,
    ConnectionEnded,
    ReplayOpenTimeout,
    PlaybackNotStarted,
    PlaybackStalled,
    GotoFailed,
    RecordingTimeout,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct Failure {
    pub code: FailureCode,
    pub message: String,
}

impl Failure {
    pub fn new(code: FailureCode, message: impl Into<String>) -> Self {
        Failure {
            code,
            message: message.into(),
        }
    }

    pub fn from_chat(line: &str) -> Option<Failure> {
        let line = line.trim().to_lowercase();
        let starts_with_any =
            |openings: &[&str]| openings.iter().any(|open| line.starts_with(open));
        if starts_with_any(&REPLAY_NOT_FOUND) {
            return Some(Failure::new(
                FailureCode::InvalidReplay,
                "Replay was not found on Hypixel.",
            ));
        }
        if starts_with_any(&NO_PERMISSION) {
            return Some(Failure::new(
                FailureCode::ReplayRankTooLow,
                "This account's Hypixel rank can't view this replay.",
            ));
        }
        line.starts_with(KICKED_TO_LOBBY).then(|| {
            Failure::new(
                FailureCode::KickedToLobby,
                "Hypixel kicked the recorder out of the replay into the lobby.",
            )
        })
    }

    pub fn from_kick(reason: &str) -> Failure {
        let lowered = reason.to_lowercase();
        if BANNED.iter().any(|sign| lowered.contains(sign)) {
            Failure::new(
                FailureCode::AccountBanned,
                format!("Hypixel has banned or blocked this account: {reason}"),
            )
        } else if lowered.contains(LOGGED_IN_ELSEWHERE) {
            Failure::new(
                FailureCode::AccountInUse,
                format!("Someone else logged in with this account: {reason}"),
            )
        } else {
            Failure::new(
                FailureCode::Kicked,
                format!("Hypixel disconnected the recorder: {reason}"),
            )
        }
    }

    pub fn ends_connection(&self) -> bool {
        matches!(
            self.code,
            FailureCode::AccountBanned
                | FailureCode::AccountInUse
                | FailureCode::Kicked
                | FailureCode::ConnectionEnded
        )
    }

    pub fn kind(&self) -> FailureKind {
        match self.code {
            FailureCode::InvalidReplay => FailureKind::Permanent,
            FailureCode::ReplayRankTooLow => FailureKind::Rank,
            FailureCode::AccountBanned | FailureCode::AccountInUse | FailureCode::SignInNeeded => {
                FailureKind::Account
            }
            _ => FailureKind::Transient,
        }
    }

    fn sign_in_needed(error: &Error) -> Failure {
        Failure::new(
            FailureCode::SignInNeeded,
            format!("This account needs a new Microsoft sign-in: {error}"),
        )
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match &error {
            Error::Kicked(reason) | Error::LoginRefused(reason) => Failure::from_kick(reason),
            Error::SignInExpired => Failure::sign_in_needed(&error),
            Error::SignIn { status, .. } if CLIENT_ERRORS.contains(status) => {
                Failure::sign_in_needed(&error)
            }
            other => Failure::new(
                FailureCode::ConnectionEnded,
                format!("The Minecraft connection ended during recording: {other}"),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hypixel_lines_map_to_the_reaction_they_need() {
        let kind = |line| Failure::from_chat(line).map(|failure| failure.kind());
        assert_eq!(
            kind("Couldn't find a replay by that UUID!"),
            Some(FailureKind::Permanent)
        );
        assert_eq!(
            kind("You do not have permission to view this replay!"),
            Some(FailureKind::Rank)
        );
        assert_eq!(
            kind("A kick occurred in your connection, so you were put in the lobby!"),
            Some(FailureKind::Transient)
        );
        assert_eq!(
            kind("[MVP+] Steve: couldn't find a replay by that uuid"),
            None
        );
    }

    #[test]
    fn kicks_tell_bans_from_logins_elsewhere() {
        let code = |reason| Failure::from_kick(reason).code;
        assert_eq!(
            code("You are temporarily banned for 29d"),
            FailureCode::AccountBanned
        );
        assert_eq!(
            code("You logged in from another location!"),
            FailureCode::AccountInUse
        );
        assert_eq!(
            code("Your account has been blocked. Reason: Suspicious activity"),
            FailureCode::AccountBanned
        );
        assert_eq!(code("Server closed"), FailureCode::Kicked);
    }
}
