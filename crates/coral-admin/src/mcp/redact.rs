use serde_json::Value;

/// Fields that identify a key, a network or a device, or that can carry one in free text.
/// `row` and `config` are raw database values.
const PRIVATE_FIELDS: [&str; 22] = [
    "api_key",
    "body",
    "config",
    "country",
    "headers",
    "ip",
    "ip_count",
    "key",
    "key_prefix",
    "keys",
    "last_ip",
    "network",
    "networks",
    "path",
    "personal",
    "prefix",
    "query",
    "row",
    "top_agent",
    "top_ip",
    "user_agent",
    "developer",
];
const PRIVATE_KINDS: [&str; 2] = ["ip", "key"];

/// Removes API keys and network details at any depth, whatever the staff member may see in the
/// dashboard: results go to an AI provider.
pub fn redact(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|name, value| {
                !PRIVATE_FIELDS.contains(&name.as_str()) && !is_private(value)
            });
            fields.values_mut().for_each(redact);
        }
        Value::Array(items) => {
            items.retain(|item| !is_private(item));
            items.iter_mut().for_each(redact);
        }
        _ => {}
    }
}

/// References to an IP or a key, and search hits pointing at one.
fn is_private(value: &Value) -> bool {
    let kind = |value: &Value| {
        value["kind"]
            .as_str()
            .is_some_and(|kind| PRIVATE_KINDS.contains(&kind))
    };
    kind(value) || kind(&value["ref"])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn keys_and_networks_are_removed_at_any_depth() {
        let mut value = json!({
            "account": { "kind": "account", "discord_id": "1" },
            "keys": { "personal": "secret", "developer": { "key": "secret" } },
            "member": { "id": 4, "row": { "api_key": "secret" }, "config": { "x": "secret" } },
            "activity": { "last_ip": { "kind": "ip", "ip": "secret" }, "mentions_24h": 2 },
            "items": [{
                "route": "/v3/player",
                "path": "/v3/player?key=secret",
                "query": "key=secret",
                "requester": { "kind": "key", "prefix": "secret" },
                "actor": { "kind": "account", "discord_id": "2" },
                "user_agent": "secret",
            }],
            "hits": [
                { "ref": { "kind": "ip", "ip": "secret" }, "reason": "secret" },
                { "ref": { "kind": "player", "uuid": "u" }, "reason": "current name" },
            ],
        });
        redact(&mut value);
        assert_eq!(
            value,
            json!({
                "account": { "kind": "account", "discord_id": "1" },
                "member": { "id": 4 },
                "activity": { "mentions_24h": 2 },
                "items": [{
                    "route": "/v3/player",
                    "actor": { "kind": "account", "discord_id": "2" },
                }],
                "hits": [{ "ref": { "kind": "player", "uuid": "u" }, "reason": "current name" }],
            })
        );
    }
}
