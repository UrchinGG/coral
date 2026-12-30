use redis::aio::ConnectionManager;

pub const MOJANG_UPSTREAM_PREFIX: &str = "mj:upstream:";
pub const MOJANG_BUDGET_REFUSED_PREFIX: &str = "mj:budget:refused:";
pub const MOJANG_CALL_TTL_SECS: i64 = 2 * 3600;
pub const MOJANG_LAST_LIMITED_TTL_SECS: u64 = 7 * 86_400;

const LAST_LIMITED: &str = "last_limited";
const SECS_PER_MINUTE: i64 = 60;

/// The Mojang API a call went to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MojangEndpoint {
    /// api.mojang.com name to UUID lookups.
    Names,
    /// sessionserver profile and skin lookups.
    Profile,
    /// sessionserver hasJoined checks.
    Session,
    Fallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MojangOutcome {
    Ok,
    Missing,
    Limited,
    Error,
}

impl MojangEndpoint {
    pub const ALL: [Self; 4] = [Self::Names, Self::Profile, Self::Session, Self::Fallback];

    pub fn label(self) -> &'static str {
        match self {
            Self::Names => "names",
            Self::Profile => "profile",
            Self::Session => "session",
            Self::Fallback => "fallback",
        }
    }
}

impl MojangOutcome {
    pub const ALL: [Self; 4] = [Self::Ok, Self::Missing, Self::Limited, Self::Error];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Missing => "missing",
            Self::Limited => "limited",
            Self::Error => "error",
        }
    }

    pub fn from_status(status: u16) -> Self {
        match status {
            204 | 404 => Self::Missing,
            429 => Self::Limited,
            200..=299 => Self::Ok,
            _ => Self::Error,
        }
    }

    pub fn of(sent: &reqwest::Result<reqwest::Response>) -> Self {
        match sent {
            Ok(response) => Self::from_status(response.status().as_u16()),
            Err(_) => Self::Error,
        }
    }
}

pub fn unix_minute(unix_secs: i64) -> i64 {
    unix_secs.div_euclid(SECS_PER_MINUTE)
}

pub fn mojang_call_key(endpoint: MojangEndpoint, outcome: MojangOutcome, minute: i64) -> String {
    format!(
        "{MOJANG_UPSTREAM_PREFIX}{}:{}:{minute}",
        endpoint.label(),
        outcome.label()
    )
}

pub fn mojang_last_limited_key(endpoint: MojangEndpoint) -> String {
    format!(
        "{MOJANG_UPSTREAM_PREFIX}{}:{LAST_LIMITED}",
        endpoint.label()
    )
}

pub fn mojang_refused_key(minute: i64) -> String {
    format!("{MOJANG_BUDGET_REFUSED_PREFIX}{minute}")
}

/// Counts one real call in the background, so a slow or failing Redis never holds up the caller.
pub(crate) fn record_call(
    redis: &ConnectionManager,
    endpoint: MojangEndpoint,
    outcome: MojangOutcome,
    unix_secs: i64,
) {
    let mut pipe = redis::pipe();
    let key = mojang_call_key(endpoint, outcome, unix_minute(unix_secs));
    pipe.incr(&key, 1)
        .ignore()
        .expire(&key, MOJANG_CALL_TTL_SECS)
        .ignore();
    if outcome == MojangOutcome::Limited {
        pipe.set_ex(
            mojang_last_limited_key(endpoint),
            unix_secs,
            MOJANG_LAST_LIMITED_TTL_SECS,
        )
        .ignore();
    }
    send(redis, pipe);
}

pub(crate) fn record_refusal(redis: &ConnectionManager, unix_secs: i64) {
    let mut pipe = redis::pipe();
    let key = mojang_refused_key(unix_minute(unix_secs));
    pipe.incr(&key, 1)
        .ignore()
        .expire(&key, MOJANG_CALL_TTL_SECS)
        .ignore();
    send(redis, pipe);
}

fn send(redis: &ConnectionManager, pipe: redis::Pipeline) {
    let mut redis = redis.clone();
    tokio::spawn(async move {
        let _: Result<(), _> = pipe.query_async(&mut redis).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_name_the_endpoint_outcome_and_minute() {
        assert_eq!(
            mojang_call_key(MojangEndpoint::Names, MojangOutcome::Limited, 29_000_000),
            "mj:upstream:names:limited:29000000"
        );
        assert_eq!(
            mojang_last_limited_key(MojangEndpoint::Session),
            "mj:upstream:session:last_limited"
        );
        assert_eq!(mojang_refused_key(7), "mj:budget:refused:7");
    }

    #[test]
    fn statuses_map_to_outcomes() {
        assert_eq!(MojangOutcome::from_status(200), MojangOutcome::Ok);
        assert_eq!(MojangOutcome::from_status(204), MojangOutcome::Missing);
        assert_eq!(MojangOutcome::from_status(404), MojangOutcome::Missing);
        assert_eq!(MojangOutcome::from_status(429), MojangOutcome::Limited);
        assert_eq!(MojangOutcome::from_status(400), MojangOutcome::Error);
        assert_eq!(MojangOutcome::from_status(503), MojangOutcome::Error);
    }

    #[test]
    fn minutes_count_from_the_unix_epoch() {
        assert_eq!(unix_minute(119), 1);
        assert_eq!(unix_minute(120), 2);
    }
}
