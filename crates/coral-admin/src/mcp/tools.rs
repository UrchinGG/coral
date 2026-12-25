use std::sync::Arc;

use axum::http::Method;
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Value, json};

use crate::permissions::Permission;

/// A dashboard endpoint offered to apps. Only reads belong here.
pub struct ToolSpec {
    pub name: &'static str,
    description: &'static str,
    /// The lowest rank that can use any part of the tool; the endpoint makes the final check.
    pub needs: Permission,
    fields: fn() -> Value,
    required: &'static [&'static str],
    call: fn(JsonObject) -> Call,
}

#[derive(Debug, PartialEq)]
pub struct Call {
    pub method: Method,
    pub path: String,
    pub body: Option<Value>,
}

const MAX_ROWS: u64 = 100;
const DEFAULT_ROWS: u64 = 25;

pub const TOOLS: [ToolSpec; 6] = [
    ToolSpec {
        name: "search",
        description: "Find members, Minecraft players and guilds by name, Discord ID or UUID. \
                      Start here: other tools need the ids this returns.",
        needs: Permission::Staff,
        fields: || {
            json!({
                "q": { "type": "string", "description": "Name, Discord ID or UUID" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
            })
        },
        required: &["q"],
        call: |arguments| Call::post("/search", Value::Object(arguments)),
    },
    ToolSpec {
        name: "get_player",
        description: "A Minecraft player's names, owners, guild and blacklist tags, or their \
                      full tag and lock history.",
        needs: Permission::PlayersRead,
        fields: || {
            json!({
                "uuid": { "type": "string" },
                "view": {
                    "type": "string",
                    "enum": ["profile", "tags"],
                    "description": "Defaults to profile; tags is the full history",
                },
            })
        },
        required: &["uuid"],
        call: |arguments| {
            let player = format!("/players/{}", segment(&arguments, "uuid"));
            match arguments.get("view").and_then(Value::as_str) {
                Some("tags") => Call::get(format!("{player}/tags")),
                _ => Call::get(player),
            }
        },
    },
    ToolSpec {
        name: "get_account",
        description: "An Urchin member by Discord ID: rank, linked Minecraft accounts, tagging \
                      record, strikes and recent activity. Never includes API keys or IPs.",
        needs: Permission::MembersRead,
        fields: || json!({ "discord_id": { "type": "string" } }),
        required: &["discord_id"],
        call: |arguments| Call::get(format!("/accounts/{}", segment(&arguments, "discord_id"))),
    },
    ToolSpec {
        name: "status",
        description: "Live health: health is the database and jobs, budgets is Hypixel and Mojang \
                      call budgets, abuse is unusual callers in the last 15 minutes or hour.",
        needs: Permission::StatusRead,
        fields: || {
            json!({
                "view": { "type": "string", "enum": ["health", "budgets", "abuse"] },
                "window": {
                    "type": "string",
                    "enum": ["15m", "1h"],
                    "description": "Only for abuse",
                },
            })
        },
        required: &["view"],
        call: |mut arguments| {
            let view = segment(&arguments, "view");
            arguments.remove("view");
            Call::get(with_query(&format!("/status/{view}"), &arguments))
        },
    },
    ToolSpec {
        name: "traffic",
        description: "API traffic over a window: a summary, the busiest routes, the top callers, \
                      or upstream calls to Hypixel and Mojang. Pass window, or both from and to. \
                      Only upstream is open to every staff rank; the rest is for owners.",
        needs: Permission::Staff,
        fields: || {
            json!({
                "view": { "type": "string", "enum": ["summary", "routes", "callers", "upstream"] },
                "window": { "type": "string", "enum": ["1h", "6h", "24h", "7d", "30d"] },
                "from": { "type": "string", "format": "date-time" },
                "to": { "type": "string", "format": "date-time" },
                "sort": {
                    "type": "string",
                    "enum": ["requests", "rate_limited", "errors", "subjects"],
                    "description": "Only for callers",
                },
                "limit": { "type": "integer", "minimum": 1, "description": "Only for callers" },
            })
        },
        required: &["view"],
        call: |mut arguments| {
            let view = segment(&arguments, "view");
            arguments.remove("view");
            Call::get(with_query(&format!("/traffic/{view}"), &arguments))
        },
    },
    ToolSpec {
        name: "query_requests",
        description: "Individual API requests from the log, newest first. Narrow it with filters; \
                      pass next_cursor back as cursor for older rows.",
        needs: Permission::Traffic,
        fields: || {
            json!({
                "from": { "type": "string", "format": "date-time" },
                "to": { "type": "string", "format": "date-time" },
                "route": { "type": "string", "description": "Route template, such as /v3/player" },
                "method": { "type": "string" },
                "status": { "type": "integer" },
                "class": {
                    "type": "string",
                    "enum": ["2xx", "4xx", "5xx", "error", "rate_limited"],
                },
                "cause": {
                    "type": "string",
                    "enum": [
                        "ok", "caller_limit", "upstream_limit", "upstream_error", "auth",
                        "validation", "not_found", "internal", "unmatched",
                    ],
                },
                "member": { "type": "integer", "description": "Member number, not Discord ID" },
                "actor": { "type": "string", "description": "Discord ID" },
                "player": { "type": "string", "description": "Name or UUID looked up" },
                "cursor": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": MAX_ROWS },
            })
        },
        required: &[],
        call: |mut arguments| {
            let limit = arguments.get("limit").and_then(Value::as_u64);
            let limit = limit.unwrap_or(DEFAULT_ROWS).min(MAX_ROWS);
            arguments.insert("limit".into(), limit.into());
            Call::post("/requests/query", Value::Object(arguments))
        },
    },
];

impl ToolSpec {
    pub fn named(name: &str) -> Option<&'static Self> {
        TOOLS.iter().find(|tool| tool.name == name)
    }

    pub fn tool(&self) -> Tool {
        let schema = json!({
            "type": "object",
            "properties": (self.fields)(),
            "required": self.required,
            "additionalProperties": false,
        });
        let Value::Object(schema) = schema else {
            unreachable!("the schema is an object literal");
        };
        Tool::new(self.name, self.description, Arc::new(schema))
            .with_annotations(ToolAnnotations::new().read_only(true).open_world(false))
    }

    /// The endpoint call for `arguments`, refusing any argument the tool does not list.
    pub fn call(&self, arguments: JsonObject) -> Result<Call, String> {
        let fields = (self.fields)();
        for (name, value) in &arguments {
            let field = &fields[name];
            if field.is_null() {
                return Err(format!("{} takes no argument named {name:?}", self.name));
            }
            let right_type = match field["type"].as_str() {
                Some("integer") => value.is_i64() || value.is_u64(),
                _ => value.is_string(),
            };
            let listed = field["enum"]
                .as_array()
                .is_none_or(|all| all.contains(value));
            if !right_type || !listed {
                return Err(format!("{name} must match {field}"));
            }
        }
        if let Some(missing) = self
            .required
            .iter()
            .find(|name| !arguments.contains_key(**name))
        {
            return Err(format!("{missing} is required"));
        }
        Ok((self.call)(arguments))
    }
}

impl Call {
    fn get(path: String) -> Self {
        Self {
            method: Method::GET,
            path,
            body: None,
        }
    }

    fn post(path: &str, body: Value) -> Self {
        Self {
            method: Method::POST,
            path: path.into(),
            body: Some(body),
        }
    }
}

fn segment(arguments: &JsonObject, name: &str) -> String {
    let value = arguments.get(name).and_then(Value::as_str);
    urlencoding::encode(value.unwrap_or_default()).into_owned()
}

fn with_query(path: &str, arguments: &JsonObject) -> String {
    let pairs: Vec<String> = arguments
        .iter()
        .map(|(name, value)| {
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            format!("{name}={}", urlencoding::encode(&text))
        })
        .collect();
    match pairs.is_empty() {
        true => path.into(),
        false => format!("{path}?{}", pairs.join("&")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const READS_BY_POST: [&str; 2] = ["/search", "/requests/query"];

    fn call(tool: &str, arguments: Value) -> Result<Call, String> {
        let arguments = arguments.as_object().unwrap().clone();
        ToolSpec::named(tool).unwrap().call(arguments)
    }

    #[test]
    fn arguments_become_the_dashboards_own_requests() {
        assert_eq!(
            call("get_player", json!({ "uuid": "ab/../c", "view": "tags" })).unwrap(),
            Call::get("/players/ab%2F..%2Fc/tags".into())
        );
        assert_eq!(
            call(
                "traffic",
                json!({ "view": "callers", "window": "1h", "limit": 5 })
            )
            .unwrap(),
            Call::get("/traffic/callers?limit=5&window=1h".into())
        );
        assert_eq!(
            call("query_requests", json!({ "limit": 5000 })).unwrap(),
            Call::post("/requests/query", json!({ "limit": MAX_ROWS }))
        );
    }

    #[test]
    fn unlisted_mistyped_and_missing_arguments_are_refused() {
        for (tool, arguments) in [
            ("query_requests", json!({ "ip": "1.2.3.4" })),
            ("query_requests", json!({ "key_prefix": "abc" })),
            ("query_requests", json!({ "status": "500" })),
            ("status", json!({ "view": "../accounts" })),
            ("get_account", json!({})),
        ] {
            assert!(call(tool, arguments.clone()).is_err(), "{tool} {arguments}");
        }
    }

    #[test]
    fn every_tool_only_reads() {
        for (tool, arguments) in [
            ("search", json!({ "q": "x" })),
            ("get_player", json!({ "uuid": "x" })),
            ("get_account", json!({ "discord_id": "1" })),
            ("status", json!({ "view": "health" })),
            ("traffic", json!({ "view": "summary" })),
            ("query_requests", json!({})),
        ] {
            let call = call(tool, arguments).unwrap();
            assert!(
                call.method == Method::GET || READS_BY_POST.contains(&call.path.as_str()),
                "{tool}"
            );
        }
        assert_eq!(TOOLS.len(), 6);
    }
}
