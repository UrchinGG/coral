pub mod bedwars;
pub mod cache;
pub mod cards;
pub mod stats;

use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serenity::all::*;

use database::MemberRepository;

use crate::framework::{AccessRank, AccessRankExt, Data};
use crate::utils::text;
use cache::ImageKey;
use stats::{Slide, WrappedStats, slides};

pub const ID_PREFIX: &str = "wr:";
pub const YEAR: i32 = 2026;

const STAFF_ONLY: bool = false;
const OPENS_AT: &str = "2026-12-01T00:00:00Z";
const CLOSES_AT: &str = "2027-01-08T00:00:00Z";

pub const NOT_MEMBER: &str =
    "Wrapped is only available to members of the Urchin Discord: discord.gg/urchin";
pub const CLOSED: &str = "Wrapped isn't available right now.";
pub const MODERATORS_ONLY: &str = "Only moderators can view someone else's Wrapped.";
pub const COPY_HINT: &str =
    "Right-click (desktop) or long-press (mobile) the image, then Copy Image.";

const PAGE_LABEL_ID: &str = "wr_page";

pub fn gate(now: DateTime<Utc>, rank: AccessRank, in_home_guild: bool) -> Result<(), &'static str> {
    if !in_home_guild {
        return Err(NOT_MEMBER);
    }
    let parse = |s: &str| s.parse::<DateTime<Utc>>().expect("valid window constant");
    if now < parse(OPENS_AT) || now >= parse(CLOSES_AT) {
        return Err(CLOSED);
    }
    if STAFF_ONLY && rank < AccessRank::Helper {
        return Err(CLOSED);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Nav,
    Acct,
    Sum,
    Share,
}

impl Action {
    fn key(self) -> &'static str {
        match self {
            Self::Nav => "nav",
            Self::Acct => "acct",
            Self::Sum => "sum",
            Self::Share => "share",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        [Self::Nav, Self::Acct, Self::Sum, Self::Share]
            .into_iter()
            .find(|action| action.key() == key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewId {
    pub action: Action,
    pub viewer: u64,
    pub target: u64,
    pub slide: usize,
    pub account: usize,
}

impl ViewId {
    pub fn encode(&self) -> String {
        format!(
            "{ID_PREFIX}{}:{}:{}:{}:{}",
            self.action.key(),
            self.viewer,
            self.target,
            self.slide,
            self.account
        )
    }

    pub fn decode(id: &str) -> Option<Self> {
        let mut parts = id.strip_prefix(ID_PREFIX)?.split(':');
        let view = Self {
            action: Action::from_key(parts.next()?)?,
            viewer: parts.next()?.parse().ok()?,
            target: parts.next()?.parse().ok()?,
            slide: parts.next()?.parse().ok()?,
            account: parts.next()?.parse().ok()?,
        };
        parts.next().is_none().then_some(view)
    }
}

pub fn owned_by(view: &ViewId, clicker: u64) -> bool {
    view.viewer == clicker
}

pub fn register() -> CreateCommand<'static> {
    CreateCommand::new("wrapped")
        .description("Your 2026 on Urchin")
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::User,
                "user",
                "View someone else's Wrapped (moderators only)",
            )
            .required(false),
        )
}

pub async fn run(ctx: &Context, command: &CommandInteraction, data: &Data) -> Result<()> {
    command.defer_ephemeral(&ctx.http).await?;
    let invoker = command.user.id.get();
    let (rank, in_home) = fetch_access(ctx, data, invoker, command.guild_id).await;
    if let Err(reason) = gate(Utc::now(), rank, in_home) {
        command.edit_response(&ctx.http, notice(reason)).await?;
        return Ok(());
    }
    let requested = command
        .data
        .options
        .iter()
        .find_map(|option| match &option.value {
            CommandDataOptionValue::User(id) if option.name == "user" => Some(*id),
            _ => None,
        });
    let (target, name) = match requested {
        Some(id) if id.get() != invoker => {
            if rank < AccessRank::Moderator {
                command
                    .edit_response(&ctx.http, notice(MODERATORS_ONLY))
                    .await?;
                return Ok(());
            }
            let name = match command.data.resolved.users.get(&id) {
                Some(user) => user.display_name().to_string(),
                None => id.to_user(&ctx.http).await?.display_name().to_string(),
            };
            (id.get(), name)
        }
        _ => (invoker, command.user.display_name().to_string()),
    };
    let stats = data.wrapped.stats(data, target, name).await?;
    let view = ViewId {
        action: Action::Nav,
        viewer: invoker,
        target,
        slide: 0,
        account: 0,
    };
    command
        .edit_response(&ctx.http, slide_response(data, stats, view).await?)
        .await?;
    Ok(())
}

pub async fn handle_component(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    component
        .create_response(&ctx.http, CreateInteractionResponse::Acknowledge)
        .await?;
    let clicker = component.user.id.get();
    let Some(mut view) = ViewId::decode(&component.data.custom_id) else {
        return Ok(());
    };
    if !owned_by(&view, clicker) {
        return Ok(());
    }
    let (rank, in_home) = match data.wrapped.cached_access(clicker) {
        Some(access) => access,
        None => fetch_access(ctx, data, clicker, component.guild_id).await,
    };
    if let Err(reason) = gate(Utc::now(), rank, in_home) {
        component.edit_response(&ctx.http, notice(reason)).await?;
        return Ok(());
    }
    if view.target != clicker && rank < AccessRank::Moderator {
        component
            .edit_response(&ctx.http, notice(MODERATORS_ONLY))
            .await?;
        return Ok(());
    }
    let stats = match data.wrapped.cached_stats(view.target) {
        Some(stats) => stats,
        None => {
            let user = UserId::new(view.target).to_user(&ctx.http).await?;
            data.wrapped
                .stats(data, view.target, user.display_name().to_string())
                .await?
        }
    };
    match view.action {
        Action::Acct => {
            if let ComponentInteractionDataKind::StringSelect { values } = &component.data.kind
                && let Some(account) = values.first().and_then(|v| v.parse().ok())
            {
                view.account = account;
            }
        }
        Action::Sum => view.slide = slides(&stats).len() - 1,
        Action::Share => return share(ctx, component, data, stats, view).await,
        Action::Nav => {}
    }
    component
        .edit_response(&ctx.http, slide_response(data, stats, view).await?)
        .await?;
    Ok(())
}

async fn share(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
    stats: Arc<WrappedStats>,
    view: ViewId,
) -> Result<()> {
    if view.target != view.viewer {
        return Ok(());
    }
    let deck = slides(&stats);
    let slide = deck[view.slide.min(deck.len() - 1)];
    let account = if view.account < stats.bedwars.len() {
        view.account
    } else {
        0
    };
    let bytes = slide_file(data, &stats, view.target, slide, account).await?;
    component
        .create_followup(
            &ctx.http,
            CreateInteractionResponseFollowup::new()
                .allowed_mentions(CreateAllowedMentions::new())
                .add_file(CreateAttachment::bytes(
                    bytes.as_ref().clone(),
                    cards::file_name(slide),
                )),
        )
        .await?;
    Ok(())
}

async fn fetch_access(
    ctx: &Context,
    data: &Data,
    user_id: u64,
    guild_id: Option<GuildId>,
) -> (AccessRank, bool) {
    let in_home_fast = data.home_guild_id.is_some() && guild_id == data.home_guild_id;
    let (rank, in_home) = tokio::join!(rank_of_user(data, user_id), async {
        if in_home_fast {
            true
        } else {
            in_home_guild(ctx, data, user_id).await
        }
    });
    let Some(rank) = rank else {
        return (AccessRank::of(data, user_id, None), in_home);
    };
    if gate(Utc::now(), rank, in_home).is_ok() {
        data.wrapped.put_access(user_id, rank, in_home);
    }
    (rank, in_home)
}

async fn rank_of_user(data: &Data, user_id: u64) -> Option<AccessRank> {
    let member = MemberRepository::new(data.db.pool())
        .get_by_discord_id(user_id as i64)
        .await
        .ok()?;
    Some(AccessRank::of(data, user_id, member.as_ref()))
}

async fn in_home_guild(ctx: &Context, data: &Data, user_id: u64) -> bool {
    match data.home_guild_id {
        Some(guild_id) => guild_id
            .member(&ctx.http, UserId::new(user_id))
            .await
            .is_ok(),
        None => false,
    }
}

fn notice(message: &str) -> EditInteractionResponse<'static> {
    EditInteractionResponse::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .clear_attachments()
        .components(vec![CreateComponent::Container(CreateContainer::new(
            vec![text(message)],
        ))])
}

fn image_key(target: u64, slide: Slide, account: usize) -> ImageKey {
    let account = if cards::uses_account(slide) {
        account
    } else {
        0
    };
    (target, slide, account)
}

async fn slide_file(
    data: &Data,
    stats: &Arc<WrappedStats>,
    target: u64,
    slide: Slide,
    account: usize,
) -> Result<Arc<Vec<u8>>> {
    let key = image_key(target, slide, account);
    let account = key.2;
    data.wrapped
        .get_or_render_image(key, stats, || async {
            let skin = match slide {
                Slide::Intro | Slide::Summary => {
                    let uuid = stats
                        .bedwars
                        .get(account)
                        .or(stats.bedwars.first())
                        .map(|a| a.uuid.clone());
                    match uuid {
                        Some(uuid) => crate::commands::stats::fetch_skin(data, &uuid, None, false)
                            .await
                            .map(|skin| skin.data),
                        None => None,
                    }
                }
                _ => None,
            };
            let faces = match slide {
                Slide::Catches => Some(data.wrapped.faces(data, target, stats).await),
                _ => None,
            };
            let stats = stats.clone();
            let file = tokio::task::spawn_blocking(move || {
                cards::render_file(slide, &stats, account, skin.as_ref(), faces.as_deref())
            })
            .await??;
            Ok(file.bytes)
        })
        .await
}

fn spawn_prerender(
    data: Data,
    stats: Arc<WrappedStats>,
    target: u64,
    current_index: usize,
    account: usize,
) {
    let Some(guard) = data.wrapped.try_begin_prerender(target, account) else {
        return;
    };
    tokio::spawn(async move {
        let _guard = guard;
        let deck = slides(&stats);
        let order = ((current_index + 1)..deck.len()).chain(0..current_index);
        let limit = data.wrapped.prerender_limit();
        for index in order {
            if !data.wrapped.is_current_stats(target, &stats) {
                break;
            }
            let slide = deck[index];
            if data
                .wrapped
                .image(image_key(target, slide, account))
                .is_some()
            {
                continue;
            }
            let Ok(_permit) = limit.acquire().await else {
                break;
            };
            if !data.wrapped.is_current_stats(target, &stats) {
                break;
            }
            if let Err(err) = slide_file(&data, &stats, target, slide, account).await {
                tracing::debug!("wrapped prerender skipped for {slide:?}: {err}");
            }
        }
    });
}

async fn slide_response(
    data: &Data,
    stats: Arc<WrappedStats>,
    view: ViewId,
) -> Result<EditInteractionResponse<'static>> {
    let deck = slides(&stats);
    let index = view.slide.min(deck.len() - 1);
    let slide = deck[index];
    let account = if view.account < stats.bedwars.len() {
        view.account
    } else {
        0
    };
    let bytes = slide_file(data, &stats, view.target, slide, account).await?;
    spawn_prerender(data.clone(), stats.clone(), view.target, index, account);
    let file_name = cards::file_name(slide);

    let at = |slide: usize| ViewId {
        action: Action::Nav,
        slide,
        account,
        ..view
    };
    let mut parts = vec![CreateContainerComponent::MediaGallery(
        CreateMediaGallery::new(vec![CreateMediaGalleryItem::new(
            CreateUnfurledMediaItem::new(format!("attachment://{file_name}")),
        )]),
    )];
    if slide == Slide::Summary {
        parts.push(text(COPY_HINT));
    }
    let with_year: Vec<(usize, &str)> = stats
        .bedwars
        .iter()
        .enumerate()
        .filter(|(_, a)| a.year.is_some())
        .map(|(i, a)| (i, a.name.as_str()))
        .collect();
    if slide == Slide::Bedwars && with_year.len() > 1 {
        let options: Vec<CreateSelectMenuOption<'static>> = with_year
            .iter()
            .map(|(i, name)| {
                CreateSelectMenuOption::new(name.to_string(), i.to_string())
                    .default_selection(*i == account)
            })
            .collect();
        let id = ViewId {
            action: Action::Acct,
            ..at(index)
        };
        parts.push(CreateContainerComponent::ActionRow(
            CreateActionRow::SelectMenu(CreateSelectMenu::new(
                id.encode(),
                CreateSelectMenuKind::String {
                    options: options.into(),
                },
            )),
        ));
    }
    let last = deck.len() - 1;
    let summary = ViewId {
        action: Action::Sum,
        ..at(last)
    };
    parts.push(CreateContainerComponent::ActionRow(
        CreateActionRow::Buttons(
            vec![
                CreateButton::new(at(index.saturating_sub(1)).encode())
                    .label("Back")
                    .style(ButtonStyle::Secondary)
                    .disabled(index == 0),
                CreateButton::new(PAGE_LABEL_ID)
                    .label(format!("{}/{}", index + 1, deck.len()))
                    .style(ButtonStyle::Secondary)
                    .disabled(true),
                CreateButton::new(at((index + 1).min(last)).encode())
                    .label("Next")
                    .style(ButtonStyle::Primary)
                    .disabled(index == last),
                CreateButton::new(summary.encode())
                    .label("Summary")
                    .style(ButtonStyle::Success)
                    .disabled(index == last),
            ]
            .into_iter()
            .chain((view.viewer == view.target).then(|| {
                CreateButton::new(
                    ViewId {
                        action: Action::Share,
                        ..at(index)
                    }
                    .encode(),
                )
                .label("Share")
                .style(ButtonStyle::Secondary)
            }))
            .collect::<Vec<_>>()
            .into(),
        ),
    ));

    Ok(EditInteractionResponse::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .new_attachment(CreateAttachment::bytes(bytes.as_ref().clone(), file_name))
        .components(vec![CreateComponent::Container(CreateContainer::new(
            parts,
        ))]))
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};

    use super::*;
    use crate::framework::AccessRank;

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn gate_rules() {
        let open = at("2026-12-06T12:00:00Z");
        assert_eq!(gate(open, AccessRank::Helper, true), Ok(()));
        assert_eq!(gate(open, AccessRank::Default, true), Ok(()));
        assert_eq!(
            gate(open, AccessRank::Default, false),
            Err("Wrapped is only available to members of the Urchin Discord: discord.gg/urchin")
        );
        assert_eq!(
            gate(open, AccessRank::Helper, false),
            Err("Wrapped is only available to members of the Urchin Discord: discord.gg/urchin")
        );
        assert!(gate(at("2027-01-08T00:00:00Z"), AccessRank::Owner, true).is_err());
        assert!(gate(at("2027-01-07T23:59:59Z"), AccessRank::Owner, true).is_ok());
        assert!(gate(at("2026-11-30T23:59:59Z"), AccessRank::Owner, true).is_err());
        assert!(gate(at("2026-12-01T00:00:00Z"), AccessRank::Owner, true).is_ok());
    }

    #[test]
    fn custom_id_round_trips_and_rejects_other_viewer() {
        for action in [Action::Nav, Action::Acct, Action::Sum, Action::Share] {
            let view = ViewId {
                action,
                viewer: 111,
                target: 222,
                slide: 4,
                account: 1,
            };
            assert!(view.encode().starts_with(ID_PREFIX));
            assert!(view.encode().len() <= 100);
            assert_eq!(ViewId::decode(&view.encode()), Some(view));
            assert!(owned_by(&view, 111));
            assert!(!owned_by(&view, 222));
        }
        assert_eq!(ViewId::decode("wr:nav:x:1:2:3"), None);
        assert_eq!(ViewId::decode("lb:board:taggers"), None);
    }

    #[test]
    fn image_key_ignores_account_for_account_free_cards() {
        for slide in Slide::ALL {
            let expected = match slide {
                Slide::Intro | Slide::Bedwars | Slide::Summary => 2,
                _ => 0,
            };
            assert_eq!(image_key(9, slide, 2), (9, slide, expected));
        }
    }
}
