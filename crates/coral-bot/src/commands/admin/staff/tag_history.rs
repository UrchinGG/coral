use std::collections::HashMap;

use anyhow::{Result, anyhow};
use blacklist::lookup as lookup_tag;
use futures_util::future::join_all;
use serenity::all::*;

use database::{AuthoredTag, BlacklistRepository, CacheRepository, TagOutcomes};

use super::{invoker_rank, user_option};
use crate::framework::{AccessRank, Data};
use crate::interact;
use crate::utils::{format_number, resolve_username_or_fetch, sanitize_reason, separator, text};

pub const SUBCOMMAND_NAME: &str = "tags";
pub const PAGE_PREFIX: &str = "staff_tags:";
const PAGE_SIZE: i64 = 10;
const REASON_PREVIEW_CHARS: usize = 100;
const UUID_PREVIEW_CHARS: usize = 8;
const MISSING_PERMISSION: &str = "Only staff can view a member's tag history";

pub fn register() -> CreateCommandOption<'static> {
    CreateCommandOption::new(
        CommandOptionType::SubCommand,
        SUBCOMMAND_NAME,
        "Show the tags a member has added, newest first",
    )
    .add_sub_option(
        CreateCommandOption::new(CommandOptionType::User, "user", "Member whose tags to show")
            .required(true),
    )
}

pub async fn run(
    ctx: &Context,
    command: &CommandInteraction,
    data: &Data,
    options: &[CommandDataOption],
) -> Result<()> {
    if invoker_rank(data, command.user.id.get()).await? < AccessRank::Helper {
        return interact::send_error(ctx, command, "Missing permission", MISSING_PERMISSION).await;
    }
    let Some(target_id) = user_option(options) else {
        return interact::send_error(ctx, command, "Missing user", "Pick a member to check").await;
    };
    command.defer_ephemeral(&ctx.http).await?;
    let parts = view(data, target_id, 0).await?;
    command.edit_response(&ctx.http, response(parts)).await?;
    Ok(())
}

pub async fn handle_page(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    if invoker_rank(data, component.user.id.get()).await? < AccessRank::Helper {
        return interact::send_component_error(
            ctx,
            component,
            "Missing permission",
            MISSING_PERMISSION,
        )
        .await;
    }
    let (target_id, page) =
        interact::parse_ids(&component.data.custom_id).ok_or_else(|| anyhow!("Invalid ID"))?;
    component
        .create_response(&ctx.http, CreateInteractionResponse::Acknowledge)
        .await?;
    let parts = view(data, target_id, page.parse().unwrap_or(0)).await?;
    component.edit_response(&ctx.http, response(parts)).await?;
    Ok(())
}

fn response(parts: Vec<CreateContainerComponent<'static>>) -> EditInteractionResponse<'static> {
    EditInteractionResponse::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .allowed_mentions(CreateAllowedMentions::new())
        .components(vec![CreateComponent::Container(CreateContainer::new(
            parts,
        ))])
}

async fn view(
    data: &Data,
    target_id: u64,
    page: i64,
) -> Result<Vec<CreateContainerComponent<'static>>> {
    let repo = BlacklistRepository::new(data.db.pool());
    let counts = repo.authored_tag_counts(target_id as i64).await?;
    let pages = page_count(counts.total());
    let page = page.clamp(0, pages - 1);
    let tags = repo
        .authored_tags(target_id as i64, PAGE_SIZE, page * PAGE_SIZE)
        .await?;
    let names = usernames(data, &tags).await;

    let mut parts = vec![text(header(target_id, counts, page, pages))];
    if tags.is_empty() {
        return Ok(parts);
    }
    parts.push(separator());
    parts.push(text(
        tags.iter()
            .map(|tag| entry(tag, &names))
            .collect::<Vec<_>>()
            .join("\n"),
    ));
    if pages > 1 {
        parts.push(page_buttons(target_id, page, pages));
    }
    Ok(parts)
}

async fn usernames(data: &Data, tags: &[AuthoredTag]) -> HashMap<String, String> {
    let mut uuids: Vec<String> = tags.iter().map(|tag| tag.uuid.clone()).collect();
    uuids.sort();
    uuids.dedup();
    let mut names = CacheRepository::new(data.db.pool())
        .usernames(&uuids)
        .await
        .unwrap_or_default();
    let missing = uuids.into_iter().filter(|uuid| !names.contains_key(uuid));
    let fetched = join_all(missing.map(|uuid| async move {
        let name = resolve_username_or_fetch(&uuid, data).await;
        (uuid, name)
    }))
    .await;
    names.extend(
        fetched
            .into_iter()
            .filter_map(|(uuid, name)| Some((uuid, name?))),
    );
    names
}

fn page_count(total: i64) -> i64 {
    (total.max(0) as u64).div_ceil(PAGE_SIZE as u64).max(1) as i64
}

fn header(target_id: u64, counts: TagOutcomes, page: i64, pages: i64) -> String {
    let total = counts.total();
    if total == 0 {
        return format!("### Tags added by <@{target_id}>\n-# No tags added yet");
    }
    let noun = if total == 1 { "tag" } else { "tags" };
    format!(
        "### Tags added by <@{target_id}>\n\
         -# {} {noun} added • newest first • page {} of {pages}\n\
         -# {} active, {} replaced, {} removed, {} expired",
        format_number(total as u64),
        page + 1,
        format_number(counts.active as u64),
        format_number(counts.replaced as u64),
        format_number(counts.removed as u64),
        format_number(counts.expired as u64),
    )
}

fn entry(tag: &AuthoredTag, names: &HashMap<String, String>) -> String {
    let player = names
        .get(&tag.uuid)
        .map(|name| sanitize_reason(name))
        .unwrap_or_else(|| format!("`{}`", &tag.uuid[..tag.uuid.len().min(UUID_PREVIEW_CHARS)]));
    let def = lookup_tag(&tag.tag_type);
    let emote = def.map_or("", |d| d.emote);
    let display = def.map_or(tag.tag_type.as_str(), |d| d.display_name);
    let mut lines = vec![
        format!("{emote} **{player}** — {display}")
            .trim_start()
            .to_string(),
    ];
    if let Some(detail) = detail(tag) {
        lines.push(format!("> {detail}"));
    }
    lines.push(format!(
        "-# <t:{}:R> • {} • Tag #{}",
        tag.ts.timestamp(),
        tag.state.label(),
        tag.id
    ));
    lines.join("\n")
}

fn detail(tag: &AuthoredTag) -> Option<String> {
    let reason = tag.reason.as_deref().map(str::trim).unwrap_or("");
    if !reason.is_empty() {
        return Some(sanitize_reason(&preview(reason)));
    }
    tag.expires_at
        .map(|ts| format!("Expires <t:{}:R>", ts.timestamp()))
}

fn preview(reason: &str) -> String {
    match reason.char_indices().nth(REASON_PREVIEW_CHARS) {
        Some((cut, _)) => format!("{}...", reason[..cut].trim_end()),
        None => reason.to_string(),
    }
}

fn page_buttons(target_id: u64, page: i64, pages: i64) -> CreateContainerComponent<'static> {
    let prev = CreateButton::new(page_id(target_id, page - 1))
        .label("Prev")
        .style(ButtonStyle::Secondary)
        .disabled(page == 0);
    let next = CreateButton::new(page_id(target_id, page + 1))
        .label("Next")
        .style(ButtonStyle::Secondary)
        .disabled(page + 1 >= pages);
    CreateContainerComponent::ActionRow(CreateActionRow::buttons(vec![prev, next]))
}

fn page_id(target_id: u64, page: i64) -> String {
    format!("{PAGE_PREFIX}{target_id}:{}", page.max(0))
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use database::TagState;

    use super::*;

    fn tag(reason: Option<&str>) -> AuthoredTag {
        AuthoredTag {
            id: 5075,
            uuid: "0123456789abcdef0123456789abcdef".into(),
            tag_type: "caution".into(),
            reason: reason.map(str::to_string),
            expires_at: None,
            ts: Utc.with_ymd_and_hms(2026, 12, 10, 18, 0, 0).unwrap(),
            state: TagState::Active,
        }
    }

    #[test]
    fn pages_hold_ten_tags_and_never_drop_below_one() {
        assert_eq!(page_count(0), 1);
        assert_eq!(page_count(10), 1);
        assert_eq!(page_count(11), 2);
        assert_eq!(page_count(164), 17);
    }

    #[test]
    fn the_header_counts_every_state() {
        let counts = TagOutcomes {
            active: 120,
            expired: 4,
            removed: 10,
            replaced: 30,
        };
        assert_eq!(
            header(7, counts, 0, 17),
            "### Tags added by <@7>\n-# 164 tags added • newest first • page 1 of 17\n\
             -# 120 active, 30 replaced, 10 removed, 4 expired"
        );
        assert_eq!(
            header(7, TagOutcomes::default(), 0, 1),
            "### Tags added by <@7>\n-# No tags added yet"
        );
    }

    #[test]
    fn an_entry_names_the_player_the_tag_and_its_state() {
        let names = HashMap::from([(tag(None).uuid, "Mythical_X".to_string())]);
        let shown = entry(&tag(Some("almost definitely using visuals")), &names);
        let mut lines = shown.lines();
        assert!(
            lines
                .next()
                .unwrap()
                .ends_with("**Mythical\\_X** — Caution")
        );
        assert_eq!(lines.next(), Some("> almost definitely using visuals"));
        assert_eq!(
            lines.next(),
            Some("-# <t:1796925600:R> • Active • Tag #5075")
        );
    }

    #[test]
    fn an_unknown_player_falls_back_to_a_short_uuid() {
        let shown = entry(&tag(None), &HashMap::new());
        assert!(shown.contains("**`01234567`**"));
        assert_eq!(shown.lines().count(), 2);
    }

    #[test]
    fn long_reasons_are_cut_short() {
        let long = "a".repeat(REASON_PREVIEW_CHARS + 50);
        let cut = preview(&long);
        assert_eq!(cut.len(), REASON_PREVIEW_CHARS + 3);
        assert!(cut.ends_with("..."));
        assert_eq!(preview("short"), "short");
    }

    #[test]
    fn a_reasonless_timed_tag_shows_its_expiry() {
        let mut timed = tag(None);
        timed.expires_at = Some(Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap());
        assert_eq!(detail(&timed).as_deref(), Some("Expires <t:1797724800:R>"));
    }
}
