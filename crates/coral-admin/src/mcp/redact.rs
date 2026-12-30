use serde_json::{Map, Value};

use crate::traffic::class::known_method;

/// Every field a tool result may contain. Anything else is dropped, so a field added to the
/// dashboard later stays private until someone puts it here. Leave out whatever identifies an API
/// key, a network or a device, and any text copied from a request.
const PUBLIC_FIELDS: &[&str] = &[
    // References to members, players and guilds
    "account",
    "account_id",
    "actor",
    "author",
    "by",
    "discord_id",
    "guild",
    "guild_id",
    "kind",
    "member_id",
    "player",
    "ref",
    "request_id",
    "requester",
    "service",
    "slug",
    "ts",
    "uuid",
    // Search
    "code",
    "exact",
    "failures",
    "hits",
    "lookup",
    "reason",
    "score",
    // Players
    "active",
    "also_primary_of",
    "at",
    "blacklist",
    "color",
    "count",
    "current",
    "dashed",
    "display_name",
    "displaced",
    "ended",
    "expires_at",
    "first",
    "first_seen",
    "hide_username",
    "history",
    "how",
    "id",
    "joined",
    "last",
    "last_14d",
    "last_24h",
    "last_seen",
    "linked_at",
    "locked",
    "locks",
    "minecraft_block",
    "month",
    "months",
    "name",
    "names",
    "owners",
    "primary_shared_with",
    "rank",
    "relation",
    "requesters_14d",
    "requests",
    "reviewed_by",
    "session_markers",
    "snapshots",
    "tag",
    "tag_type",
    "unlinked_at",
    // Members
    "accepted_tags",
    "access_level",
    "accurate_verdicts",
    "active_session",
    "activity",
    "bonus_verdicts",
    "can_tag",
    "can_vote",
    "created_at",
    "d14",
    "effective_level",
    "errors",
    "former_minecraft",
    "github_username",
    "h24",
    "incorrect_verdicts",
    "is_owner",
    "issued_at",
    "items",
    "join_date",
    "key_locked",
    "last_request_at",
    "license_status",
    "member",
    "mentions_24h",
    "minecraft",
    "rate_limited_caller",
    "rate_limited_upstream",
    "rejected_tags",
    "request_count",
    "revoked_at",
    "revoked_by",
    "standing",
    "starfish",
    "status",
    "strike_count",
    "strikes",
    "struck_by",
    "tag_reason",
    "tagging_disabled",
    "user_id",
    "vote_reason",
    // Traffic
    "background",
    "c2xx",
    "c401_invalid",
    "c408",
    "c413",
    "c429_caller",
    "c429_upstream",
    "c4xx",
    "c5xx",
    "caller",
    "callers",
    "capacity",
    "classes",
    "delta",
    "error_rate",
    "from",
    "generated_at",
    "history_from",
    "key_kind",
    "last_hour",
    "limit",
    "method",
    "p50",
    "p95",
    "p99",
    "prev",
    "range",
    "rate_limited",
    "remaining",
    "resets_in_s",
    "route",
    "rpm_now",
    "series",
    "spark",
    "step_s",
    "subjects",
    "t",
    "to",
    "totals",
    "upstream",
    "used",
    "window_s",
    // Status
    "agents",
    "anonymous",
    "calls",
    "discord",
    "endpoint",
    "endpoints",
    "failing",
    "failure_rate",
    "flagged",
    "hypixel",
    "label",
    "lag_s",
    "last_10m",
    "last_1h",
    "last_limited",
    "limited",
    "loud",
    "missing",
    "mojang",
    "mojang_upstream",
    "oversized",
    "part",
    "penalties",
    "previous",
    "refused",
    "rolled_to",
    "rows",
    "sampled_from",
    "scanned_all",
    "scope",
    "share",
    "stalled",
    "starfish_bearer",
    "total",
    "ttl_s",
    "uploads",
    "window",
    "windows",
    // Hypixel calls
    "allowance",
    "blocked_keys",
    "charges",
    "clients",
    "days",
    "kinds",
    "next_block_days",
    "peaks",
    "reasons",
    "refill_per_day",
    "spent",
    "today",
    "week",
    // The request log
    "body_subjects",
    "cause",
    "clamped_from",
    "latency_ms",
    "next_cursor",
    "outcome_status",
    "scanned_to",
];
/// How many keys, or a list of their owners. On a member it holds the keys themselves.
const KEYS: &str = "keys";
const LABELS: &str = "labels";
const CAUSES: &str = "causes";
const METHOD: &str = "method";
const SUBJECTS: &str = "subjects";
/// References that are a key, an IP, or a name exactly as someone sent it.
const PRIVATE_KINDS: [&str; 3] = ["ip", "key", "name"];

/// Cuts a dashboard answer down to what may leave for an AI provider, whatever the staff member
/// may see themselves.
pub fn keep_public(answer: &mut Value) {
    let labels = answer.get(LABELS).map(names).unwrap_or_default();
    keep_known_subjects(answer, &labels);
    keep_fields(answer);
    if let Some(answer) = answer.as_object_mut()
        && !labels.is_empty()
    {
        answer.insert(LABELS.into(), Value::Object(labels));
    }
}

fn keep_fields(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|name, value| {
                let counts = name == CAUSES && is_counts(value);
                // Callers can make up a method, so it can hold any text.
                if name == METHOD && !is_known_method(value) {
                    return false;
                }
                let keys = name == KEYS && is_count_or_list(value);
                (counts || keys || PUBLIC_FIELDS.contains(&name.as_str())) && !is_private(value)
            });
            fields
                .iter_mut()
                .filter(|(name, _)| *name != CAUSES)
                .for_each(|(_, value)| keep_fields(value));
        }
        Value::Array(items) => {
            items.retain(|item| !is_private(item));
            items.iter_mut().for_each(keep_fields);
        }
        _ => {}
    }
}

/// Labels are keyed by Discord id and player UUID instead of by field name.
fn names(labels: &Value) -> Map<String, Value> {
    ["discord", "minecraft"]
        .into_iter()
        .filter_map(|kind| {
            let names = labels[kind].as_object()?;
            let all_text = names.values().all(Value::is_string);
            (all_text && !names.is_empty()).then(|| (kind.into(), names.clone().into()))
        })
        .collect()
}

/// A key sent where a player belongs looks like a player UUID, so requests only name players that
/// have a known name.
fn keep_known_subjects(answer: &mut Value, labels: &Map<String, Value>) {
    let known = labels.get("minecraft");
    let rows = answer.get_mut("items").and_then(Value::as_array_mut);
    for row in rows.into_iter().flatten() {
        if let Some(subjects) = row.get_mut(SUBJECTS).and_then(Value::as_array_mut) {
            *subjects = subjects
                .iter()
                .filter_map(|subject| subject["player"].as_str())
                .filter(|player| known.is_some_and(|known| known.get(*player).is_some()))
                .map(|player| serde_json::json!({ "player": player }))
                .collect();
        }
    }
}

fn is_known_method(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|method| known_method(method).is_ok())
}

fn is_count_or_list(value: &Value) -> bool {
    let is_list = |items: &Vec<Value>| items.iter().all(Value::is_object);
    value.is_number() || value.as_array().is_some_and(is_list)
}

fn is_counts(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|counts| counts.values().all(Value::is_number))
}

/// A private reference, or a search hit pointing at one.
fn is_private(value: &Value) -> bool {
    [&value["kind"], &value["ref"]["kind"]]
        .iter()
        .filter_map(|kind| kind.as_str())
        .any(|kind| PRIVATE_KINDS.contains(&kind))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn kept(mut answer: Value) -> Value {
        keep_public(&mut answer);
        answer
    }

    #[test]
    fn members_keep_their_record_but_no_keys_networks_or_raw_rows() {
        let answer = json!({
            "account": { "kind": "account", "discord_id": "1" },
            "keys": { "personal": "secret", "developer": { "key": "secret" } },
            "member": { "id": 4, "row": { "api_key": "secret" }, "config": { "x": "secret" } },
            "activity": { "last_ip": { "kind": "ip", "ip": "secret" }, "mentions_24h": 2 },
            "minecraft": [{ "player": { "kind": "player", "uuid": "u" }, "relation": "alt" }],
            "labels": { "discord": { "1": "racon" }, "minecraft": {}, "pending": ["x"] },
        });
        assert_eq!(
            kept(answer),
            json!({
                "account": { "kind": "account", "discord_id": "1" },
                "member": { "id": 4 },
                "activity": { "mentions_24h": 2 },
                "minecraft": [{ "player": { "kind": "player", "uuid": "u" }, "relation": "alt" }],
                "labels": { "discord": { "1": "racon" } },
            })
        );
    }

    #[test]
    fn requests_lose_everything_the_caller_sent() {
        let answer = json!({
            "items": [{
                "route": "/v3/player",
                "path": "/v3/player?key=secret",
                "query": "key=secret",
                "error": "Player not found: secret",
                "user_agent": "secret",
                "country": "secret",
                "key_prefix": "secret",
                "requester": { "kind": "key", "prefix": "secret" },
                "actor": { "kind": "account", "discord_id": "2" },
                "subjects": [
                    { "player": "known", "name": "secret", "raw": "secret", "form": "x" },
                    { "player": "secret", "name": null, "raw": "secret", "form": "x" },
                ],
            }],
            "labels": { "discord": {}, "minecraft": { "known": "oJugg" } },
        });
        assert_eq!(
            kept(answer),
            json!({
                "items": [{
                    "route": "/v3/player",
                    "actor": { "kind": "account", "discord_id": "2" },
                    "subjects": [{ "player": "known" }],
                }],
                "labels": { "minecraft": { "known": "oJugg" } },
            })
        );
    }

    #[test]
    fn searches_and_status_lose_echoes_agents_and_messages() {
        let answer = json!({
            "interpretations": ["secret"],
            "hits": [
                { "ref": { "kind": "ip", "ip": "secret" }, "reason": "secret" },
                { "ref": { "kind": "name", "name": "secret" }, "reason": "secret" },
                { "ref": { "kind": "player", "uuid": "u" }, "reason": "current name" },
            ],
            "failures": [{ "lookup": "plugin", "code": "database", "message": "secret" }],
            "callers": { "rows": [{ "client": "secret", "requests": 3 }] },
            "networks": { "rows": [{ "top_ip": "secret" }] },
            "penalties": [{ "bucket": "secret", "ttl_s": 3 }],
            "causes": { "ok": 3 },
        });
        assert_eq!(
            kept(answer),
            json!({
                "hits": [{ "ref": { "kind": "player", "uuid": "u" }, "reason": "current name" }],
                "failures": [{ "lookup": "plugin", "code": "database" }],
                "callers": { "rows": [{ "requests": 3 }] },
                "penalties": [{ "ttl_s": 3 }],
                "causes": { "ok": 3 },
            })
        );
    }

    #[test]
    fn hypixel_usage_keeps_owners_and_counts_but_no_keys_or_agents() {
        let account = json!({ "kind": "account", "discord_id": "1", "member_id": 2 });
        let answer = json!({
            "kinds": [{
                "kind": "personal",
                "callers": [{ "account": account, "today": 3, "week": 9 }],
            }],
            "reasons": [{ "reason": "lookup", "today": 1, "week": 2, "keys": 1 }],
            "clients": [{
                "route": "/v3/player", "user_agent": "secret", "charges": 2, "keys": 1,
                "blocked_keys": 0,
            }],
            "keys": [{ "account": account, "spent": 4.5, "key": "secret" }],
        });
        assert_eq!(
            kept(answer),
            json!({
                "kinds": [{
                    "kind": "personal",
                    "callers": [{ "account": account, "today": 3, "week": 9 }],
                }],
                "reasons": [{ "reason": "lookup", "today": 1, "week": 2, "keys": 1 }],
                "clients": [{ "route": "/v3/player", "charges": 2, "keys": 1, "blocked_keys": 0 }],
                "keys": [{ "account": account, "spent": 4.5 }],
            })
        );
        for keys in [
            json!({ "personal": "secret" }),
            json!(["secret"]),
            json!("secret"),
        ] {
            assert_eq!(kept(json!({ "keys": keys })), json!({}));
        }
    }

    #[test]
    fn a_made_up_method_is_dropped() {
        let answer = json!({ "items": [
            { "method": "GET", "status": 200 },
            { "method": "1b2c3d4e-5f60-4a7b-8c9d-0e1f2a3b4c5d", "status": 404 },
        ] });
        assert_eq!(
            kept(answer),
            json!({ "items": [{ "method": "GET", "status": 200 }, { "status": 404 }] })
        );
    }

    #[test]
    fn a_field_nobody_listed_is_dropped() {
        assert_eq!(
            kept(json!({ "name": "x", "brand_new": "secret" })),
            json!({ "name": "x" })
        );
    }
}
