use anyhow::{Result, anyhow};
use serde_json::json;
use serenity::all::*;

use database::{
    DeveloperKey, DeveloperKeyRepository, Member, MemberRepository, ReviewRules, Strike,
    StrikeRepository, permissions,
};

use crate::api::{ApiError, LinkProof, LinkRefusal};
use crate::{
    audit,
    commands::blacklist::channel,
    framework::{AccessRank, AccessRankExt, Data},
    interact,
    utils::{
        collapsible, format_number, generate_api_key, item_row, item_text, resolve_username,
        separator, standing_view, text,
    },
};

const NEW_DEV_KEY_LABEL: &str = "Developer Key";
const NEW_DEV_KEY_PERMISSIONS: i64 = 0;
const NEW_DEV_KEY_RATE_LIMIT: i32 = 600;
const LICENSE_ACTIVE: &str = "active";
const LICENSE_INACTIVE: &str = "inactive";
const VERIFIED_LINK_ACTION: &str = "link_member";
const FORCED_LINK_ACTION: &str = "force_link_member";

pub fn register() -> CreateCommand<'static> {
    CreateCommand::new("manage")
        .description("Open the user management panel")
        .add_option(
            CreateCommandOption::new(CommandOptionType::User, "user", "Target user").required(true),
        )
}

pub async fn run(ctx: &Context, command: &CommandInteraction, data: &Data) -> Result<()> {
    let invoker_id = command.user.id.get();
    let repo = MemberRepository::new(data.db.pool());
    let invoker = repo.get_by_discord_id(invoker_id as i64).await?;
    let mut invoker_rank = AccessRank::of(data, invoker_id, invoker.as_ref());
    if data.is_owner(invoker_id) {
        invoker_rank = AccessRank::Owner;
    }
    if invoker_rank < AccessRank::Moderator {
        return interact::send_error(
            ctx,
            command,
            "Error",
            "You don't have permission to use this command",
        )
        .await;
    }
    let target_id = command
        .data
        .options
        .first()
        .and_then(|o| match &o.value {
            CommandDataOptionValue::User(id) => Some(id.get()),
            _ => None,
        })
        .ok_or_else(|| anyhow!("Missing user"))?;

    let components = build_main_view(data, invoker_id, invoker_rank, target_id, None).await;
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

/// The folded sections, so a redraw can keep the one whose button was pressed open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    PersonalKey,
    DeveloperKey,
    Standing,
    Strikes,
    License,
    Sync,
}

struct Panel {
    target_id: u64,
    invoker_id: u64,
    invoker_rank: AccessRank,
    target_rank: AccessRank,
    member: Option<MemberPanel>,
    license_status: Option<String>,
}

struct MemberPanel {
    member: Member,
    username: Option<String>,
    dev_key: Option<DeveloperKey>,
    active_tags: i64,
    rules: ReviewRules,
    strikes: Vec<Strike>,
}

pub(crate) async fn build_main_view(
    data: &Data,
    invoker_id: u64,
    invoker_rank: AccessRank,
    target_id: u64,
    open: Option<Section>,
) -> Vec<CreateComponent<'static>> {
    load_panel(data, invoker_id, invoker_rank, target_id)
        .await
        .view(open)
}

async fn load_panel(
    data: &Data,
    invoker_id: u64,
    invoker_rank: AccessRank,
    target_id: u64,
) -> Panel {
    let pool = data.db.pool();
    let target = MemberRepository::new(pool)
        .get_by_discord_id(target_id as i64)
        .await
        .ok()
        .flatten();
    let target_rank = AccessRank::of(data, target_id, target.as_ref());
    let owner = invoker_rank >= AccessRank::Owner;
    let member = match target {
        Some(member) => Some(MemberPanel {
            username: match &member.uuid {
                Some(uuid) => resolve_username(uuid, data).await,
                None => None,
            },
            dev_key: if owner {
                DeveloperKeyRepository::new(pool)
                    .get_by_member_id(member.id)
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            },
            active_tags: database::BlacklistRepository::new(pool)
                .tag_outcomes(member.discord_id, None)
                .await
                .map(|o| o.active)
                .unwrap_or(0),
            rules: crate::utils::standing::display_rules(data).await,
            strikes: StrikeRepository::new(pool)
                .list_for_member(member.discord_id)
                .await
                .unwrap_or_default(),
            member,
        }),
        None => None,
    };
    let license_status = if owner {
        database::starfish::StarfishRepository::new(pool)
            .get_user_by_discord_id(target_id as i64)
            .await
            .ok()
            .flatten()
            .map(|user| user.license_status)
    } else {
        None
    };
    Panel {
        target_id,
        invoker_id,
        invoker_rank,
        target_rank,
        member,
        license_status,
    }
}

impl Panel {
    fn owner(&self) -> bool {
        self.invoker_rank >= AccessRank::Owner
    }

    fn can_modify(&self) -> bool {
        self.owner() || self.invoker_rank > self.target_rank
    }

    fn button(
        &self,
        action: &str,
        label: &'static str,
        style: ButtonStyle,
    ) -> CreateButton<'static> {
        CreateButton::new(self.id(action)).label(label).style(style)
    }

    fn id(&self, action: &str) -> String {
        format!("manage_{action}:{}", self.target_id)
    }

    fn view(&self, open: Option<Section>) -> Vec<CreateComponent<'static>> {
        let mut parts = vec![
            text(format!("## User Management — <@{}>", self.target_id)),
            self.account_section(),
        ];
        if self.owner() {
            parts.push(CreateContainerComponent::ActionRow(
                CreateActionRow::buttons(vec![self.button(
                    "transfer",
                    "Transfer Data",
                    ButtonStyle::Secondary,
                )]),
            ));
        }
        if self.member.is_some() {
            parts.push(CreateContainerComponent::ActionRow(
                CreateActionRow::SelectMenu(self.access_select()),
            ));
        }
        let items: Vec<CreateCollapsibleItem> = self
            .sections()
            .into_iter()
            .map(|(section, item)| item.expanded(open == Some(section)))
            .collect();
        if !items.is_empty() {
            parts.push(collapsible(items));
        }
        vec![CreateComponent::Container(CreateContainer::new(parts))]
    }

    fn account_section(&self) -> CreateContainerComponent<'static> {
        let (body, button) = match &self.member {
            Some(MemberPanel {
                member, username, ..
            }) => {
                let account = match &member.uuid {
                    Some(uuid) => {
                        format!("**{}**\n-# {uuid}", username.as_deref().unwrap_or(uuid))
                    }
                    None => "No account linked".to_string(),
                };
                let body = format!(
                    "### Account\n{account}\n-# {} · Registered <t:{}:D>",
                    self.target_rank.label(),
                    member.join_date.timestamp()
                );
                let button = self.button("accounts", "Accounts", ButtonStyle::Secondary);
                (body, button)
            }
            None => (
                "### Account\nNot registered".to_string(),
                self.button("register", "Register", ButtonStyle::Primary),
            ),
        };
        CreateContainerComponent::Section(CreateSection::new(
            vec![interact::section_text(&body)],
            CreateSectionAccessory::Button(button.disabled(!self.can_modify())),
        ))
    }

    fn access_select(&self) -> CreateSelectMenu<'static> {
        let options = access_level_options(self.invoker_rank, self.target_rank);
        let disabled = !self.can_modify() || options.is_empty();
        let options = if options.is_empty() {
            vec![CreateSelectMenuOption::new(
                self.target_rank.label(),
                "noop",
            )]
        } else {
            options
        };
        CreateSelectMenu::new(
            self.id("access_select"),
            CreateSelectMenuKind::String {
                options: options.into(),
            },
        )
        .placeholder(self.target_rank.label())
        .disabled(disabled)
    }

    fn sections(&self) -> Vec<(Section, CreateCollapsibleItem<'static>)> {
        let mut items = Vec::new();
        if let Some(panel) = &self.member {
            items.push((Section::PersonalKey, self.personal_key(&panel.member)));
            if self.owner() {
                items.push((
                    Section::DeveloperKey,
                    self.developer_key(panel.dev_key.as_ref()),
                ));
            }
            items.push((Section::Standing, self.standing(panel)));
            items.push((
                Section::Strikes,
                super::strike_list::summary_item(self.target_id, &panel.strikes),
            ));
        }
        if self.owner() {
            items.push((Section::License, self.license()));
            if let Some(panel) = &self.member {
                items.push((Section::Sync, self.sync_settings(&panel.member)));
            }
        }
        items
    }

    fn personal_key(&self, member: &Member) -> CreateCollapsibleItem<'static> {
        let status = if member.key_locked {
            "Locked"
        } else if member.api_key.is_some() {
            "Active"
        } else {
            "None"
        };
        let mut buttons = Vec::new();
        if self.owner() && member.api_key.is_some() {
            buttons.push(self.button("show_key", "Show Key", ButtonStyle::Secondary));
        }
        let lock = if member.key_locked {
            self.button("unlock", "Unlock", ButtonStyle::Success)
        } else {
            self.button("lock", "Lock", ButtonStyle::Danger)
        };
        buttons.push(lock.disabled(!self.can_modify()));
        CreateCollapsibleItem::new(
            "Personal Key",
            vec![
                item_text(format!(
                    "-# {} requests",
                    format_number(member.request_count as u64)
                )),
                item_row(CreateActionRow::buttons(buttons)),
            ],
        )
        .description(status)
    }

    fn developer_key(&self, key: Option<&DeveloperKey>) -> CreateCollapsibleItem<'static> {
        let Some(key) = key else {
            let create = self.button("create_dev", "Create Dev Key", ButtonStyle::Primary);
            return CreateCollapsibleItem::new(
                "Developer Key",
                vec![item_row(CreateActionRow::buttons(vec![create]))],
            )
            .description("None");
        };
        let granted: Vec<&str> = permissions::ALL
            .iter()
            .filter(|&&p| key.permissions & p != 0)
            .map(|&p| permissions::label(p))
            .collect();
        let granted = if granted.is_empty() {
            "None".to_string()
        } else {
            granted.join(", ")
        };
        let lock = if key.locked {
            CreateMenuActionItem::new("Unlock key", self.id("unlock_dev"))
        } else {
            CreateMenuActionItem::new("Lock key", self.id("lock_dev"))
                .style(MenuActionItemStyle::Danger)
        };
        let delete = CreateMenuActionItem::new("Delete key", self.id("delete_dev"))
            .style(MenuActionItemStyle::Danger);
        let options: Vec<CreateSelectMenuOption> = permissions::ALL
            .iter()
            .map(|&p| {
                CreateSelectMenuOption::new(permissions::label(p), p.to_string())
                    .default_selection(key.permissions & p != 0)
            })
            .collect();
        CreateCollapsibleItem::new(
            "Developer Key",
            vec![
                item_text(format!(
                    "-# {} requests · {} req/5min · {granted}",
                    format_number(key.request_count as u64),
                    format_number(key.rate_limit as u64),
                )),
                item_row(CreateActionRow::buttons_with_overflow(
                    vec![
                        self.button("show_dev_key", "Show Key", ButtonStyle::Secondary),
                        self.button("dev_rate_limit", "Rate Limit", ButtonStyle::Secondary),
                    ],
                    careful(vec![lock, delete]),
                )),
                item_row(CreateActionRow::SelectMenu(
                    CreateSelectMenu::new(
                        self.id("dev_perms"),
                        CreateSelectMenuKind::String {
                            options: options.into(),
                        },
                    )
                    .placeholder("Permissions")
                    .max_values(permissions::ALL.len() as u8)
                    .min_values(0),
                )),
            ],
        )
        .description(if key.locked { "Locked" } else { "Active" })
    }

    fn standing(&self, panel: &MemberPanel) -> CreateCollapsibleItem<'static> {
        let mut buttons = Vec::new();
        if self.invoker_rank >= AccessRank::Admin {
            buttons.push(
                self.button("reviews", "Tag Reviews", ButtonStyle::Secondary)
                    .disabled(!super::review_scores::can_correct(
                        self.invoker_id,
                        self.invoker_rank,
                        self.target_id,
                        self.target_rank,
                    )),
            );
        }
        if self.invoker_rank >= AccessRank::Helper && self.can_modify() {
            buttons.push(if panel.member.tagging_disabled {
                self.button("toggle_tagging", "Enable Tagging", ButtonStyle::Success)
            } else {
                self.button("toggle_tagging", "Disable Tagging", ButtonStyle::Danger)
            });
        }
        standing_view::managed_standing_item(
            &panel.member,
            panel.active_tags,
            self.target_rank,
            &panel.rules,
            buttons,
        )
    }

    fn license(&self) -> CreateCollapsibleItem<'static> {
        let status = match self.license_status.as_deref() {
            Some(LICENSE_ACTIVE) => "Active",
            Some(_) => "Inactive",
            None => "No Starfish account",
        };
        let row = if status == "Active" {
            let revoke = CreateMenuActionItem::new("Revoke license", self.id("sf_revoke"))
                .style(MenuActionItemStyle::Danger);
            CreateActionRow::buttons_with_overflow(vec![], careful(vec![revoke]))
        } else {
            CreateActionRow::buttons(vec![self.button(
                "sf_grant",
                "Grant License",
                ButtonStyle::Success,
            )])
        };
        CreateCollapsibleItem::new("Starfish License", vec![item_row(row)]).description(status)
    }

    fn sync_settings(&self, member: &Member) -> CreateCollapsibleItem<'static> {
        let paused = member
            .config
            .get("pause_name_updates")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let (status, toggle) = if paused {
            (
                "Display name updates paused",
                self.button(
                    "toggle_name_updates",
                    "Resume Updates",
                    ButtonStyle::Success,
                ),
            )
        } else {
            (
                "Display name updates active",
                self.button("toggle_name_updates", "Pause Updates", ButtonStyle::Danger),
            )
        };
        CreateCollapsibleItem::new(
            "Sync Settings",
            vec![item_row(CreateActionRow::buttons(vec![toggle]))],
        )
        .description(status)
    }
}

fn careful(items: Vec<CreateMenuActionItem<'static>>) -> CreateOverflowMenu<'static> {
    CreateOverflowMenu::new(vec![CreateOverflowMenuGroup::new(items).label("Careful")])
}

fn access_level_options(
    invoker_rank: AccessRank,
    current: AccessRank,
) -> Vec<CreateSelectMenuOption<'static>> {
    [
        (AccessRank::Default, "Default", "Default access"),
        (AccessRank::Helper, "Helper", "Helper access"),
        (AccessRank::Moderator, "Moderator", "Moderator access"),
        (AccessRank::Admin, "Admin", "Administrator access"),
    ]
    .into_iter()
    .filter(|(rank, _, _)| {
        *rank < invoker_rank && (*rank < AccessRank::Helper || invoker_rank >= AccessRank::Admin)
    })
    .map(|(rank, label, desc)| {
        CreateSelectMenuOption::new(label, rank.to_level().to_string())
            .description(desc)
            .default_selection(rank == current)
    })
    .collect()
}

pub async fn fetch_context(
    data: &Data,
    invoker_id: u64,
    target_id: u64,
) -> Result<(AccessRank, Option<database::Member>, AccessRank)> {
    let repo = MemberRepository::new(data.db.pool());
    let invoker = repo.get_by_discord_id(invoker_id as i64).await?;
    let mut invoker_rank = AccessRank::of(data, invoker_id, invoker.as_ref());
    if data.is_owner(invoker_id) {
        invoker_rank = AccessRank::Owner;
    }
    let target = repo.get_by_discord_id(target_id as i64).await?;
    let target_rank = AccessRank::of(data, target_id, target.as_ref());
    Ok((invoker_rank, target, target_rank))
}

async fn refresh_main(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
    invoker_rank: AccessRank,
    target_id: u64,
    open: Option<Section>,
) -> Result<()> {
    interact::update_message(
        ctx,
        component,
        build_main_view(data, component.user.id.get(), invoker_rank, target_id, open).await,
    )
    .await
}

async fn refresh_main_from_modal(
    ctx: &Context,
    modal: &ModalInteraction,
    data: &Data,
    invoker_rank: AccessRank,
    target_id: u64,
) -> Result<()> {
    interact::update_modal(
        ctx,
        modal,
        build_main_view(data, modal.user.id.get(), invoker_rank, target_id, None).await,
    )
    .await
}

async fn link_member(
    data: &Data,
    invoker_id: u64,
    target_id: u64,
    proof: LinkProof<'_>,
    action: &str,
) -> Result<(), ApiError> {
    let linked = data.api.link_account(target_id, proof, true).await?.linked;
    audit::record(
        data,
        invoker_id,
        action,
        target_id,
        json!({"uuid": linked.uuid}),
    )
    .await;
    Ok(())
}

pub(crate) fn require_mod_over(invoker_rank: AccessRank, target_rank: AccessRank) -> bool {
    invoker_rank >= AccessRank::Owner
        || (invoker_rank >= AccessRank::Moderator && invoker_rank > target_rank)
}

pub async fn handle_access_select(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let new_level = match &component.data.kind {
        ComponentInteractionDataKind::StringSelect { values } => {
            values.first().and_then(|s| s.parse::<i16>().ok())
        }
        _ => None,
    };
    let Some(new_level) = new_level else {
        return Ok(());
    };

    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid select ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, target, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }

    let new_rank = AccessRank::from_level(new_level);

    if (new_rank >= AccessRank::Helper || target_rank >= AccessRank::Helper)
        && invoker_rank < AccessRank::Admin
    {
        return interact::send_component_error(
            ctx,
            component,
            "Error",
            "Only admins can manage staff (Helper/Moderator) permissions",
        )
        .await;
    }

    if new_rank >= invoker_rank {
        return interact::send_component_error(
            ctx,
            component,
            "Error",
            "Cannot assign a rank equal to or above your own",
        )
        .await;
    }
    if target.is_none() {
        return interact::send_component_error(ctx, component, "Error", "User is not registered")
            .await;
    }

    MemberRepository::new(data.db.pool())
        .set_access_level(target_id as i64, new_level)
        .await?;
    audit::record(
        data,
        invoker_id,
        "set_access_level",
        target_id,
        json!({"level": new_level}),
    )
    .await;
    channel::post_access_changed(ctx, data, target_id, target_rank, new_rank, invoker_id).await;
    refresh_main(ctx, component, data, invoker_rank, target_id, None).await
}

pub async fn handle_lock_button(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, _, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }

    MemberRepository::new(data.db.pool())
        .lock_key(target_id as i64)
        .await?;
    audit::record(data, invoker_id, "lock_member", target_id, json!({})).await;
    channel::post_key_locked(ctx, data, target_id, invoker_id).await;
    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::PersonalKey),
    )
    .await
}

pub async fn handle_unlock_button(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, _, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }

    MemberRepository::new(data.db.pool())
        .unlock_key(target_id as i64)
        .await?;
    audit::record(data, invoker_id, "unlock_member", target_id, json!({})).await;
    channel::post_key_unlocked(ctx, data, target_id, invoker_id).await;
    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::PersonalKey),
    )
    .await
}

pub async fn handle_register_button(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, _, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }

    let input = CreateInputText::new(InputTextStyle::Short, "username")
        .placeholder("Minecraft username")
        .min_length(1)
        .max_length(16);
    let modal = CreateModal::new(
        format!("manage_register_modal:{target_id}"),
        "Register User",
    )
    .components(vec![CreateModalComponent::Label(CreateLabel::input_text(
        "Minecraft Username",
        input,
    ))]);

    component
        .create_response(&ctx.http, CreateInteractionResponse::Modal(modal))
        .await?;
    Ok(())
}

pub async fn handle_register_modal(
    ctx: &Context,
    modal: &ModalInteraction,
    data: &Data,
) -> Result<()> {
    let target_id =
        interact::parse_id(&modal.data.custom_id).ok_or_else(|| anyhow!("Invalid modal ID"))?;
    let username = interact::extract_modal_value(&modal.data.components, "username");
    let invoker_id = modal.user.id.get();
    let (invoker_rank, _, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_modal_error(ctx, modal, "Error", "Insufficient permissions").await;
    }

    let proof = LinkProof::Social(&username);
    match link_member(data, invoker_id, target_id, proof, VERIFIED_LINK_ACTION).await {
        Ok(()) => return refresh_main_from_modal(ctx, modal, data, invoker_rank, target_id).await,
        Err(error) => match error.link_refusal() {
            Some(LinkRefusal::AlreadyLinked) => {
                return refresh_main_from_modal(ctx, modal, data, invoker_rank, target_id).await;
            }
            Some(_) => {}
            None => return Err(error.into()),
        },
    }

    let Ok(player) = data.api.resolve(&username).await else {
        return interact::send_modal_error(
            ctx,
            modal,
            "Error",
            &format!("Could not find player: {username}"),
        )
        .await;
    };
    let uuid = player.uuid.replace('-', "");

    let container = CreateComponent::Container(
        CreateContainer::new(vec![
            text(format!(
                "## Discord Mismatch\n**{}** (`{uuid}`) does not have <@{target_id}>'s Discord linked in Hypixel social settings.\n\nForce link anyway?",
                player.username
            )),
            separator(),
            CreateContainerComponent::ActionRow(CreateActionRow::buttons(vec![
                CreateButton::new(format!("manage_force_link:{target_id}:{uuid}"))
                    .label("Force Link")
                    .style(ButtonStyle::Danger),
            ])),
        ])
        .accent_color(channel::COLOR_ERROR),
    );

    modal
        .create_response(
            &ctx.http,
            CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                    .components(vec![container]),
            ),
        )
        .await?;
    Ok(())
}

pub async fn handle_force_link(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let (target_id, uuid) = interact::parse_ids(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, _, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }

    let proof = LinkProof::Force(&uuid);
    match link_member(data, invoker_id, target_id, proof, FORCED_LINK_ACTION).await {
        Ok(()) => {}
        Err(error) if error.link_refusal() == Some(LinkRefusal::AlreadyLinked) => {}
        Err(error) => return Err(error.into()),
    }
    refresh_main(ctx, component, data, invoker_rank, target_id, None).await
}

pub async fn handle_toggle_tagging(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, target, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if invoker_rank < AccessRank::Helper
        || (invoker_rank <= target_rank && invoker_rank < AccessRank::Owner)
    {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }

    let Some(target_member) = target else {
        return interact::send_component_error(ctx, component, "Error", "User is not registered")
            .await;
    };

    let new_state = !target_member.tagging_disabled;
    MemberRepository::new(data.db.pool())
        .set_tagging_disabled(target_id as i64, new_state)
        .await?;
    audit::record(
        data,
        invoker_id,
        "set_tagging_disabled",
        target_id,
        json!({"disabled": new_state}),
    )
    .await;
    channel::post_tagging_toggled(ctx, data, target_id, new_state, invoker_id).await;
    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::Standing),
    )
    .await
}

pub async fn handle_create_dev_key(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, target, _) = fetch_context(data, invoker_id, target_id).await?;

    if invoker_rank < AccessRank::Owner {
        return interact::send_component_error(ctx, component, "Error", "Owner only").await;
    }
    let Some(m) = target else {
        return interact::send_component_error(ctx, component, "Error", "User is not registered")
            .await;
    };

    DeveloperKeyRepository::new(data.db.pool())
        .create(
            m.id,
            &generate_api_key(),
            NEW_DEV_KEY_LABEL,
            NEW_DEV_KEY_PERMISSIONS,
            NEW_DEV_KEY_RATE_LIMIT,
        )
        .await?;
    audit::record(
        data,
        invoker_id,
        "create_dev_key",
        target_id,
        json!({
            "label": NEW_DEV_KEY_LABEL,
            "permissions": NEW_DEV_KEY_PERMISSIONS,
            "rate_limit": NEW_DEV_KEY_RATE_LIMIT,
        }),
    )
    .await;
    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::DeveloperKey),
    )
    .await
}

pub async fn handle_lock_dev_key(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, target, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }
    let Some(m) = target else { return Ok(()) };

    DeveloperKeyRepository::new(data.db.pool())
        .set_locked(m.id, true)
        .await?;
    audit::record(
        data,
        invoker_id,
        "set_dev_key_locked",
        target_id,
        json!({"locked": true}),
    )
    .await;
    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::DeveloperKey),
    )
    .await
}

pub async fn handle_unlock_dev_key(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, target, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }
    let Some(m) = target else { return Ok(()) };

    DeveloperKeyRepository::new(data.db.pool())
        .set_locked(m.id, false)
        .await?;
    audit::record(
        data,
        invoker_id,
        "set_dev_key_locked",
        target_id,
        json!({"locked": false}),
    )
    .await;
    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::DeveloperKey),
    )
    .await
}

pub async fn handle_delete_dev_key(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, target, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }
    let Some(m) = target else { return Ok(()) };

    DeveloperKeyRepository::new(data.db.pool())
        .delete(m.id)
        .await?;
    audit::record(data, invoker_id, "delete_dev_key", target_id, json!({})).await;
    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::DeveloperKey),
    )
    .await
}

pub async fn handle_dev_rate_limit_button(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, target, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }
    let Some(m) = target else { return Ok(()) };

    let current = DeveloperKeyRepository::new(data.db.pool())
        .get_by_member_id(m.id)
        .await?
        .map(|dk| dk.rate_limit.to_string())
        .unwrap_or_default();

    let input = CreateInputText::new(InputTextStyle::Short, "rate_limit")
        .placeholder("e.g. 3000")
        .value(current)
        .min_length(1)
        .max_length(10);
    let modal = CreateModal::new(
        format!("manage_dev_rate_limit_modal:{target_id}"),
        "Set Rate Limit",
    )
    .components(vec![CreateModalComponent::Label(CreateLabel::input_text(
        "Requests per 5 minutes",
        input,
    ))]);
    component
        .create_response(&ctx.http, CreateInteractionResponse::Modal(modal))
        .await?;
    Ok(())
}

pub async fn handle_dev_rate_limit_modal(
    ctx: &Context,
    modal: &ModalInteraction,
    data: &Data,
) -> Result<()> {
    let target_id =
        interact::parse_id(&modal.data.custom_id).ok_or_else(|| anyhow!("Invalid modal ID"))?;
    let invoker_id = modal.user.id.get();
    let (invoker_rank, target, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_modal_error(ctx, modal, "Error", "Insufficient permissions").await;
    }
    let Some(m) = target else { return Ok(()) };

    let value = interact::extract_modal_value(&modal.data.components, "rate_limit");

    let Ok(rate_limit) = value.trim().parse::<i32>() else {
        return interact::send_modal_error(ctx, modal, "Error", "Invalid number").await;
    };

    if rate_limit < 0 {
        return interact::send_modal_error(ctx, modal, "Error", "Rate limit must be positive")
            .await;
    }

    DeveloperKeyRepository::new(data.db.pool())
        .set_rate_limit(m.id, rate_limit)
        .await?;
    audit::record(
        data,
        invoker_id,
        "set_dev_key_rate_limit",
        target_id,
        json!({"rate_limit": rate_limit}),
    )
    .await;

    let components = build_main_view(
        data,
        invoker_id,
        invoker_rank,
        target_id,
        Some(Section::DeveloperKey),
    )
    .await;
    modal
        .create_response(
            &ctx.http,
            CreateInteractionResponse::UpdateMessage(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                    .components(components),
            ),
        )
        .await?;
    Ok(())
}

pub async fn handle_dev_perms_select(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let selected: Vec<i64> = match &component.data.kind {
        ComponentInteractionDataKind::StringSelect { values } => {
            values.iter().filter_map(|s| s.parse().ok()).collect()
        }
        _ => vec![],
    };

    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid select ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, target, target_rank) = fetch_context(data, invoker_id, target_id).await?;

    if !require_mod_over(invoker_rank, target_rank) {
        return interact::send_component_error(ctx, component, "Error", "Insufficient permissions")
            .await;
    }
    let Some(m) = target else { return Ok(()) };

    let permissions = selected.iter().fold(0i64, |acc, &p| acc | p);
    DeveloperKeyRepository::new(data.db.pool())
        .set_permissions(m.id, permissions)
        .await?;
    audit::record(
        data,
        invoker_id,
        "set_dev_key_permissions",
        target_id,
        json!({"permissions": permissions}),
    )
    .await;
    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::DeveloperKey),
    )
    .await
}

pub async fn handle_sf_grant(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, _, _) = fetch_context(data, invoker_id, target_id).await?;

    if invoker_rank < AccessRank::Owner {
        return interact::send_component_error(ctx, component, "Error", "Owner only").await;
    }

    let repo = database::starfish::StarfishRepository::new(data.db.pool());
    repo.upsert_user(target_id as i64).await?;
    repo.set_license_status(target_id as i64, LICENSE_ACTIVE)
        .await?;
    resync_member(data, target_id).await;
    audit::record(
        data,
        invoker_id,
        "set_license_status",
        target_id,
        json!({"status": LICENSE_ACTIVE}),
    )
    .await;

    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::License),
    )
    .await
}

pub async fn handle_sf_revoke(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, _, _) = fetch_context(data, invoker_id, target_id).await?;

    if invoker_rank < AccessRank::Owner {
        return interact::send_component_error(ctx, component, "Error", "Owner only").await;
    }

    let repo = database::starfish::StarfishRepository::new(data.db.pool());
    let Some(user) = repo.get_user_by_discord_id(target_id as i64).await? else {
        return interact::send_component_error(ctx, component, "Error", "No Starfish account")
            .await;
    };

    repo.set_license_status(target_id as i64, LICENSE_INACTIVE)
        .await?;
    resync_member(data, target_id).await;
    audit::record(
        data,
        invoker_id,
        "set_license_status",
        target_id,
        json!({"status": LICENSE_INACTIVE}),
    )
    .await;

    repo.delete_user_sessions(user.id).await?;
    repo.delete_user_refresh_tokens(user.id).await?;
    audit::record(
        data,
        invoker_id,
        "revoke_starfish_sessions",
        target_id,
        json!({}),
    )
    .await;

    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::License),
    )
    .await
}

pub async fn handle_show_key(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, target, _) = fetch_context(data, invoker_id, target_id).await?;

    if invoker_rank < AccessRank::Owner {
        return interact::send_component_error(ctx, component, "Error", "Owner only").await;
    }
    let Some(m) = target else {
        return interact::send_component_error(ctx, component, "Error", "User is not registered")
            .await;
    };
    let Some(key) = m.api_key else {
        return interact::send_component_error(ctx, component, "Error", "No personal key").await;
    };

    let container = CreateComponent::Container(
        CreateContainer::new(vec![
            text(format!("## Personal API Key\n\n||{}||", key)),
            separator(),
            text("-# Click to copy or select the key manually"),
        ])
        .accent_color(0x2F3136),
    );

    component
        .create_response(
            &ctx.http,
            CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                    .components(vec![container]),
            ),
        )
        .await?;
    Ok(())
}

pub async fn handle_show_dev_key(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, target, _) = fetch_context(data, invoker_id, target_id).await?;

    if invoker_rank < AccessRank::Owner {
        return interact::send_component_error(ctx, component, "Error", "Owner only").await;
    }
    let Some(m) = target else {
        return interact::send_component_error(ctx, component, "Error", "User is not registered")
            .await;
    };

    let dev_key = DeveloperKeyRepository::new(data.db.pool())
        .get_by_member_id(m.id)
        .await?;
    let Some(dk) = dev_key else {
        return interact::send_component_error(ctx, component, "Error", "No dev key").await;
    };

    let container = CreateComponent::Container(
        CreateContainer::new(vec![
            text(format!("## Developer API Key\n\n||{}||", dk.api_key)),
            separator(),
            text("-# Click to copy or select the key manually"),
        ])
        .accent_color(0x2F3136),
    );

    component
        .create_response(
            &ctx.http,
            CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                    .components(vec![container]),
            ),
        )
        .await?;
    Ok(())
}

pub async fn handle_toggle_name_updates(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let target_id = interact::parse_id(&component.data.custom_id)
        .ok_or_else(|| anyhow!("Invalid button ID"))?;
    let invoker_id = component.user.id.get();
    let (invoker_rank, _, _) = fetch_context(data, invoker_id, target_id).await?;

    if invoker_rank < AccessRank::Owner {
        return interact::send_component_error(ctx, component, "Error", "Owner only").await;
    }

    let repo = MemberRepository::new(data.db.pool());
    let member = repo
        .get_by_discord_id(target_id as i64)
        .await?
        .ok_or_else(|| anyhow!("User not registered"))?;

    let pause_name_updates = member
        .config
        .get("pause_name_updates")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut new_config = member.config.clone();
    new_config["pause_name_updates"] = serde_json::Value::Bool(!pause_name_updates);

    repo.update_config(member.discord_id, &new_config).await?;
    refresh_main(
        ctx,
        component,
        data,
        invoker_rank,
        target_id,
        Some(Section::Sync),
    )
    .await
}

async fn resync_member(data: &Data, discord_id: u64) {
    data.sync_event_publisher
        .publish(&coral_redis::SyncEvent::SyncUser { discord_id })
        .await;
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use serde_json::Value;

    use super::*;
    use crate::utils::component_limits::assert_sendable;

    fn panel(invoker_rank: AccessRank, target_rank: AccessRank) -> Panel {
        Panel {
            target_id: 2,
            invoker_id: 1,
            invoker_rank,
            target_rank,
            member: Some(MemberPanel {
                member: Member {
                    id: 1,
                    discord_id: 2,
                    uuid: Some("0".repeat(32)),
                    api_key: Some("key".into()),
                    join_date: Utc::now(),
                    request_count: 5,
                    access_level: 0,
                    key_locked: false,
                    tagging_disabled: false,
                    accepted_tags: 3,
                    rejected_tags: 0,
                    accurate_verdicts: 1,
                    incorrect_verdicts: 0,
                    bonus_verdicts: 0,
                    vote_granted: false,
                    tag_granted: false,
                    config: json!({}),
                    strikes: json!([]),
                    active_strikes: 0,
                },
                username: Some("Hexze".into()),
                dev_key: Some(DeveloperKey {
                    id: 1,
                    member_id: 1,
                    api_key: "secret".into(),
                    label: "Developer Key".into(),
                    permissions: permissions::ALL.iter().fold(0, |all, p| all | p),
                    rate_limit: 600,
                    request_count: 12,
                    locked: false,
                    created_at: Utc::now(),
                }),
                active_tags: 2,
                rules: ReviewRules::DEFAULT,
                strikes: vec![Strike {
                    id: 1,
                    member_id: 1,
                    discord_id: 2,
                    reason: "spam".into(),
                    struck_by: 1,
                    issued_at: Utc::now(),
                    expires_at: None,
                    revoked_at: None,
                    revoked_by: None,
                    source_ref: None,
                }],
            }),
            license_status: Some(LICENSE_ACTIVE.into()),
        }
    }

    /// Every control's action, with whether it can be pressed.
    fn controls(panel: &Panel, open: Option<Section>) -> Vec<(String, bool)> {
        fn walk(value: &Value, found: &mut Vec<(String, bool)>) {
            if let Some(id) = value.get("custom_id").and_then(Value::as_str) {
                let action = id.split(':').next().unwrap().replace("manage_", "");
                found.push((action, value["disabled"] != true));
            }
            match value {
                Value::Array(values) => values.iter().for_each(|v| walk(v, found)),
                Value::Object(fields) => fields.values().for_each(|v| walk(v, found)),
                _ => {}
            }
        }
        let view = panel.view(open);
        assert_sendable(&view);
        let mut found = Vec::new();
        walk(&serde_json::to_value(view).unwrap(), &mut found);
        found.sort();
        found
    }

    fn names(controls: &[(String, bool)]) -> Vec<&str> {
        controls.iter().map(|(name, _)| name.as_str()).collect()
    }

    #[test]
    fn an_owner_gets_every_control() {
        let mut owner = panel(AccessRank::Owner, AccessRank::Default);
        let shown = controls(&owner, None);
        assert!(shown.iter().all(|(_, enabled)| *enabled), "{shown:?}");
        assert_eq!(
            names(&shown),
            [
                "access_select",
                "accounts",
                "delete_dev",
                "dev_perms",
                "dev_rate_limit",
                "lock",
                "lock_dev",
                "reviews",
                "sf_revoke",
                "show_dev_key",
                "show_key",
                "strikes",
                "toggle_name_updates",
                "toggle_tagging",
                "transfer",
            ]
        );
        owner.license_status = None;
        let member = owner.member.as_mut().unwrap();
        member.dev_key = None;
        member.member.key_locked = true;
        let shown = controls(&owner, None);
        for expected in ["create_dev", "sf_grant", "unlock"] {
            assert!(names(&shown).contains(&expected), "{expected}");
        }
        owner.member = None;
        assert_eq!(
            names(&controls(&owner, None)),
            ["register", "sf_grant", "transfer"]
        );
    }

    #[test]
    fn a_moderator_gets_no_owner_or_admin_controls() {
        let shown = controls(&panel(AccessRank::Moderator, AccessRank::Default), None);
        assert_eq!(
            names(&shown),
            [
                "access_select",
                "accounts",
                "lock",
                "strikes",
                "toggle_tagging"
            ]
        );
    }

    #[test]
    fn staff_cannot_change_someone_of_their_own_rank() {
        let shown = controls(&panel(AccessRank::Admin, AccessRank::Admin), None);
        let enabled: Vec<&str> = shown
            .iter()
            .filter(|(_, enabled)| *enabled)
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(enabled, ["strikes"]);
    }

    #[test]
    fn a_redraw_opens_only_the_section_that_was_used() {
        let view = panel(AccessRank::Owner, AccessRank::Default).view(Some(Section::DeveloperKey));
        let json = serde_json::to_string(&view).unwrap();
        assert_eq!(json.matches("\"expanded\":true").count(), 1);
    }
}
