use std::time::Duration;

use anyhow::Result;
use serenity::all::*;

use database::{
    BlacklistRepository, DeveloperKey, DeveloperKeyRepository, Member, MemberRepository,
    StrikeRepository,
};

use crate::{
    framework::{AccessRank, AccessRankExt, Data},
    interact::{self, section_text},
    utils::{
        collapsible, format_number, generate_api_key, item_text, resolve_username_or_fetch,
        separator, standing_view, text,
    },
};

const PERSONAL_LIMIT: u32 = 600;
const NAME_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

pub fn register() -> CreateCommand<'static> {
    CreateCommand::new("dashboard").description("View your account dashboard and settings")
}

pub async fn run(ctx: &Context, command: &CommandInteraction, data: &Data) -> Result<()> {
    let member = ensure_member_with_key(data, command.user.id.get() as i64).await?;
    let components = build_dashboard_view(&member, data).await;

    command
        .create_response(
            &ctx.http,
            CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                    .components(components),
            ),
        )
        .await?;
    Ok(())
}

pub async fn ensure_member_with_key(data: &Data, discord_id: i64) -> Result<Member> {
    let repo = MemberRepository::new(data.db.pool());
    let mut member = match repo.get_by_discord_id(discord_id).await? {
        Some(m) => m,
        None => repo.create(discord_id).await?,
    };
    if member.api_key.is_none() {
        let key = generate_api_key();
        repo.set_api_key(discord_id, &key).await?;
        member.api_key = Some(key);
    }
    Ok(member)
}

pub async fn handle_regenerate_key(
    ctx: &Context,
    component: &ComponentInteraction,
    _data: &Data,
) -> Result<()> {
    let view = vec![CreateComponent::Container(CreateContainer::new(vec![
        text("## Regenerate Personal Key"),
        separator(),
        text("Are you sure? Your previous key will stop working."),
        CreateContainerComponent::ActionRow(CreateActionRow::buttons(vec![
            CreateButton::new("confirm_regenerate_key")
                .label("Confirm")
                .style(ButtonStyle::Danger),
        ])),
    ]))];
    component
        .create_response(
            &ctx.http,
            CreateInteractionResponse::UpdateMessage(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2)
                    .components(view),
            ),
        )
        .await?;
    Ok(())
}

pub async fn handle_confirm_regenerate_key(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let discord_id = component.user.id.get() as i64;
    let repo = MemberRepository::new(data.db.pool());
    let Some(mut member) = repo.get_by_discord_id(discord_id).await? else {
        return interact::send_component_error(ctx, component, "Error", "You are not registered.")
            .await;
    };

    if member.key_locked {
        return interact::send_component_error(ctx, component, "Error", "Your API key is locked.")
            .await;
    }
    let new_key = generate_api_key();
    repo.set_api_key(discord_id, &new_key).await?;
    member.api_key = Some(new_key);

    let components = build_dashboard_view(&member, data).await;
    interact::update_message(ctx, component, components).await
}

pub async fn handle_regenerate_dev_key(
    ctx: &Context,
    component: &ComponentInteraction,
    _data: &Data,
) -> Result<()> {
    let view = vec![CreateComponent::Container(CreateContainer::new(vec![
        text("## Regenerate Developer Key"),
        separator(),
        text("Are you sure? Your previous developer key will stop working."),
        CreateContainerComponent::ActionRow(CreateActionRow::buttons(vec![
            CreateButton::new("confirm_regenerate_dev_key")
                .label("Confirm")
                .style(ButtonStyle::Danger),
        ])),
    ]))];
    component
        .create_response(
            &ctx.http,
            CreateInteractionResponse::UpdateMessage(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2)
                    .components(view),
            ),
        )
        .await?;
    Ok(())
}

pub async fn handle_confirm_regenerate_dev_key(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let discord_id = component.user.id.get() as i64;
    let member_repo = MemberRepository::new(data.db.pool());
    let dev_repo = DeveloperKeyRepository::new(data.db.pool());
    let Some(member) = member_repo.get_by_discord_id(discord_id).await? else {
        return interact::send_component_error(ctx, component, "Error", "You are not registered.")
            .await;
    };

    let Some(dev_key) = dev_repo.get_by_member_id(member.id).await? else {
        return interact::send_component_error(
            ctx,
            component,
            "Error",
            "You don't have a developer key.",
        )
        .await;
    };
    if dev_key.locked {
        return interact::send_component_error(
            ctx,
            component,
            "Error",
            "Your developer key is locked.",
        )
        .await;
    }
    dev_repo.set_api_key(member.id, &generate_api_key()).await?;

    let components = build_dashboard_view(&member, data).await;
    interact::update_message(ctx, component, components).await
}

pub(crate) async fn build_dashboard_view(
    member: &database::Member,
    data: &Data,
) -> Vec<CreateComponent<'static>> {
    let discord_id = member.discord_id as u64;
    let rank = AccessRank::of(data, discord_id, Some(member));
    let membership = format!(
        "-# {} · Registered <t:{}:D>",
        rank.label(),
        member.join_date.timestamp()
    );
    let mut parts: Vec<CreateContainerComponent> = vec![text("## Dashboard")];
    parts.push(separator());
    match &member.uuid {
        Some(uuid) => {
            // The reply is not deferred: a slow name lookup shows the UUID instead.
            let username =
                tokio::time::timeout(NAME_LOOKUP_TIMEOUT, resolve_username_or_fetch(uuid, data))
                    .await
                    .ok()
                    .flatten();
            let name = username.as_deref().unwrap_or(uuid);
            parts.push(CreateContainerComponent::Section(CreateSection::new(
                vec![section_text(&format!(
                    "### Account\n**{name}**\n-# {uuid}\n{membership}"
                ))],
                CreateSectionAccessory::Button(
                    CreateButton::new(format!("dashboard_accounts:{discord_id}"))
                        .label("Manage")
                        .style(ButtonStyle::Secondary),
                ),
            )));
        }
        None => {
            parts.push(CreateContainerComponent::Section(CreateSection::new(
                vec![section_text(&format!(
                    "### Account\nNo account linked.\n{membership}"
                ))],
                CreateSectionAccessory::Button(
                    CreateButton::new(format!("dashboard_accounts:{discord_id}"))
                        .label("Link Account")
                        .style(ButtonStyle::Primary),
                ),
            )));
        }
    }

    let dev_key = DeveloperKeyRepository::new(data.db.pool())
        .get_by_member_id(member.id)
        .await
        .ok()
        .flatten();
    let active_tags = BlacklistRepository::new(data.db.pool())
        .tag_outcomes(member.discord_id, None)
        .await
        .map(|o| o.active)
        .unwrap_or(0);
    let rules = crate::utils::standing::display_rules(data).await;
    let mut items = vec![
        personal_key_item(member),
        developer_key_item(dev_key.as_ref()),
        standing_view::standing_item(member, active_tags, rank, &rules),
    ];
    if rank < AccessRank::Helper {
        let strikes = StrikeRepository::new(data.db.pool())
            .list_for_member(member.discord_id)
            .await
            .unwrap_or_default();
        items.extend(standing_view::active_strikes_item(&strikes, &rules));
    }

    parts.push(collapsible(items));
    parts.push(CreateContainerComponent::ActionRow(
        CreateActionRow::buttons(vec![
            CreateButton::new("help_button")
                .label("Help & Setup Guide")
                .style(ButtonStyle::Secondary),
            CreateButton::new("guild_notifs")
                .label("Guild Notifications")
                .style(ButtonStyle::Secondary),
        ]),
    ));

    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

fn personal_key_item(member: &Member) -> CreateCollapsibleItem<'static> {
    let (status, shown) = match (&member.api_key, member.key_locked) {
        (_, true) => ("Locked", "Locked".to_string()),
        (Some(key), _) => ("Active", format!("Click to reveal\n||```{key}```||")),
        (None, _) => ("None", "None".to_string()),
    };
    CreateCollapsibleItem::new(
        "Personal Key",
        vec![
            key_section(&shown, "regenerate_key", member.key_locked),
            item_text(format!(
                "-# {} requests · {PERSONAL_LIMIT} req/5min",
                format_number(member.request_count as u64),
            )),
        ],
    )
    .description(status)
}

fn key_section(
    shown: &str,
    regenerate_id: &'static str,
    locked: bool,
) -> CreateCollapsibleItemComponent<'static> {
    CreateCollapsibleItemComponent::Section(CreateSection::new(
        vec![section_text(shown)],
        CreateSectionAccessory::Button(
            CreateButton::new(regenerate_id)
                .label("Regenerate")
                .style(ButtonStyle::Secondary)
                .disabled(locked),
        ),
    ))
}

fn developer_key_item(dev_key: Option<&DeveloperKey>) -> CreateCollapsibleItem<'static> {
    const LABEL: &str = "Developer Key";
    let Some(key) = dev_key else {
        return CreateCollapsibleItem::new(
            LABEL,
            vec![item_text(
                "Need access to extended data or private endpoints?\n\
                 Open a ticket to request a developer key with custom permissions.",
            )],
        )
        .description("None");
    };
    let shown = if key.locked {
        "Locked".to_string()
    } else {
        format!("Click to reveal\n||```{}```||", key.api_key)
    };
    let permissions: Vec<&str> = database::permissions::ALL
        .iter()
        .filter(|&&p| key.permissions & p != 0)
        .map(|&p| database::permissions::label(p))
        .collect();
    let permissions = if permissions.is_empty() {
        "None".to_string()
    } else {
        permissions.join(", ")
    };
    CreateCollapsibleItem::new(
        LABEL,
        vec![
            key_section(&shown, "regenerate_dev_key", key.locked),
            item_text(format!(
                "-# {} requests · {} req/5min · {permissions}",
                format_number(key.request_count as u64),
                format_number(key.rate_limit as u64),
            )),
        ],
    )
    .description(if key.locked { "Locked" } else { "Active" })
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::utils::component_limits::assert_sendable;

    fn boxed(item: CreateCollapsibleItem<'static>) -> [CreateComponent<'static>; 1] {
        [CreateComponent::Container(CreateContainer::new(vec![
            collapsible(vec![item]),
        ]))]
    }

    #[test]
    fn a_developer_key_fits_discords_limits() {
        let mut key = DeveloperKey {
            id: 1,
            member_id: 1,
            api_key: "secret".into(),
            label: "Developer Key".into(),
            permissions: database::permissions::ALL.iter().fold(0, |all, p| all | p),
            rate_limit: 600,
            request_count: 12,
            locked: false,
            created_at: Utc::now(),
        };
        let shown = |key: &DeveloperKey| {
            let view = boxed(developer_key_item(Some(key)));
            assert_sendable(&view);
            serde_json::to_string(&view).unwrap()
        };
        assert!(shown(&key).contains("secret"));
        key.locked = true;
        assert!(!shown(&key).contains("secret"));
        assert_sendable(&boxed(developer_key_item(None)));
    }
}
