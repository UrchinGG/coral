use anyhow::Result;
use serenity::all::*;

use blacklist::{
    EMOTE_ADDTAG, EMOTE_EDITTAG, EMOTE_EVIDENCE, EMOTE_NO_EVIDENCE, EMOTE_REMOVETAG, EMOTE_TAG,
    lookup as lookup_tag,
};
use database::{
    BlacklistRepository, GuildSubscriptionRepository, PlayerEvent, PlayerSnapshot,
    standing::StandingChange,
};
use hypixel::BedwarsPlayerStats;
use mctext::MCText;

use super::appeal;
use super::evidence_post::evidence_thread_url;

use crate::framework::{AccessRank, Data};
use crate::utils::{
    format_tag_detail, format_uuid_dashed, item_row, item_text, resolve_username_or_fetch,
    sanitize_reason,
};

const FACE_SIZE: u32 = 128;
const FACE_FILENAME: &str = "face.png";

pub const COLOR_ERROR: u32 = 0xED4245;

fn face_thumbnail() -> CreateThumbnail<'static> {
    CreateThumbnail::new(CreateUnfurledMediaItem::new(format!(
        "attachment://{FACE_FILENAME}"
    )))
}

async fn face_attachment(data: &Data, uuid: &str) -> CreateAttachment<'static> {
    let png = crate::utils::face::face_png(data, uuid, FACE_SIZE)
        .await
        .unwrap_or_else(|| {
            let img = image::RgbaImage::from_pixel(FACE_SIZE, FACE_SIZE, image::Rgba([0, 0, 0, 0]));
            let mut buf = std::io::Cursor::new(Vec::new());
            img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
            buf.into_inner()
        });
    CreateAttachment::bytes(png, FACE_FILENAME)
}

fn face_section(parts: Vec<String>) -> CreateContainerComponent<'static> {
    CreateContainerComponent::Section(CreateSection::new(
        vec![CreateSectionComponent::TextDisplay(CreateTextDisplay::new(
            parts.join("\n"),
        ))],
        CreateSectionAccessory::Thumbnail(face_thumbnail()),
    ))
}

static USERNAMES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<u64, (String, std::time::Instant)>>,
> = std::sync::LazyLock::new(Default::default);
const USERNAME_TTL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

pub async fn get_username(ctx: &Context, user_id: u64) -> String {
    if let Some((name, at)) = USERNAMES.lock().unwrap().get(&user_id)
        && at.elapsed() < USERNAME_TTL
    {
        return name.clone();
    }
    match ctx.http.get_user(UserId::new(user_id)).await {
        Ok(user) => {
            let name = user.name.to_string();
            USERNAMES
                .lock()
                .unwrap()
                .insert(user_id, (name.clone(), std::time::Instant::now()));
            name
        }
        Err(_) => user_id.to_string(),
    }
}

pub async fn format_added_line(ctx: &Context, tag: &PlayerEvent) -> String {
    let ts = tag.ts.timestamp();
    match tag.author.filter(|_| !tag.hide_username.unwrap_or(false)) {
        Some(author) => {
            let username = get_username(ctx, author as u64).await;
            format!("> -# **\\- Added by `@{username}` <t:{ts}:R>**")
        }
        None => format!("> -# **\\- <t:{ts}:R>**"),
    }
}

async fn format_mod_added_line(ctx: &Context, tag: &PlayerEvent) -> String {
    let ts = tag.ts.timestamp();
    match tag.author {
        Some(author) => {
            let username = get_username(ctx, author as u64).await;
            let hidden = if tag.hide_username.unwrap_or(false) {
                " (hidden)"
            } else {
                ""
            };
            format!("> -# **\\- Added by `@{username}`{hidden} <t:{ts}:R>**")
        }
        None => format!("> -# **\\- <t:{ts}:R>**"),
    }
}

pub fn tag_label(tag_type: &str) -> String {
    let def = lookup_tag(tag_type);
    let emote = def.map(|d| d.emote).unwrap_or("");
    let display = def.map(|d| d.display_name).unwrap_or(tag_type);
    format!("{emote} **{display}**")
}

pub fn evidence_indicator(tag_type: &str, has_evidence: bool) -> String {
    if tag_type != "confirmed_cheater" {
        return String::new();
    }
    let emote = if has_evidence {
        EMOTE_EVIDENCE
    } else {
        EMOTE_NO_EVIDENCE
    };
    format!(" {emote}")
}

const HISTORY_PER_PAGE: usize = 8;
const RECENT_HISTORY: usize = 5;
const RECENT_HISTORY_MAX_CHARS: usize = 2000;

fn reason_for_event(event: &PlayerEvent, all_events: &[PlayerEvent]) -> String {
    let reason = if event.kind == "tag_set" {
        event.reason.clone()
    } else {
        all_events
            .iter()
            .filter(|e| e.kind == "tag_set" && e.tag_type == event.tag_type && e.ts <= event.ts)
            .max_by_key(|e| e.ts)
            .and_then(|e| e.reason.clone())
    };
    sanitize_reason(reason.as_deref().unwrap_or(""))
}

fn render_history_entry(
    event: &PlayerEvent,
    all_events: &[PlayerEvent],
    names: &std::collections::HashMap<i64, String>,
    reveal_hidden: bool,
) -> String {
    let (action_emote, action) = if event.kind == "tag_set" {
        (EMOTE_ADDTAG, "Added")
    } else {
        (EMOTE_REMOVETAG, "Removed")
    };
    let tag_type = event.tag_type.as_deref().unwrap_or("");
    let def = lookup_tag(tag_type);
    let emote = def.map(|d| d.emote).unwrap_or("");
    let display = def.map(|d| d.display_name).unwrap_or(tag_type);
    let ts = event.ts.timestamp();

    let hidden = event.hide_username.unwrap_or(false);
    let attribution = match event.author {
        Some(_) if hidden && !reveal_hidden => None,
        Some(id) => {
            let name = names.get(&id).cloned().unwrap_or_else(|| id.to_string());
            if hidden {
                Some(format!("**`@{name}`** (hidden)"))
            } else {
                Some(format!("**`@{name}`**"))
            }
        }
        None => Some("**system**".to_string()),
    };

    let mut lines = vec![
        format!("**{action_emote} {action}**"),
        format!("> -# **{emote} {display}**"),
    ];
    let reason = reason_for_event(event, all_events);
    if !reason.is_empty() {
        lines.push(format!("> -# {reason}"));
    }
    lines.push(match attribution {
        Some(attribution) => format!("> -# \\- {action} by {attribution} <t:{ts}:R>"),
        None => format!("> -# \\- <t:{ts}:R>"),
    });
    lines.join("\n")
}

fn tag_changes(events: &[PlayerEvent]) -> Vec<&PlayerEvent> {
    let mut changes: Vec<&PlayerEvent> = events
        .iter()
        .filter(|e| e.kind == "tag_set" || e.kind == "tag_clear")
        .collect();
    changes.sort_by(|a, b| b.ts.cmp(&a.ts).then(b.id.cmp(&a.id)));
    changes
}

async fn render_changes(
    ctx: &Context,
    changes: &[&PlayerEvent],
    events: &[PlayerEvent],
    reveal_hidden: bool,
) -> Vec<String> {
    let authors: std::collections::HashSet<i64> = changes.iter().filter_map(|e| e.author).collect();
    let names: std::collections::HashMap<i64, String> = futures::future::join_all(
        authors
            .into_iter()
            .map(|id| async move { (id, get_username(ctx, id as u64).await) }),
    )
    .await
    .into_iter()
    .collect();
    changes
        .iter()
        .map(|event| render_history_entry(event, events, &names, reveal_hidden))
        .collect()
}

/// The latest changes for the staff tag menu, with hidden names shown.
pub async fn recent_history_item(
    ctx: &Context,
    uuid: &str,
    events: &[PlayerEvent],
) -> Option<CreateCollapsibleItem<'static>> {
    let changes = tag_changes(events);
    let recent = &changes[..changes.len().min(RECENT_HISTORY)];
    let entries = render_changes(ctx, recent, events, true).await;
    history_item(uuid, entries, changes.len())
}

fn history_item(
    uuid: &str,
    entries: Vec<String>,
    total: usize,
) -> Option<CreateCollapsibleItem<'static>> {
    let mut chars = 0;
    let shown: Vec<String> = entries
        .into_iter()
        .take_while(|entry| {
            chars += entry.chars().count();
            chars <= RECENT_HISTORY_MAX_CHARS
        })
        .collect();
    let mut parts = Vec::new();
    if !shown.is_empty() {
        parts.push(item_text(shown.join("\n\n")));
    }
    if shown.len() < total {
        parts.push(item_row(CreateActionRow::buttons(vec![
            CreateButton::new(format!("tag_history:{uuid}"))
                .label("Full History")
                .style(ButtonStyle::Secondary),
        ])));
    }
    let changes = if total == 1 { "change" } else { "changes" };
    (!parts.is_empty()).then(|| {
        CreateCollapsibleItem::new("Tag History", parts).description(format!("{total} {changes}"))
    })
}

async fn render_tag_history(
    ctx: &Context,
    username: &str,
    events: &[PlayerEvent],
    page: usize,
    reveal_hidden: bool,
) -> (String, usize) {
    let header = format!("## Tag History — `{username}`");
    let changes = tag_changes(events);
    let total = changes.len();
    if total == 0 {
        return (format!("{header}\n-# No tag history yet"), 1);
    }
    let total_pages = total.div_ceil(HISTORY_PER_PAGE);
    let page = page.min(total_pages - 1);
    let slice = &changes[page * HISTORY_PER_PAGE..((page + 1) * HISTORY_PER_PAGE).min(total)];
    let mut out = vec![header];
    out.extend(render_changes(ctx, slice, events, reveal_hidden).await);
    (out.join("\n\n"), total_pages)
}

async fn respond_history(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
    uuid: &str,
    page: usize,
    update: bool,
) -> Result<()> {
    let blacklist = BlacklistRepository::new(data.db.pool());
    let (events, username, rank) = tokio::join!(
        blacklist.get_tag_history(uuid),
        resolve_username_or_fetch(uuid, data),
        super::tag::get_rank(data, component.user.id.get())
    );
    let events = events.unwrap_or_default();
    let username = username.unwrap_or_else(|| uuid.to_string());
    let reveal_hidden = rank? >= AccessRank::Helper;
    let (content, total_pages) =
        render_tag_history(ctx, &username, &events, page, reveal_hidden).await;
    let page = page.min(total_pages.saturating_sub(1));

    let mut parts = vec![CreateContainerComponent::TextDisplay(
        CreateTextDisplay::new(content),
    )];
    if total_pages > 1 {
        parts.push(CreateContainerComponent::TextDisplay(
            CreateTextDisplay::new(format!("-# Page {} / {}", page + 1, total_pages)),
        ));
        parts.push(CreateContainerComponent::ActionRow(
            CreateActionRow::buttons(vec![
                CreateButton::new(format!("tag_history_nav:{uuid}:{}", page.saturating_sub(1)))
                    .label("◀ Prev")
                    .style(ButtonStyle::Secondary)
                    .disabled(page == 0),
                CreateButton::new(format!("tag_history_nav:{uuid}:{}", page + 1))
                    .label("Next ▶")
                    .style(ButtonStyle::Secondary)
                    .disabled(page + 1 >= total_pages),
            ]),
        ));
    }

    let msg = CreateInteractionResponseMessage::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .components(vec![CreateComponent::Container(CreateContainer::new(
            parts,
        ))]);
    let response = if update {
        CreateInteractionResponse::UpdateMessage(msg)
    } else {
        CreateInteractionResponse::Message(msg.ephemeral(true))
    };
    component.create_response(&ctx.http, response).await?;
    Ok(())
}

pub async fn handle_history_open(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let uuid = component
        .data
        .custom_id
        .strip_prefix("tag_history:")
        .unwrap_or_default();
    respond_history(ctx, component, data, uuid, 0, false).await
}

pub async fn handle_history_nav(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let rest = component
        .data
        .custom_id
        .strip_prefix("tag_history_nav:")
        .unwrap_or_default();
    let (uuid, page) = rest.rsplit_once(':').unwrap_or((rest, "0"));
    let page = page.parse().unwrap_or(0);
    respond_history(ctx, component, data, uuid, page, true).await
}

pub fn format_tag_block(
    tag_type: &str,
    detail: &str,
    evidence_indicator: &str,
    added_line: Option<&str>,
    reviewed_line: Option<&str>,
    strikethrough: bool,
) -> String {
    let def = lookup_tag(tag_type);
    let emote = def.map(|d| d.emote).unwrap_or("");
    let display = def.map(|d| d.display_name).unwrap_or(tag_type);

    let head = if strikethrough {
        format!("~~**{emote} {display}**~~{evidence_indicator}")
    } else {
        format!("**{emote} {display}**{evidence_indicator}")
    };

    let mut lines = vec![head, format!("> {detail}")];
    if let Some(a) = added_line {
        lines.push(a.to_string());
    }
    if let Some(r) = reviewed_line {
        lines.push(r.to_string());
    }
    lines.join("\n")
}

pub async fn format_reviewed_line(ctx: &Context, reviewed_by: Option<&[i64]>) -> Option<String> {
    let ids = reviewed_by.filter(|ids| !ids.is_empty())?;
    let names = futures::future::join_all(
        ids.iter()
            .map(|&id| async move { format!("`@{}`", get_username(ctx, id as u64).await) }),
    )
    .await;
    Some(format!("> -# **\\- Reviewed by {}**", names.join(", ")))
}

pub fn format_ign(name: &str, rank: Option<&str>, player: Option<PlayerSnapshot>) -> String {
    let star = player.map(|p| format!("[{}\u{272B}]", p.star));
    let prefix: Vec<&str> = star.as_deref().into_iter().chain(rank).collect();
    if prefix.is_empty() {
        return format!("IGN - `{name}`");
    }
    let mut line = format!("IGN - `{}` **`{name}`**", prefix.join(" "));
    if let Some(p) = player {
        line.push_str(&format!(" `({:.2} fkdr)`", p.fkdr));
    }
    line
}

fn rank_label(player: &serde_json::Value) -> Option<String> {
    let prefix = MCText::parse(&hypixel::extract_rank_prefix(player)?).plain_text();
    let label = prefix.trim();
    (!label.is_empty()).then(|| label.to_string())
}

pub fn player_snapshot(stats: &BedwarsPlayerStats) -> PlayerSnapshot {
    PlayerSnapshot {
        star: stats.level as i32,
        fkdr: stats.overall.fkdr(),
    }
}

pub async fn ign_line(data: &Data, uuid: &str, name: &str) -> String {
    let profile = data.api.get_player_stats(uuid).await.ok();
    let Some(player) = profile.and_then(|p| p.hypixel) else {
        return format_ign(name, None, None);
    };
    let stats = hypixel::extract_bedwars_stats(name, &player, None);
    format_ign(
        name,
        rank_label(&player).as_deref(),
        stats.as_ref().map(player_snapshot),
    )
}

fn tag_footer(dashed_uuid: &str, review_url: Option<&str>, evidence_url: Option<&str>) -> String {
    let mut footer = format!("-# UUID: {dashed_uuid}");
    if let Some(url) = review_url {
        footer.push_str(&format!("\n-# [Review]({url})"));
    }
    if let Some(url) = evidence_url {
        footer.push_str(&format!("\n-# [Evidence]({url})"));
    }
    footer
}

#[allow(clippy::too_many_arguments)]
pub async fn post_new_tag(
    ctx: &Context,
    data: &Data,
    uuid: &str,
    name: &str,
    tag: &PlayerEvent,
    all_tags: &[PlayerEvent],
    silent: bool,
    review_url: Option<&str>,
) -> Option<MessageId> {
    let ign = ign_line(data, uuid, name).await;
    let log_message = post_tag_to_log(
        ctx,
        data,
        uuid,
        &ign,
        tag,
        "New Tag",
        EMOTE_ADDTAG,
        review_url,
        Some(appeal::pending_log_line(tag)),
    )
    .await;
    appeal::schedule_notice(
        ctx.clone(),
        data.clone(),
        uuid.to_string(),
        name.to_string(),
        tag.clone(),
        None,
        log_message,
    );
    if silent {
        return None;
    }
    let mentions = guild_watchers(data, uuid, tag.tag_type.as_deref()).await;
    post_to_blacklist_channel(
        ctx,
        data,
        uuid,
        &ign,
        all_tags,
        "New Tag",
        EMOTE_ADDTAG,
        &mentions,
        review_url,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn post_overwritten_tag(
    ctx: &Context,
    data: &Data,
    uuid: &str,
    name: &str,
    previous: &PlayerEvent,
    tag: &PlayerEvent,
    all_tags: &[PlayerEvent],
    silent: bool,
    notify: bool,
    review_url: Option<&str>,
) -> Option<MessageId> {
    let ign = ign_line(data, uuid, name).await;
    let log_message = post_tag_to_log(
        ctx,
        data,
        uuid,
        &ign,
        tag,
        "Tag Overwritten",
        EMOTE_EDITTAG,
        review_url,
        notify.then(|| appeal::pending_log_line(tag)),
    )
    .await;
    if notify {
        appeal::schedule_notice(
            ctx.clone(),
            data.clone(),
            uuid.to_string(),
            name.to_string(),
            tag.clone(),
            Some(previous.clone()),
            log_message,
        );
    }
    if silent {
        return None;
    }
    let mentions = guild_watchers(data, uuid, tag.tag_type.as_deref()).await;
    post_to_blacklist_channel(
        ctx,
        data,
        uuid,
        &ign,
        all_tags,
        "Tag Overwritten",
        EMOTE_EDITTAG,
        &mentions,
        review_url,
    )
    .await
}

async fn guild_watchers(data: &Data, uuid: &str, tag_type: Option<&str>) -> Vec<UserId> {
    let Some(tag_type) = tag_type else {
        return Vec::new();
    };
    let Ok(Some(raw)) = data.api.get_guild_by_player(uuid).await else {
        return Vec::new();
    };
    let Some(guild_id) = raw["_id"].as_str() else {
        return Vec::new();
    };
    GuildSubscriptionRepository::new(data.db.pool())
        .subscribers_for(guild_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.tag_types.is_empty() || s.tag_types.iter().any(|t| t == tag_type))
        .map(|s| UserId::new(s.discord_id as u64))
        .collect()
}

pub async fn post_tag_removed(
    ctx: &Context,
    data: &Data,
    uuid: &str,
    name: &str,
    tag: &PlayerEvent,
    removed_by: Option<u64>,
    silent: bool,
) {
    let dashed_uuid = format_uuid_dashed(uuid);
    let ign = ign_line(data, uuid, name).await;
    let (title, removed_line) = match removed_by {
        Some(id) => (
            "Tag Removed",
            format!("-# Removed by `@{}`\n", get_username(ctx, id).await),
        ),
        None => ("Tag Expired", String::new()),
    };
    let detail = format_tag_detail(tag);
    let tag_type = tag.tag_type.as_deref().unwrap_or("");

    let make_block =
        |added_line: String| format_tag_block(tag_type, &detail, "", Some(&added_line), None, true);
    let log_block = make_block(format_mod_added_line(ctx, tag).await);
    let pub_block = make_block(format_added_line(ctx, tag).await);
    let log_footer = format!("{removed_line}-# UUID: {dashed_uuid}");
    let pub_footer = format!("-# UUID: {dashed_uuid}");

    let make_container = |block: String, footer: String| {
        CreateContainer::new(vec![
            face_section(vec![
                format!("## {EMOTE_REMOVETAG} {title}\n{ign}\n"),
                block,
                footer,
            ]),
            CreateContainerComponent::Separator(CreateSeparator::new(true)),
        ])
    };

    let log_face = face_attachment(data, uuid).await;
    send_to_mod_channel(
        ctx,
        data,
        make_container(log_block, log_footer).accent_color(COLOR_ERROR),
        vec![log_face],
    )
    .await;

    if silent {
        return;
    }
    let Some(channel_id) = data.blacklist_channel_id else {
        return;
    };
    let public_face = face_attachment(data, uuid).await;
    send_container(
        ctx,
        channel_id,
        make_container(pub_block, pub_footer),
        vec![public_face],
        &[],
    )
    .await;
}

pub async fn post_tag_changed(
    ctx: &Context,
    data: &Data,
    uuid: &str,
    name: &str,
    old_tag: &PlayerEvent,
    new_tag: &PlayerEvent,
    title: &str,
    changed_by: u64,
) {
    let dashed_uuid = format_uuid_dashed(uuid);
    let ign = ign_line(data, uuid, name).await;
    let old_added = format_mod_added_line(ctx, old_tag).await;
    let new_added = format_mod_added_line(ctx, new_tag).await;
    let username = get_username(ctx, changed_by).await;

    let old_block = format_tag_block(
        old_tag.tag_type.as_deref().unwrap_or(""),
        &format_tag_detail(old_tag),
        "",
        Some(&old_added),
        None,
        false,
    );
    let new_block = format_tag_block(
        new_tag.tag_type.as_deref().unwrap_or(""),
        &format_tag_detail(new_tag),
        "",
        Some(&new_added),
        None,
        false,
    );

    let face = face_attachment(data, uuid).await;
    let container = CreateContainer::new(vec![
        face_section(vec![
            format!("## {EMOTE_EDITTAG} {title}\n{ign}\n"),
            format!("Previous:\n{old_block}"),
        ]),
        CreateContainerComponent::Separator(CreateSeparator::new(true)),
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!("New:\n{new_block}"))),
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "-# {title} by `@{username}`\n-# UUID: {dashed_uuid}"
        ))),
        CreateContainerComponent::Separator(CreateSeparator::new(true)),
    ]);

    send_to_mod_channel(ctx, data, container, vec![face]).await;
}

#[allow(clippy::too_many_arguments)]
pub async fn post_lock_change(
    ctx: &Context,
    data: &Data,
    uuid: &str,
    name: &str,
    locked: bool,
    reason: Option<&str>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    changed_by: u64,
) {
    let dashed_uuid = format_uuid_dashed(uuid);
    let ign = ign_line(data, uuid, name).await;
    let title = if locked {
        format!("## {EMOTE_TAG} Player Locked \u{1F512}\n{ign}")
    } else {
        format!("## {EMOTE_TAG} Player Unlocked \u{1F513}\n{ign}")
    };

    let face = face_attachment(data, uuid).await;
    let username = get_username(ctx, changed_by).await;
    let action = if locked { "Locked" } else { "Unlocked" };

    let mut section_parts = vec![title];
    if let Some(r) = reason {
        section_parts.push(format!("> {}", sanitize_reason(r)));
    }
    if let Some(exp) = expires_at {
        section_parts.push(format!("-# Unlocks <t:{}:R>", exp.timestamp()));
    }
    section_parts.push(format!(
        "-# {} by `@{}`\n-# UUID: {dashed_uuid}",
        action, username
    ));

    let parts = vec![
        face_section(section_parts),
        CreateContainerComponent::Separator(CreateSeparator::new(true)),
    ];

    send_to_mod_channel(ctx, data, CreateContainer::new(parts), vec![face]).await;
}

pub async fn post_key_locked(ctx: &Context, data: &Data, target_id: u64, invoker_id: u64) {
    post_key_change(ctx, data, target_id, invoker_id, true).await;
}

pub async fn post_key_unlocked(ctx: &Context, data: &Data, target_id: u64, invoker_id: u64) {
    post_key_change(ctx, data, target_id, invoker_id, false).await;
}

pub async fn post_access_changed(
    ctx: &Context,
    data: &Data,
    target_id: u64,
    old_rank: AccessRank,
    new_rank: AccessRank,
    invoker_id: u64,
) {
    let invoker = get_username(ctx, invoker_id).await;
    let container = CreateContainer::new(vec![
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "## Access Level Changed\n<@{target_id}>"
        ))),
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "{} \u{2192} {}",
            old_rank.label(),
            new_rank.label()
        ))),
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "-# Changed by `@{invoker}`"
        ))),
        CreateContainerComponent::Separator(CreateSeparator::new(true)),
    ]);

    send_to_mod_channel(ctx, data, container, vec![]).await;
}

pub async fn post_tagging_toggled(
    ctx: &Context,
    data: &Data,
    target_id: u64,
    disabled: bool,
    invoker_id: u64,
) {
    let title = if disabled {
        "Tagging Disabled"
    } else {
        "Tagging Enabled"
    };

    let invoker = get_username(ctx, invoker_id).await;
    let container = CreateContainer::new(vec![
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "## {title}\n<@{target_id}>"
        ))),
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "-# Changed by `@{invoker}`"
        ))),
        CreateContainerComponent::Separator(CreateSeparator::new(true)),
    ]);
    let container = if disabled {
        container.accent_color(COLOR_ERROR)
    } else {
        container
    };

    send_to_mod_channel(ctx, data, container, vec![]).await;
}

/// Staff-log entry for an admin restating the outcome of a settled tag
/// review. Records what moved so the correction can be audited later.
#[allow(clippy::too_many_arguments)]
pub async fn post_review_score_correction(
    ctx: &Context,
    data: &Data,
    target_id: u64,
    invoker_id: u64,
    label: &str,
    count: i64,
    reason: &str,
    before: &database::Member,
    after: &database::Member,
    change: StandingChange,
) {
    let invoker = get_username(ctx, invoker_id).await;
    let mut parts = vec![
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "## Tag Review Score Corrected\n<@{target_id}>"
        ))),
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "**{label}** \u{00D7}{count}\n> {}",
            sanitize_reason(reason)
        ))),
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "Reviews: {} accepted / {} rejected \u{2192} {} accepted / {} rejected\n\
             Verdicts: {} accurate / {} inaccurate / {} bonus \u{2192} {} accurate / {} inaccurate / {} bonus",
            before.accepted_tags,
            before.rejected_tags,
            after.accepted_tags,
            after.rejected_tags,
            before.accurate_verdicts,
            before.incorrect_verdicts,
            before.bonus_verdicts,
            after.accurate_verdicts,
            after.incorrect_verdicts,
            after.bonus_verdicts,
        ))),
    ];
    if let Some(line) = standing_change_line(change) {
        parts.push(CreateContainerComponent::TextDisplay(
            CreateTextDisplay::new(line),
        ));
    }
    parts.push(CreateContainerComponent::TextDisplay(
        CreateTextDisplay::new(format!("-# Corrected by `@{invoker}`")),
    ));
    parts.push(CreateContainerComponent::Separator(CreateSeparator::new(
        true,
    )));
    let container = CreateContainer::new(parts);

    send_to_mod_channel(ctx, data, container, vec![]).await;
}

fn standing_change_line(change: StandingChange) -> Option<String> {
    let describe = |grant: &str, held: Option<bool>| {
        held.map(|held| format!("{grant} {}", if held { "granted" } else { "removed" }))
    };
    let changes: Vec<String> = [
        describe("Voting", change.vote),
        describe("Direct tagging", change.tag),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!changes.is_empty()).then(|| format!("Standing changed: {}.", changes.join(", ")))
}

pub async fn post_strike_issued(ctx: &Context, data: &Data, strike: &database::Strike) {
    let issuer = get_username(ctx, strike.struck_by as u64).await;
    let container = strike_container("Strike Issued", strike, format!("-# Issued by `@{issuer}`"))
        .accent_color(COLOR_ERROR);
    send_to_mod_channel(ctx, data, container, vec![]).await;
}

pub async fn post_strike_revoked(ctx: &Context, data: &Data, strike: &database::Strike) {
    let revoker = match strike.revoked_by {
        Some(id) => get_username(ctx, id as u64).await,
        None => "staff".to_string(),
    };
    let container = strike_container(
        "Strike Revoked",
        strike,
        format!("-# Revoked by `@{revoker}`"),
    );
    send_to_mod_channel(ctx, data, container, vec![]).await;
}

fn strike_container(
    title: &str,
    strike: &database::Strike,
    actor_line: String,
) -> CreateContainer<'static> {
    let duration = match strike.expires_at {
        Some(at) => {
            let days = (at - strike.issued_at).num_days();
            format!("Duration: **{days} days**, until <t:{}:D>", at.timestamp())
        }
        None => "Duration: **No expiration**".to_string(),
    };
    CreateContainer::new(vec![
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "## {title}\n<@{}>",
            strike.discord_id
        ))),
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "> {}\n{duration}",
            sanitize_reason(&strike.reason)
        ))),
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(actor_line)),
        CreateContainerComponent::Separator(CreateSeparator::new(true)),
    ])
}

async fn post_key_change(
    ctx: &Context,
    data: &Data,
    target_id: u64,
    invoker_id: u64,
    locked: bool,
) {
    let (title, action) = if locked {
        ("API Key Locked \u{1F512}", "Locked")
    } else {
        ("API Key Unlocked \u{1F513}", "Unlocked")
    };

    let invoker = get_username(ctx, invoker_id).await;
    let container = CreateContainer::new(vec![
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "## {title}\n<@{target_id}>"
        ))),
        CreateContainerComponent::TextDisplay(CreateTextDisplay::new(format!(
            "-# {action} by `@{invoker}`"
        ))),
        CreateContainerComponent::Separator(CreateSeparator::new(true)),
    ]);
    let container = if locked {
        container.accent_color(COLOR_ERROR)
    } else {
        container
    };

    send_to_mod_channel(ctx, data, container, vec![]).await;
}

#[allow(clippy::too_many_arguments)]
async fn post_tag_to_log(
    ctx: &Context,
    data: &Data,
    uuid: &str,
    ign: &str,
    tag: &PlayerEvent,
    title: &str,
    emote: &str,
    review_url: Option<&str>,
    notice_line: Option<&str>,
) -> Option<MessageId> {
    let dashed_uuid = format_uuid_dashed(uuid);
    let added_line = format_mod_added_line(ctx, tag).await;
    let reviewed_line = format_reviewed_line(ctx, tag.reviewed_by.as_deref()).await;
    let evidence_url = evidence_thread_url(data, uuid).await;
    let face = face_attachment(data, uuid).await;

    let block = format_tag_block(
        tag.tag_type.as_deref().unwrap_or(""),
        &format_tag_detail(tag),
        "",
        Some(&added_line),
        reviewed_line.as_deref(),
        false,
    );

    let footer = tag_footer(&dashed_uuid, review_url, evidence_url.as_deref());
    let container = CreateContainer::new(vec![
        face_section(vec![
            format!("## {emote} {title}\n{ign}\n"),
            block,
            match notice_line {
                Some(line) => format!("{footer}\n{line}"),
                None => footer,
            },
        ]),
        CreateContainerComponent::Separator(CreateSeparator::new(true)),
    ]);

    send_to_mod_channel(ctx, data, container, vec![face]).await
}

async fn send_to_mod_channel(
    ctx: &Context,
    data: &Data,
    container: CreateContainer<'static>,
    files: Vec<CreateAttachment<'static>>,
) -> Option<MessageId> {
    let channel_id = data.mod_channel_id?;
    let message = send_container(ctx, channel_id, container, files, &[]).await;
    if message.is_none() {
        tracing::warn!("Failed to post to mod channel {channel_id}");
    }
    message
}

#[allow(clippy::too_many_arguments)]
async fn post_to_blacklist_channel(
    ctx: &Context,
    data: &Data,
    uuid: &str,
    ign: &str,
    all_tags: &[PlayerEvent],
    title: &str,
    emote: &str,
    mentions: &[UserId],
    review_url: Option<&str>,
) -> Option<MessageId> {
    let channel_id = data.blacklist_channel_id?;
    let dashed_uuid = format_uuid_dashed(uuid);
    let evidence_url = evidence_thread_url(data, uuid).await;

    let face = face_attachment(data, uuid).await;

    let mut tag_texts = vec![];
    for tag in all_tags {
        let added_line = format_added_line(ctx, tag).await;
        let tag_type = tag.tag_type.as_deref().unwrap_or("");
        let indicator = evidence_indicator(tag_type, evidence_url.is_some());

        tag_texts.push(format_tag_block(
            tag_type,
            &format_tag_detail(tag),
            &indicator,
            Some(&added_line),
            None,
            false,
        ));
    }

    let footer = tag_footer(&dashed_uuid, review_url, evidence_url.as_deref());

    let header = format!("## {emote} {title}\n{ign}\n");
    let first_tag = tag_texts.first().cloned().unwrap_or_default();

    let mut parts = vec![face_section(vec![header, first_tag])];
    for tag_text in tag_texts.iter().skip(1) {
        parts.push(CreateContainerComponent::TextDisplay(
            CreateTextDisplay::new(tag_text.clone()),
        ));
    }
    parts.push(CreateContainerComponent::TextDisplay(
        CreateTextDisplay::new(footer),
    ));
    if !mentions.is_empty() {
        let pings = mentions
            .iter()
            .map(|u| format!("<@{}>", u.get()))
            .collect::<Vec<_>>()
            .join(" ");
        parts.push(CreateContainerComponent::TextDisplay(
            CreateTextDisplay::new(pings),
        ));
    }
    parts.push(CreateContainerComponent::Separator(CreateSeparator::new(
        true,
    )));

    send_container(
        ctx,
        channel_id,
        CreateContainer::new(parts),
        vec![face],
        mentions,
    )
    .await
}

async fn send_container(
    ctx: &Context,
    channel_id: ChannelId,
    container: CreateContainer<'static>,
    files: Vec<CreateAttachment<'static>>,
    mentions: &[UserId],
) -> Option<MessageId> {
    match ctx
        .http
        .send_message(
            channel_id.into(),
            files,
            &CreateMessage::new()
                .flags(MessageFlags::IS_COMPONENTS_V2)
                .components(vec![CreateComponent::Container(container)])
                .allowed_mentions(CreateAllowedMentions::new().users(mentions.to_vec())),
        )
        .await
    {
        Ok(msg) => Some(msg.id),
        Err(e) => {
            tracing::error!("Failed to post to channel {}: {}", channel_id, e);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use chrono::{TimeZone, Utc};

    use super::*;

    const AUTHOR: i64 = 42;

    fn tag_event(hide_username: bool) -> PlayerEvent {
        PlayerEvent {
            id: 1,
            uuid: "uuid".to_string(),
            kind: "tag_set".to_string(),
            tag_type: Some("sniper".to_string()),
            reason: Some("keepy".to_string()),
            hide_username: Some(hide_username),
            expires_at: None,
            reviewed_by: None,
            author: Some(AUTHOR),
            displaced_author: None,
            ts: Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
        }
    }

    fn last_line(event: &PlayerEvent, reveal_hidden: bool) -> String {
        let names = HashMap::from([(AUTHOR, "aiden".to_string())]);
        let rendered = render_history_entry(event, &[], &names, reveal_hidden);
        rendered.lines().last().unwrap().to_string()
    }

    #[test]
    fn ign_shows_whatever_is_known_about_the_player() {
        let ign = |player: serde_json::Value, snapshot| {
            format_ign("aiden", rank_label(&player).as_deref(), snapshot)
        };
        let snapshot = Some(PlayerSnapshot {
            star: 52,
            fkdr: 5.3,
        });
        let mvp = serde_json::json!({"newPackageRank": "MVP_PLUS", "rankPlusColor": "BLACK"});
        let unranked = serde_json::json!({});
        assert_eq!(
            ign(mvp.clone(), snapshot),
            "IGN - `[52\u{272B}] [MVP+]` **`aiden`** `(5.30 fkdr)`"
        );
        assert_eq!(ign(mvp, None), "IGN - `[MVP+]` **`aiden`**");
        assert_eq!(
            ign(unranked.clone(), snapshot),
            "IGN - `[52\u{272B}]` **`aiden`** `(5.30 fkdr)`"
        );
        assert_eq!(ign(unranked, None), "IGN - `aiden`");
    }

    #[test]
    fn hidden_entry_reveals_author_to_staff() {
        assert_eq!(
            last_line(&tag_event(true), true),
            "> -# \\- Added by **`@aiden`** (hidden) <t:1700000000:R>"
        );
    }

    #[test]
    fn hidden_entry_omits_author_for_members() {
        assert_eq!(
            last_line(&tag_event(true), false),
            "> -# \\- <t:1700000000:R>"
        );
    }

    #[test]
    fn visible_entry_shows_author_to_everyone() {
        let expected = "> -# \\- Added by **`@aiden`** <t:1700000000:R>";
        assert_eq!(last_line(&tag_event(false), true), expected);
        assert_eq!(last_line(&tag_event(false), false), expected);
    }

    #[test]
    fn recent_history_offers_the_rest_only_when_it_is_cut() {
        let item = |entries: Vec<String>, total| {
            serde_json::to_string(&history_item("uuid", entries, total)).unwrap()
        };
        assert_eq!(item(vec![], 0), "null");
        assert!(!item(vec!["a".into()], 1).contains("Full History"));
        assert!(item(vec!["a".into()], 9).contains("Full History"));
        let long = item(vec!["a".repeat(1500), "b".repeat(1500)], 2);
        assert!(
            long.contains("Full History") && !long.contains('b'.to_string().repeat(9).as_str())
        );
    }
}
