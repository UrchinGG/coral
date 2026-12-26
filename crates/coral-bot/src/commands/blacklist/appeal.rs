use std::time::Duration;

use blacklist::{REPLAYS_NEEDED, lookup as lookup_tag};
use database::{
    AccountRepository, BlacklistRepository, PendingTagNotice, PlayerEvent, TagNoticeRepository,
};
use serenity::all::*;

use crate::framework::Data;
use crate::utils::format_uuid_dashed;

pub const TICKET_URL: &str = "https://discord.com/channels/1339318572069158962/1563910345532113027";

/// Grace period so a tag removed shortly after being added never reaches the player.
const NOTICE_DELAY: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
struct NoticeDelivery {
    /// Members who got their DM.
    dmed: Vec<UserId>,
    queued: Vec<UserId>,
}

impl NoticeDelivery {
    fn no_owner(&self) -> bool {
        self.dmed.is_empty() && self.queued.is_empty()
    }

    /// Staff-log summary, so mods can see whether the tagged player heard about
    /// it and which accounts were reached.
    fn log_line(&self) -> String {
        if self.no_owner() {
            return "-# Player notice: not registered with Urchin, nothing sent".to_string();
        }

        let mut lines = Vec::new();
        if !self.dmed.is_empty() {
            lines.push(format!(
                "-# Player notice: DM delivered to {}",
                mentions(&self.dmed)
            ));
        }
        if !self.queued.is_empty() {
            lines.push(format!(
                "-# Player notice: DMs closed for {}, queued for next command",
                mentions(&self.queued)
            ));
        }
        lines.join("\n")
    }
}

fn mentions(ids: &[UserId]) -> String {
    ids.iter()
        .map(|id| format!("<@{id}>"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn tag_label(tag_type: &str) -> String {
    lookup_tag(tag_type)
        .map(|d| d.display_name.to_string())
        .unwrap_or_else(|| tag_type.to_string())
}

fn reason_text(tag: &PlayerEvent) -> String {
    let reason = tag.reason.as_deref().unwrap_or("").trim();
    if reason.is_empty() {
        "No reason provided".to_string()
    } else {
        reason.replace('`', "'")
    }
}

fn appeal_body(
    user_id: UserId,
    username: &str,
    uuid: &str,
    detail: &str,
    previous: Option<&str>,
) -> String {
    let opening = match previous {
        None => format!(
            "This message is to inform you that your account `{username}` (`{uuid}`) has been \
             placed on the Urchin Blacklist Network for `{detail}`."
        ),
        Some(previous) => format!(
            "This message is to inform you that the tag on your account `{username}` (`{uuid}`) \
             on the Urchin Blacklist Network has been changed from `{previous}` to `{detail}`."
        ),
    };
    format!(
        "Dear <@{user}>,\n\
         {opening}\n\n\
         If you believe this tag is false, please file an appeal immediately.\n\n\
         **How to File an Appeal**:\n\
         1. Access our official ticket system via Discord at {TICKET_URL}.\n\
         2. Select **Tag** from the menu.\n\
         3. Provide relevant details, documentation, or context supporting your request for \
         removal or adjustment.\n\n\
         We apologise for any disruption this notice may cause. Our goal remains the preservation \
         of accuracy of tags, and we appreciate your cooperation throughout this process.",
        user = user_id.get(),
    )
}

fn notifiable_type(tag: &PlayerEvent) -> Option<&str> {
    // Replays Needed is a request for footage, not an accusation to appeal.
    tag.tag_type
        .as_deref()
        .filter(|tag_type| *tag_type != REPLAYS_NEEDED.name)
}

/// Staff-log line written when the tag is posted, before the delayed notice goes out.
pub fn pending_log_line(tag: &PlayerEvent) -> &'static str {
    if notifiable_type(tag).is_some() {
        "-# Player notice: sending in 5 minutes unless the tag is removed"
    } else {
        "-# Player notice: not sent for this tag type"
    }
}

/// DMs the tagged player after [`NOTICE_DELAY`] if the tag is still active, then
/// replies to the staff-log post with who was reached.
// ponytail: in-memory timer, a bot restart inside the window drops the notice; persist it if restarts mid-window matter
pub fn schedule_notice(
    ctx: Context,
    data: Data,
    uuid: String,
    username: String,
    tag: PlayerEvent,
    previous: Option<PlayerEvent>,
    log_message: Option<MessageId>,
) {
    if notifiable_type(&tag).is_none() {
        return;
    }
    // a previous tag overwritten inside its own window never reached the player,
    // so this notice reads as a new tag rather than a change
    let previous = previous.filter(|prev| {
        (tag.ts - prev.ts)
            .to_std()
            .is_ok_and(|age| age >= NOTICE_DELAY)
    });
    tokio::spawn(async move {
        tokio::time::sleep(NOTICE_DELAY).await;
        let active = match BlacklistRepository::new(data.db.pool())
            .get_active_tags(&uuid)
            .await
        {
            Ok(active) => active,
            Err(e) => {
                tracing::error!("Failed to check tag {} before notice: {e}", tag.id);
                return;
            }
        };
        // an edit replaces the row but keeps its ts, so match on ts to follow edits;
        // removals and real overwrites (which schedule their own notice) leave no match
        let Some(current) = active.iter().find(|t| t.ts == tag.ts) else {
            return;
        };
        let Some(tag_type) = notifiable_type(current) else {
            return;
        };
        let delivery = notify_tagged_player(
            &ctx,
            &data,
            &uuid,
            &username,
            tag_type,
            current,
            previous.as_ref(),
        )
        .await;
        if let (Some(channel_id), Some(message_id)) = (data.mod_channel_id, log_message) {
            reply_with_delivery(&ctx, channel_id, message_id, &delivery).await;
        }
    });
}

async fn reply_with_delivery(
    ctx: &Context,
    channel_id: ChannelId,
    message_id: MessageId,
    delivery: &NoticeDelivery,
) {
    let message = CreateMessage::new()
        .content(delivery.log_line())
        .allowed_mentions(CreateAllowedMentions::new())
        .reference_message(
            MessageReference::new(MessageReferenceKind::Default, channel_id.into())
                .message_id(message_id),
        );
    if let Err(e) = ctx
        .http
        .send_message(channel_id.into(), Vec::new(), &message)
        .await
    {
        tracing::warn!("Failed to post tag notice result to {channel_id}: {e}");
    }
}

async fn notify_tagged_player(
    ctx: &Context,
    data: &Data,
    uuid: &str,
    username: &str,
    tag_type: &str,
    tag: &PlayerEvent,
    previous: Option<&PlayerEvent>,
) -> NoticeDelivery {
    let pool = data.db.pool();
    let owners = match AccountRepository::new(pool).owner_discord_ids(uuid).await {
        Ok(owners) => owners,
        Err(e) => {
            tracing::error!("Failed to look up owners of {uuid} for tag notice: {e}");
            Vec::new()
        }
    };

    let dashed_uuid = format_uuid_dashed(uuid);
    let reason = reason_text(tag);
    let detail = format!("{} - {}", tag_label(tag_type), reason);
    let previous_detail = previous.and_then(|prev| {
        prev.tag_type
            .as_deref()
            .map(|t| format!("{} - {}", tag_label(t), reason_text(prev)))
    });

    let mut delivery = NoticeDelivery::default();
    for owner in owners {
        let user_id = UserId::new(owner as u64);

        if send_dm(
            ctx,
            user_id,
            &appeal_body(
                user_id,
                username,
                &dashed_uuid,
                &detail,
                previous_detail.as_deref(),
            ),
        )
        .await
        {
            delivery.dmed.push(user_id);
            continue;
        }

        if let Err(e) = TagNoticeRepository::new(pool)
            .queue(owner, uuid, username, tag_type, &reason)
            .await
        {
            tracing::error!("Failed to queue tag notice for {owner}: {e}");
        }
        delivery.queued.push(user_id);
    }
    delivery
}

pub(crate) async fn send_dm(ctx: &Context, user_id: UserId, content: &str) -> bool {
    let channel = match user_id.create_dm_channel(&ctx.http).await {
        Ok(channel) => channel,
        Err(e) => {
            tracing::info!("Could not open DM channel with {user_id}: {e}");
            return false;
        }
    };
    match ctx
        .http
        .send_message(
            channel.id.into(),
            Vec::new(),
            &CreateMessage::new().content(content.to_string()),
        )
        .await
    {
        Ok(_) => true,
        Err(e) => {
            tracing::info!("Could not send DM to {user_id}: {e}");
            false
        }
    }
}

/// Ephemeral one-time notice for tags applied while the user was unreachable.
/// The caller must call [`mark_notice_delivered`] once the message lands so the
/// notice is only ever shown once.
pub async fn pending_notice(
    data: &Data,
    user_id: UserId,
) -> Option<(Vec<i64>, Vec<CreateComponent<'static>>)> {
    let notices = match TagNoticeRepository::new(data.db.pool())
        .list_pending(user_id.get() as i64)
        .await
    {
        Ok(notices) if !notices.is_empty() => notices,
        Ok(_) => return None,
        Err(e) => {
            tracing::error!("Failed to load tag notices for {user_id}: {e}");
            return None;
        }
    };
    let ids = notices.iter().map(|n| n.id).collect();
    Some((ids, notice_view(&notices)))
}

pub async fn mark_notice_delivered(data: &Data, ids: &[i64]) {
    if let Err(e) = TagNoticeRepository::new(data.db.pool())
        .mark_delivered(ids)
        .await
    {
        tracing::error!("Failed to mark tag notices {ids:?} delivered: {e}");
    }
}

fn notice_view(notices: &[PendingTagNotice]) -> Vec<CreateComponent<'static>> {
    let mut lines = vec![
        "## You were tagged".to_string(),
        "Since you last used the bot, the following account(s) of yours were placed on the \
         Urchin Blacklist Network."
            .to_string(),
    ];
    for notice in notices {
        lines.push(format!(
            "- `{}` (`{}`) - `{} - {}` <t:{}:R>",
            notice.username,
            format_uuid_dashed(&notice.uuid),
            tag_label(&notice.tag_type),
            notice.reason.replace('`', "'"),
            notice.created_at.timestamp(),
        ));
    }
    lines.push(format!(
        "If you believe a tag is false, file an appeal via our ticket system at {TICKET_URL}, \
         select **Tag** from the menu, and provide any supporting details."
    ));

    vec![CreateComponent::Container(CreateContainer::new(vec![
        crate::utils::text(lines.join("\n")),
    ]))]
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "069a79f4-44e9-4726-a5be-fca90e38aaf5";

    #[test]
    fn new_tag_body_says_placed() {
        let body = appeal_body(UserId::new(1), "Notch", UUID, "Sniper - closet", None);
        assert!(
            body.contains("has been placed on the Urchin Blacklist Network for `Sniper - closet`")
        );
        assert!(!body.contains("changed from"));
    }

    #[test]
    fn overwritten_tag_body_names_both_tags() {
        let body = appeal_body(
            UserId::new(1),
            "Notch",
            UUID,
            "Blatant Cheater - fly",
            Some("Sniper - closet"),
        );
        assert!(body.contains("changed from `Sniper - closet` to `Blatant Cheater - fly`"));
        assert!(!body.contains("has been placed"));
        assert!(body.contains(TICKET_URL));
    }
}
