use std::net::IpAddr;

use reqlog::KeyKind;

/// Words in a user agent that name a load or attack tool. These rows are flagged.
pub const ATTACK_AGENT_WORDS: [&str; 8] = [
    "siege", "slow", "down", "flood", "stress", "attack", "bench", "test",
];

/// Generic HTTP tooling. Many honest apps send these, so they are listed but not flagged.
pub const TOOLING_AGENT_WORDS: [&str; 9] = [
    "curl",
    "python",
    "go-http",
    "node",
    "axios",
    "wget",
    "httpx",
    "aiohttp",
    "powershell",
];

fn suspicious_agent_words() -> impl Iterator<Item = &'static str> {
    TOOLING_AGENT_WORDS.into_iter().chain(ATTACK_AGENT_WORDS)
}

/// A caller above this share of all traffic stands out.
pub const LOUD_SHARE: f64 = 0.10;
/// A caller failing more often than this is likely probing or broken.
pub const FAILING_RATE: f64 = 0.5;
/// Fewer requests than this are too few to call a failure rate.
pub const FAILING_MIN_REQUESTS: i64 = 20;

/// Mirrors `INVALID_KEY_PREFIX` and `INVALID_KEYS_PER_WINDOW` in coral-api's auth module.
pub const INVALID_KEY_PREFIX: &str = "auth:invalid:";
pub const INVALID_KEYS_PER_WINDOW: i64 = 60;

const V6_NETWORK_SEGMENTS: usize = 4;

/// A case-insensitive Postgres regex (for `~*`) matching any suspicious word.
pub fn agent_pattern() -> String {
    suspicious_agent_words().collect::<Vec<_>>().join("|")
}

/// A case-insensitive Postgres regex (for `~*`) matching only attack words.
pub fn attack_pattern() -> String {
    ATTACK_AGENT_WORDS.join("|")
}

pub fn suspicious_words(agent: &str) -> Vec<&'static str> {
    let agent = agent.to_ascii_lowercase();
    suspicious_agent_words()
        .filter(|word| agent.contains(word))
        .collect()
}

pub fn is_attack_agent(agent: &str) -> bool {
    let agent = agent.to_ascii_lowercase();
    ATTACK_AGENT_WORDS.iter().any(|word| agent.contains(word))
}

pub fn share(part: i64, total: i64) -> f64 {
    match total {
        1.. => part as f64 / total as f64,
        _ => 0.0,
    }
}

/// Bots make much of the traffic by design, so only outside callers count as loud.
pub fn is_loud(requests: i64, total: i64, key_kind: Option<KeyKind>) -> bool {
    key_kind != Some(KeyKind::Internal) && share(requests, total) > LOUD_SHARE
}

pub fn is_failing(requests: i64, failures: i64) -> bool {
    requests >= FAILING_MIN_REQUESTS && share(failures, requests) > FAILING_RATE
}

/// The invalid-key bucket of one address, the same as `limit_key` in coral-api's reqlog:
/// IPv6 addresses share their /64, IPv4 (and IPv4-mapped) addresses stand alone.
pub fn limit_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let segments = v6.segments();
                let network: Vec<String> = segments[..V6_NETWORK_SEGMENTS]
                    .iter()
                    .map(|segment| format!("{segment:x}"))
                    .collect();
                format!("{}::/64", network.join(":"))
            }
        },
        IpAddr::V4(v4) => v4.to_string(),
    }
}

/// The bucket of a network as Postgres groups it, like `2001:db8::/64` or `203.0.113.9`.
pub fn network_limit_key(network: &str) -> Option<String> {
    let host = network.split('/').next()?;
    host.parse::<IpAddr>().ok().map(limit_key)
}

pub fn is_throttled(invalid_keys: i64) -> bool {
    invalid_keys >= INVALID_KEYS_PER_WINDOW
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedWindow {
    pub index: i64,
    pub resets_in_s: i64,
}

/// The fixed counting window holding `now`, as `unix seconds / length`.
pub fn fixed_window(now_secs: i64, length_secs: i64) -> FixedWindow {
    let index = now_secs.div_euclid(length_secs);
    FixedWindow {
        index,
        resets_in_s: (index + 1) * length_secs - now_secs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooling_and_attack_words_are_suspicious_in_any_case() {
        for (agent, words) in [
            ("urchin-siege/1.0", vec!["siege"]),
            ("urchin-slowdown/1.0", vec!["slow", "down"]),
            ("urchin-down-hold/1.0", vec!["down"]),
            ("budget-test", vec!["test"]),
            ("curl/8.5.0", vec!["curl"]),
            ("node", vec!["node"]),
            ("Python-urllib/3.12", vec!["python"]),
            ("Go-http-client/2.0", vec!["go-http"]),
        ] {
            assert_eq!(suspicious_words(agent), words, "{agent}");
        }
        assert!(suspicious_words("Starfish/2.4.1 (Minecraft 1.8.9)").is_empty());
        assert!(is_attack_agent("urchin-siege/1.0"));
        assert!(is_attack_agent("budget-TEST"));
        assert!(!is_attack_agent("node"));
        assert!(!is_attack_agent("axios/1.20.0"));
        assert!(!is_attack_agent("Python/3.11 aiohttp/3.14.5"));
        assert!(suspicious_words("coral-bot/1.0").is_empty());
    }

    #[test]
    fn the_sql_pattern_lists_every_word() {
        let pattern = agent_pattern();
        for word in suspicious_agent_words() {
            assert!(pattern.split('|').any(|listed| listed == word), "{word}");
        }
        assert!(!pattern.contains(['(', '[', '.', '*']));
    }

    #[test]
    fn loud_callers_pass_a_tenth_of_traffic_unless_they_are_our_bots() {
        assert!(!is_loud(10, 100, Some(KeyKind::Personal)));
        assert!(is_loud(11, 100, Some(KeyKind::Personal)));
        assert!(is_loud(11, 100, None));
        assert!(!is_loud(90, 100, Some(KeyKind::Internal)));
        assert!(!is_loud(5, 0, Some(KeyKind::None)));
    }

    #[test]
    fn failing_needs_more_than_half_failed_and_enough_requests() {
        assert!(is_failing(100, 51));
        assert!(!is_failing(100, 50));
        assert!(!is_failing(
            FAILING_MIN_REQUESTS - 1,
            FAILING_MIN_REQUESTS - 1
        ));
        assert!(is_failing(FAILING_MIN_REQUESTS, FAILING_MIN_REQUESTS));
    }

    #[test]
    fn ipv6_shares_its_64_and_ipv4_stands_alone() {
        let ip = |raw: &str| raw.parse::<IpAddr>().unwrap();
        assert_eq!(limit_key(ip("2001:db8:0:1:aaaa::1")), "2001:db8:0:1::/64");
        assert_eq!(
            limit_key(ip("2001:db8:0:1:ffff::2")),
            limit_key(ip("2001:db8:0:1::9"))
        );
        assert_ne!(
            limit_key(ip("2001:db8:0:1::1")),
            limit_key(ip("2001:db8:0:2::1"))
        );
        assert_eq!(limit_key(ip("203.0.113.9")), "203.0.113.9");
        assert_eq!(limit_key(ip("::ffff:203.0.113.9")), "203.0.113.9");
    }

    #[test]
    fn grouped_networks_map_to_the_limiter_bucket() {
        assert_eq!(
            network_limit_key("2001:db8::/64").as_deref(),
            Some("2001:db8:0:0::/64")
        );
        assert_eq!(
            network_limit_key("203.0.113.9").as_deref(),
            Some("203.0.113.9")
        );
        assert_eq!(
            network_limit_key("::ffff:203.0.113.9").as_deref(),
            Some("203.0.113.9")
        );
        assert_eq!(network_limit_key("not an ip"), None);
    }

    #[test]
    fn throttling_starts_at_the_invalid_key_limit() {
        assert!(!is_throttled(INVALID_KEYS_PER_WINDOW - 1));
        assert!(is_throttled(INVALID_KEYS_PER_WINDOW));
    }

    #[test]
    fn fixed_windows_count_down_to_the_next_boundary() {
        assert_eq!(
            fixed_window(6_000, 600),
            FixedWindow {
                index: 10,
                resets_in_s: 600
            }
        );
        assert_eq!(
            fixed_window(6_599, 600),
            FixedWindow {
                index: 10,
                resets_in_s: 1
            }
        );
        assert_eq!(fixed_window(6_600, 600).index, 11);
    }
}
