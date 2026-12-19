use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};

use crate::{
    error::ErrorResponse,
    responses::*,
    routes::{
        access::{AccessResponse, MemberAccess},
        batch::{BatchRequest, BatchResponse},
        cubelify::CubelifyQuery,
        guild::{GuildSessionResponse, GuildSnapshotDataResponse, GuildSnapshotListResponse},
        links::{
            LinkMethodsResponse, LinkProof, LinkRequest, LinkResponse, LinkedAccount, LinkedAs,
            LinksResponse, SetPrimaryRequest,
        },
        minecraft_auth::{ChallengeResponse, SignInRequest, SignInResponse},
        replays::{ReplayAccessRequest, ReplayRecordingResponse, ReplayRequest},
        resolve::ResolveResponse,
        search::{PlayerSearchResponse, SearchedPlayer},
        session::*,
        tags::{AddTagBody, LockRequest, RemoveTagBody, TargetQuery, UpdateTagBody},
        verify::{RedeemCodeResponse, StoreCodeRequest},
        winstreaks::*,
    },
};

#[derive(OpenApi)]
#[openapi(
    paths(
        crate::routes::cubelify::get_cubelify,

        crate::routes::minecraft_auth::challenge,
        crate::routes::minecraft_auth::sign_in,
        crate::routes::access::access,

        crate::routes::player::player_tags,
        crate::routes::player::player_face,
        crate::routes::player::player_body,
        crate::routes::batch::batch_lookup,
        crate::routes::session::session_daily,
        crate::routes::session::session_weekly,
        crate::routes::session::session_monthly,
        crate::routes::session::session_yearly,
        crate::routes::session::session_custom,
        crate::routes::session::list_markers,
        crate::routes::session::create_marker,
        crate::routes::session::rename_marker,
        crate::routes::session::delete_marker,
        crate::routes::session::list_snapshots,
        crate::routes::guild::guild_daily,
        crate::routes::guild::guild_weekly,
        crate::routes::guild::guild_monthly,
        crate::routes::guild::guild_yearly,
        crate::routes::guild::guild_custom,
        crate::routes::guild::guild_snapshots,
        crate::routes::winstreaks::player_winstreaks,

        crate::routes::tags::add_tag,
        crate::routes::tags::remove_tag,
        crate::routes::tags::update_tag,
        crate::routes::tags::lock_player,
        crate::routes::tags::unlock_player,

        crate::routes::player::player_stats,
        crate::routes::player::player_skin,
        crate::routes::hypixel::player,
        crate::routes::hypixel::guild,
        crate::routes::resolve::resolve_player,
        crate::routes::search::search_players,
        crate::routes::verify::store_code,
        crate::routes::verify::redeem_code,

        crate::routes::links::get_links,
        crate::routes::links::link_methods,
        crate::routes::links::link_account,
        crate::routes::links::set_primary,
        crate::routes::links::unlink_account,

        crate::routes::replays::submit_replay,
        crate::routes::replays::replay_status,
        crate::routes::replays::set_replay_access,
        crate::routes::replays::download_replay,
        crate::health_check,
    ),
    components(
        schemas(
            ErrorResponse, SuccessResponse,
            CubelifyResponse, CubelifyQuery,
            PlayerTagsResponse, TagResponse,
            BatchRequest, BatchResponse,
            SessionDeltaResponse,
            MarkerResponse, MarkerListResponse,
            CreateMarkerRequest, RenameMarkerRequest,
            SnapshotListResponse, SnapshotDataResponse,
            GuildSessionResponse, GuildSnapshotListResponse, GuildSnapshotDataResponse,
            WinstreakResponse, StreakEntry,
            AddTagBody, RemoveTagBody, UpdateTagBody, LockRequest, TargetQuery,
            PlayerStatsResponse,
            ResolveResponse,
            PlayerSearchResponse, SearchedPlayer,
            StoreCodeRequest, RedeemCodeResponse,
            ChallengeResponse, SignInRequest, SignInResponse,
            AccessResponse, MemberAccess,
            LinksResponse, LinkedAccount, LinkMethodsResponse, LinkRequest, LinkProof,
            LinkResponse, LinkedAs, SetPrimaryRequest,
            ReplayRequest, ReplayRecordingResponse,
        )
    ),
    tags(
        (name = "Authentication", description = "Sign in with a Minecraft account instead of an API key, and check what your credentials can do."),
        (name = "Cubelify", description = "Blacklist data formatted for the Cubelify overlay."),
        (name = "Player", description = "Hypixel player data, including tags, winstreaks, and batch lookups."),
        (name = "Sessions", description = "A player's stat changes over a day, week, month, year, or custom range, plus the markers and snapshots behind them."),
        (name = "Guild", description = "Historical guild snapshots and session deltas for guilds you are a member of."),
        (name = "Blacklist", description = "Blacklist write operations: adding, removing, and overwriting tags, and locking players."),
        (name = "Internal", description = "Privileged endpoints that require a developer permission or an Admin key."),
        (name = "Hypixel", description = "Unmodified passthrough to the Hypixel API."),
        (name = "Links", description = "Linking Minecraft accounts to Discord users. Coral checks every proof itself."),
        (name = "Replays", description = "Recording Hypixel replays with Urchin's bots and downloading the recordings."),
    ),
    modifiers(&DocsAddon),
    info(
        title = "Urchin API",
        version = "0.1.0",
    ),
    servers(
        (url = "https://api.urchin.gg", description = "Production"),
    ),
)]
pub struct ApiDoc;

pub const API_OVERVIEW: &str = r#"Coral is an API for Hypixel player data and the Urchin cheater blacklist.

## Base URL

```
https://api.urchin.gg
```

Every endpoint here lives under `/v3`.

## Minecraft sign-in (recommended for mods)

**If you are building a Minecraft mod, sign in with the player's own Minecraft account. This is the recommended way for mods to authenticate.** Players do not need to create, copy, or paste an API key, and no key ever ships inside your mod.

Every request, both sign-in calls included, must send a `User-Agent` that names your mod. See the User-Agent section below.

1. Request a challenge from `POST /v3/auth/minecraft/challenge`. The response carries a `server_id`.
2. Pass that `server_id` to Mojang's `joinServer` with the player's session, within a minute, just as the client does when joining a server.
3. Exchange it at `POST /v3/auth/minecraft` with a body of `{ "username": "<player>", "server_id": "<server_id>" }`. The response carries a `token`.
4. Send the token on every request:

```
Authorization: Bearer <token>
```

A token lasts 24 hours; sign in again once it expires or a request returns a 401. A token reaches tag lookups and, for accounts linked to an Urchin member, tag writes.

## API keys

Without a Minecraft sign-in, every request requires an API key. Send it in the `X-API-Key` header, or as a `key` query parameter where setting a header is impractical:

```
X-API-Key: <your-key>
```
```
?key=<your-key>
```

A personal key is issued through the Discord bot and carries the access rank of your Urchin account. A developer key carries an explicit set of permissions: Player Data, Hypixel, All Sessions, Link Accounts, and Tags. Adding, removing, overwriting, and locking tags with a developer key requires the Tags permission, and the key then acts with the access rank of the account it belongs to. Tag writes with a personal key, a Minecraft sign-in, or a Starfish session also require the account to have a linked Minecraft account and to be in the Urchin Discord server. A developer key with the Tags permission does not. Each endpoint states the rank or permission it requires. An endpoint without such a note accepts any valid key. A locked key is rejected with a 403, and a missing or unknown key returns a 401.

## User-Agent

Every request must send a `User-Agent` header that names your application and its version, with a link where its developer can be reached:

```
User-Agent: ModName/1.2.3 (+https://example.com/your-mod)
```

This matters most for Minecraft sign-in. A sign-in token identifies the player, not the mod, so the `User-Agent` is how Urchin tells mods apart and can reach a mod's developer about a problem instead of blocking its players. Do not send a library default such as `Java/21` or `okhttp/4.12.0`.

## Rate limits

Limits apply within a rolling five-minute window. Your personal key, Starfish and your linked Minecraft accounts share one personal limit of 600 requests per window, while a developer key has its own limit, assigned when it was issued. Once that limit is reached, further requests receive a 429 response until the window resets. Blacklist writes count against a separate per-account allowance that is determined by your rank.

Responses from rate limited endpoints carry these headers. When a request is subject to more than one limit, they describe the tightest:

| Header | Meaning |
| ------ | ------- |
| `X-RateLimit-Limit` | Requests allowed per window |
| `X-RateLimit-Remaining` | Requests left in the current window |
| `X-RateLimit-Reset` | Seconds until a request in the window expires and frees a slot |
| `Retry-After` | On a 429 only: seconds to wait before the next request can succeed |

Requests refused with a 429 still count toward the window, so retry no sooner than `Retry-After`.

## Players and timestamps

Endpoints that accept a player take a UUID, with or without dashes, or a username that is resolved through Mojang. Timestamps are returned as Unix milliseconds, usually accompanied by a human-readable form.

## Errors

Errors are returned as JSON with a single `error` field:

```json
{ "error": "player not found" }
```

| Status | Meaning |
| --- | --- |
| 400 | The request is malformed, such as a bad parameter, body, or identifier. |
| 401 | The API key or sign-in token is missing, unrecognized, or expired. |
| 403 | The key is locked, or your rank or permission is insufficient. |
| 404 | No resource matches the request. |
| 409 | The request conflicts with the current state, such as a tag the player already has. |
| 429 | You have exceeded your rate limit. |
| 502 | Hypixel or Mojang returned an upstream error. |
| 503 | A service that Coral depends on is unavailable. |

## Machine-readable docs

The complete OpenAPI specification is available at `https://api.urchin.gg/openapi.json`. For a concise plain-text summary intended for language models, see `https://api.urchin.gg/llms.txt`.
"#;

struct DocsAddon;

impl Modify for DocsAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        openapi.info.description = Some(API_OVERVIEW.to_string());

        let components = openapi
            .components
            .get_or_insert_with(utoipa::openapi::Components::new);
        components.add_security_scheme(
            "api_key",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("X-API-Key"))),
        );
        components.add_security_scheme(
            "minecraft_session",
            SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Bearer).build()),
        );
    }
}

pub fn llms_txt(openapi: &utoipa::openapi::OpenApi) -> String {
    use std::fmt::Write;

    let mut out = format!(
        "# {}\n\n> Coral is an API for Hypixel player data and the Urchin cheater blacklist.\n\n{}\n## Endpoints\n",
        openapi.info.title, API_OVERVIEW
    );

    for (path, item) in &openapi.paths.paths {
        for (method, op) in operations(item) {
            let summary = op
                .summary
                .as_deref()
                .or(op.description.as_deref())
                .unwrap_or("");
            let _ = writeln!(out, "- `{method} {path}`: {summary}");
        }
    }

    out
}

fn operations(
    item: &utoipa::openapi::path::PathItem,
) -> Vec<(&'static str, &utoipa::openapi::path::Operation)> {
    [
        ("GET", &item.get),
        ("POST", &item.post),
        ("PUT", &item.put),
        ("PATCH", &item.patch),
        ("DELETE", &item.delete),
    ]
    .into_iter()
    .filter_map(|(method, op)| op.as_ref().map(|op| (method, op)))
    .collect()
}
