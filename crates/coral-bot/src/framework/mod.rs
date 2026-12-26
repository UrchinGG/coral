use std::collections::HashMap;
use std::sync::{Arc, Mutex, Once, RwLock};
use std::time::Instant;

use serenity::all::*;
use serenity::async_trait;
use tokio::sync::mpsc;

use clients::SkinProvider;
use coral_redis::{EventPublisher, RedisPool, SyncEventPublisher};
use database::{Database, Member};

use crate::{
    api::{CoralApiClient, Invocation},
    commands::{
        self,
        blacklist::tag::PendingOverwrite,
        stats::{OverallCache, SessionCacheEntry, bedwars::Bedwars, duels::Duels},
    },
    failure_log::Failure,
    interact::custom_id_name,
};

pub use database::AccessRank;

const SUBCOMMAND_SEPARATOR: char = ' ';

pub trait AccessRankExt {
    fn of(data: &Data, user_id: u64, member: Option<&Member>) -> AccessRank;
}

impl AccessRankExt for AccessRank {
    fn of(_data: &Data, _user_id: u64, member: Option<&Member>) -> AccessRank {
        AccessRank::from_level(member.map(|m| m.access_level).unwrap_or(0))
    }
}

#[derive(Clone)]
pub struct Data {
    pub db: Arc<Database>,
    pub api: Arc<CoralApiClient>,
    pub skin_provider: Arc<dyn SkinProvider>,
    pub owner_ids: Vec<u64>,
    pub blacklist_channel_id: Option<ChannelId>,
    pub mod_channel_id: Option<ChannelId>,
    pub review_forum_id: Option<ChannelId>,
    pub evidence_forum_id: Option<ChannelId>,
    pub redis: RedisPool,
    pub redis_url: String,
    pub event_publisher: EventPublisher,
    pub sync_event_publisher: SyncEventPublisher,
    pub bedwars_images: Arc<Mutex<HashMap<String, OverallCache<Bedwars>>>>,
    pub duels_images: Arc<Mutex<HashMap<String, OverallCache<Duels>>>>,
    pub session_images: Arc<Mutex<HashMap<String, SessionCacheEntry<Bedwars>>>>,
    pub session_duels_images: Arc<Mutex<HashMap<String, SessionCacheEntry<Duels>>>>,
    pub home_guild_id: Option<GuildId>,
    pub guild_member_counts: Arc<Mutex<HashMap<GuildId, u64>>>,
    pub pending_overwrites: Arc<Mutex<HashMap<String, PendingOverwrite>>>,
    pub guide_thread_id: Arc<RwLock<Option<u64>>>,
    pub sync_cooldowns: Arc<Mutex<HashMap<UserId, Instant>>>,
    pub active_interactions: Arc<std::sync::atomic::AtomicUsize>,
    pub started_at: i64,
    pub info_cache: Arc<Mutex<commands::admin::info::InfoCache>>,
    pub leaderboard_cache: Arc<Mutex<commands::user::leaderboard::LeaderboardCache>>,
    pub wrapped: Arc<commands::user::wrapped::cache::WrappedCache>,
}

impl Data {
    pub fn is_owner(&self, user_id: u64) -> bool {
        self.owner_ids.contains(&user_id)
    }

    pub fn guide_thread(&self) -> Option<u64> {
        *self.guide_thread_id.read().unwrap()
    }
}

fn strip_panel_prefix(id: &str) -> Option<&str> {
    id.strip_prefix("manage_")
        .or_else(|| id.strip_prefix("dashboard_"))
        .or_else(|| id.strip_prefix("link_"))
}

fn invocation_of(interaction: &Interaction) -> Option<Invocation> {
    let (user, name) = match interaction {
        Interaction::Command(command) | Interaction::Autocomplete(command) => {
            (&command.user, command_name(&command.data))
        }
        Interaction::Component(component) => (
            &component.user,
            custom_id_name(&component.data.custom_id).to_owned(),
        ),
        Interaction::Modal(modal) => (
            &modal.user,
            custom_id_name(&modal.data.custom_id).to_owned(),
        ),
        _ => return None,
    };
    Some(Invocation::new(user.id.get(), &name))
}

fn command_name(command: &CommandData) -> String {
    let mut name = command.name.to_string();
    let mut options: &[CommandDataOption] = &command.options;
    while let Some((subcommand, nested)) = options.first().and_then(subcommand_of) {
        name.push(SUBCOMMAND_SEPARATOR);
        name.push_str(subcommand);
        options = nested;
    }
    name
}

fn subcommand_of(option: &CommandDataOption) -> Option<(&str, &[CommandDataOption])> {
    match &option.value {
        CommandDataOptionValue::SubCommand(nested)
        | CommandDataOptionValue::SubCommandGroup(nested) => Some((option.name.as_str(), nested)),
        _ => None,
    }
}

/// Discord drops an interaction that is not answered within three seconds, so its age tells a slow
/// reply from a refused one.
fn log_failure(interaction: &Interaction, error: &anyhow::Error) {
    let (id, kind, name, user, channel) = match interaction {
        Interaction::Command(i) => {
            let name = format!("/{}", command_name(&i.data));
            (i.id, "Command", name, i.user.id, i.channel_id)
        }
        Interaction::Autocomplete(i) => {
            let name = format!("/{}", command_name(&i.data));
            (i.id, "Autocomplete", name, i.user.id, i.channel_id)
        }
        Interaction::Component(i) => {
            let name = custom_id_name(&i.data.custom_id).to_owned();
            (i.id, "Button", name, i.user.id, i.channel_id)
        }
        Interaction::Modal(i) => {
            let name = custom_id_name(&i.data.custom_id).to_owned();
            (i.id, "Form", name, i.user.id, i.channel_id)
        }
        _ => return,
    };
    let age = Timestamp::now().timestamp_millis() - id.created_at().timestamp_millis();
    tracing::error!(
        user = user.get(),
        channel = channel.get(),
        "{kind} {name} failed after {:.1}s: {error:#}",
        age.max(0) as f64 / 1000.0
    );
}

pub struct Handler {
    data: Data,
    background_started: Once,
    failures: Mutex<Option<mpsc::Receiver<Failure>>>,
}

impl Handler {
    pub fn new(data: Data, failures: mpsc::Receiver<Failure>) -> Self {
        Self {
            data,
            background_started: Once::new(),
            failures: Mutex::new(Some(failures)),
        }
    }

    fn start_background_tasks(&self, ctx: &Context) {
        if let Some(failures) = self.failures.lock().unwrap().take() {
            crate::failure_log::spawn(ctx.clone(), self.data.clone(), failures);
        }
        crate::events::spawn_subscriber(ctx.clone(), self.data.clone());
        crate::events::spawn_sync_subscriber(ctx.clone(), self.data.clone());
        commands::blacklist::review::guide::spawn_guide_watcher(ctx.clone(), self.data.clone());
        commands::blacklist::review::recorder_status::spawn_watcher(ctx.clone(), self.data.clone());
        tokio::spawn(commands::blacklist::review::deadline::hydrate(
            ctx.clone(),
            self.data.clone(),
        ));
        let data = self.data.clone();
        let ctx = ctx.clone();
        tokio::spawn(async move {
            commands::blacklist::evidence_post::index::reconcile(&ctx, &data).await;
        });
        let data = self.data.clone();
        tokio::spawn(async move {
            crate::events::hydrate_expiring_tags(data).await;
        });
        let data = self.data.clone();
        tokio::spawn(async move {
            crate::strikes::hydrate_strikes(data).await;
        });
    }

    fn commands() -> Vec<CreateCommand<'static>> {
        let cmds: Vec<CreateCommand<'static>> = vec![
            commands::blacklist::tag::register(),
            commands::stats::bedwars::register(),
            commands::stats::duels::register(),
            commands::stats::prestiges::register(),
            commands::stats::session::register(),
            commands::stats::session::register_daily(),
            commands::stats::session::register_weekly(),
            commands::stats::session::register_monthly(),
            commands::user::link::register(),
            commands::user::unlink::register(),
            commands::user::dashboard::register(),
            commands::user::help::register(),
            commands::user::bug::register(),
            commands::admin::info::register(),
            commands::user::leaderboard::register(),
            commands::user::wrapped::register(),
            commands::admin::manage::register(),
            commands::admin::strike::register(),
            commands::admin::staff::register(),
            commands::blacklist::evidence_post::confirm::register(),
            commands::blacklist::guild::register(),
            commands::blacklist::watch::register(),
        ]
        .into_iter()
        .map(|cmd| {
            cmd.integration_types(vec![InstallationContext::Guild, InstallationContext::User])
                .contexts(vec![
                    InteractionContext::Guild,
                    InteractionContext::BotDm,
                    InteractionContext::PrivateChannel,
                ])
        })
        .chain(std::iter::once(
            commands::blacklist::review::void::register(),
        ))
        .collect();

        cmds
    }

    async fn handle_command(
        &self,
        ctx: &Context,
        command: &CommandInteraction,
    ) -> anyhow::Result<()> {
        let result = self.dispatch_command(ctx, command).await;
        if result.is_ok() {
            self.deliver_tag_notice(ctx, command).await;
        }
        result
    }

    /// Shows the one-time "you were tagged" notice to a player we could not
    /// reach when the tag was applied.
    async fn deliver_tag_notice(&self, ctx: &Context, command: &CommandInteraction) {
        let Some((ids, components)) =
            commands::blacklist::appeal::pending_notice(&self.data, command.user.id).await
        else {
            return;
        };
        match command
            .create_followup(
                &ctx.http,
                CreateInteractionResponseFollowup::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                    .components(components),
            )
            .await
        {
            // Left undelivered so the next command tries again.
            Err(e) => tracing::warn!("Failed to deliver tag notice: {e}"),
            Ok(_) => commands::blacklist::appeal::mark_notice_delivered(&self.data, &ids).await,
        }
    }

    async fn dispatch_command(
        &self,
        ctx: &Context,
        command: &CommandInteraction,
    ) -> anyhow::Result<()> {
        match command.data.name.as_str() {
            "tag" => commands::blacklist::tag::run(ctx, command, &self.data).await,
            "bedwars" => commands::stats::bedwars::run(ctx, command, &self.data).await,
            "duels" => commands::stats::duels::run(ctx, command, &self.data).await,
            "prestiges" => commands::stats::prestiges::run(ctx, command, &self.data).await,
            "session" => commands::stats::session::run(ctx, command, &self.data).await,
            "daily" => commands::stats::session::run_daily(ctx, command, &self.data).await,
            "weekly" => commands::stats::session::run_weekly(ctx, command, &self.data).await,
            "monthly" => commands::stats::session::run_monthly(ctx, command, &self.data).await,
            "link" => commands::user::link::run(ctx, command, &self.data).await,
            "unlink" => commands::user::unlink::run(ctx, command, &self.data).await,
            "dashboard" => commands::user::dashboard::run(ctx, command, &self.data).await,
            "help" => commands::user::help::run(ctx, command, &self.data).await,
            "bug" => commands::user::bug::run(ctx, command).await,
            "info" => commands::admin::info::run(ctx, command, &self.data).await,
            "leaderboard" => commands::user::leaderboard::run(ctx, command, &self.data).await,
            "wrapped" => commands::user::wrapped::run(ctx, command, &self.data).await,
            "manage" => commands::admin::manage::run(ctx, command, &self.data).await,
            "strike" => commands::admin::strike::run(ctx, command, &self.data).await,
            commands::admin::staff::COMMAND_NAME => {
                commands::admin::staff::run(ctx, command, &self.data).await
            }
            "confirm" => {
                commands::blacklist::evidence_post::confirm::run(ctx, command, &self.data).await
            }
            commands::blacklist::review::void::COMMAND_NAME => {
                commands::blacklist::review::void::run(ctx, command, &self.data).await
            }
            "guild" => commands::blacklist::guild::run(ctx, command, &self.data).await,
            "watch" => commands::blacklist::watch::run(ctx, command, &self.data).await,
            commands::blacklist::evidence_attach::COMMAND_NAME => {
                commands::blacklist::evidence_attach::run(ctx, command, &self.data).await
            }
            _ => Ok(()),
        }
    }

    async fn handle_autocomplete(
        &self,
        ctx: &Context,
        command: &CommandInteraction,
    ) -> anyhow::Result<()> {
        match command.data.name.as_str() {
            "tag" => commands::blacklist::tag::autocomplete(ctx, command).await,
            _ => Ok(()),
        }
    }

    async fn handle_component(
        &self,
        ctx: &Context,
        component: &ComponentInteraction,
    ) -> anyhow::Result<()> {
        let id = component.data.custom_id.as_str();
        tracing::debug!("component interaction: {id}");

        if let Some(action) = strip_panel_prefix(id) {
            return match action {
                _ if action.starts_with("swap_primary:") => {
                    commands::admin::accounts_panel::handle_swap_primary(ctx, component, &self.data)
                        .await
                }
                _ if action.starts_with("link_new:") => {
                    commands::admin::accounts_panel::handle_link_new(ctx, component, &self.data)
                        .await
                }
                _ if action.starts_with("link_pick:") => {
                    commands::admin::accounts_panel::handle_link_pick(ctx, component, &self.data)
                        .await
                }
                _ if action.starts_with("add_account:") => {
                    commands::admin::accounts_panel::handle_add_account_button(
                        ctx, component, &self.data,
                    )
                    .await
                }
                _ if action.starts_with("add_code:") => {
                    commands::admin::accounts_panel::handle_add_code_button(
                        ctx, component, &self.data,
                    )
                    .await
                }
                _ if action.starts_with("remove_account:") => {
                    commands::admin::accounts_panel::handle_remove_account(
                        ctx, component, &self.data,
                    )
                    .await
                }
                _ if action.starts_with("force_add:") => {
                    commands::admin::accounts_panel::handle_force_add(ctx, component, &self.data)
                        .await
                }
                _ if action.starts_with("cancel_add:") => {
                    commands::admin::accounts_panel::handle_cancel_add(ctx, component, &self.data)
                        .await
                }
                _ if action.starts_with("accounts_back:") => {
                    commands::admin::accounts_panel::handle_accounts_back_generic(
                        ctx, component, &self.data,
                    )
                    .await
                }
                _ => self.handle_component_direct(ctx, component, id).await,
            };
        }

        self.handle_component_direct(ctx, component, id).await
    }

    async fn handle_component_direct(
        &self,
        ctx: &Context,
        component: &ComponentInteraction,
        id: &str,
    ) -> anyhow::Result<()> {
        match id {
            _ if id.starts_with(commands::blacklist::review::ID_PREFIX) => {
                commands::blacklist::review::handle_component(ctx, component, &self.data).await
            }
            _ if id.starts_with("review_") => {
                commands::blacklist::review::reply_retired_button(ctx, component).await
            }
            "regenerate_key" => {
                commands::user::dashboard::handle_regenerate_key(ctx, component, &self.data).await
            }
            "confirm_regenerate_key" => {
                commands::user::dashboard::handle_confirm_regenerate_key(ctx, component, &self.data)
                    .await
            }
            "regenerate_dev_key" => {
                commands::user::dashboard::handle_regenerate_dev_key(ctx, component, &self.data)
                    .await
            }
            "confirm_regenerate_dev_key" => {
                commands::user::dashboard::handle_confirm_regenerate_dev_key(
                    ctx, component, &self.data,
                )
                .await
            }
            "prestige_color_codes" => {
                commands::stats::prestiges::handle_color_codes(ctx, component, &self.data).await
            }
            _ if id.starts_with(commands::admin::staff::tag_history::PAGE_PREFIX) => {
                commands::admin::staff::tag_history::handle_page(ctx, component, &self.data).await
            }
            _ if id.starts_with(commands::admin::staff::mc_clients::PAGE_PREFIX) => {
                commands::admin::staff::mc_clients::handle_page(ctx, component, &self.data).await
            }
            _ if id.starts_with("guild_pg:") => {
                commands::blacklist::guild::handle_page(ctx, component, &self.data).await
            }
            _ if id.starts_with(commands::user::leaderboard::SELECT_PREFIX) => {
                commands::user::leaderboard::handle_select(ctx, component, &self.data).await
            }
            _ if id.starts_with(commands::user::wrapped::ID_PREFIX) => {
                commands::user::wrapped::handle_component(ctx, component, &self.data).await
            }
            "help_button" => {
                commands::user::help::handle_help_button(ctx, component, &self.data).await
            }
            "help_back" => commands::user::help::handle_help_back(ctx, component, &self.data).await,
            "guild_notifs" => {
                commands::user::guild_notifs::handle_open(ctx, component, &self.data).await
            }
            "guide_ping_toggle" => {
                commands::blacklist::review::guide::handle_ping_toggle(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("guide_ping_choice:") => {
                commands::blacklist::review::guide::handle_ping_choice(ctx, component, &self.data)
                    .await
            }
            "gn_account" => {
                commands::user::guild_notifs::handle_account(ctx, component, &self.data).await
            }
            "gn_tags" => {
                commands::user::guild_notifs::handle_tags(ctx, component, &self.data).await
            }
            "gn_stop" => {
                commands::user::guild_notifs::handle_stop(ctx, component, &self.data).await
            }
            "gn_back" => {
                commands::user::guild_notifs::handle_back(ctx, component, &self.data).await
            }
            _ if id.starts_with("dashboard_accounts_back:") => {
                commands::admin::accounts_panel::handle_dashboard_accounts_back(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("dashboard_accounts:") => {
                commands::admin::accounts_panel::handle_dashboard_accounts_button(
                    ctx, component, &self.data,
                )
                .await
            }
            "bedwars_mode" => {
                commands::stats::bedwars::handle_mode_switch(ctx, component, &self.data).await
            }
            "duels_mode" => {
                commands::stats::duels::handle_mode_switch(ctx, component, &self.data).await
            }
            "session_duels_mode" => {
                commands::stats::duels::handle_session_mode_switch(ctx, component, &self.data).await
            }
            "session_duels_switch" => {
                commands::stats::duels::handle_session_switch(ctx, component, &self.data).await
            }
            "session_mode" => {
                commands::stats::bedwars::handle_session_mode_switch(ctx, component, &self.data)
                    .await
            }
            "session_switch" => {
                commands::stats::bedwars::handle_session_switch(ctx, component, &self.data).await
            }
            _ if id.starts_with("session_mgmt_rename:") => {
                commands::stats::bedwars::handle_mgmt_rename_button(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("session_mgmt_delete:") => {
                commands::stats::bedwars::handle_mgmt_delete_button(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("session_confirm_delete:") => {
                commands::stats::bedwars::handle_confirm_delete_button(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("session_duels_mgmt_rename:") => {
                commands::stats::duels::handle_mgmt_rename_button(ctx, component, &self.data).await
            }
            _ if id.starts_with("session_duels_mgmt_delete:") => {
                commands::stats::duels::handle_mgmt_delete_button(ctx, component, &self.data).await
            }
            _ if id.starts_with("session_duels_confirm_delete:") => {
                commands::stats::duels::handle_confirm_delete_button(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("tag_overwrite:") => {
                commands::blacklist::tag::handle_overwrite_button(ctx, component, &self.data).await
            }
            _ if id.starts_with("tag_undo:") => {
                commands::blacklist::tag::handle_undo(ctx, component, &self.data).await
            }
            _ if id.starts_with("mt_remove:") => {
                commands::blacklist::tag::handle_manage_remove(ctx, component, &self.data).await
            }
            _ if id.starts_with("mt_confirm:") => {
                commands::blacklist::tag::handle_manage_confirm(ctx, component, &self.data).await
            }
            _ if id.starts_with("mt_addbtn:") => {
                commands::blacklist::tag::handle_manage_add_button(ctx, component, &self.data).await
            }
            _ if id.starts_with("mt_add:") => {
                commands::blacklist::tag::handle_manage_add_select(ctx, component, &self.data).await
            }
            _ if id.starts_with("mt_hide:") => {
                commands::blacklist::tag::handle_manage_hide(ctx, component, &self.data).await
            }
            _ if id.starts_with("mt_edit:") => {
                commands::blacklist::tag::handle_manage_edit_button(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("mt_ereason:") => {
                commands::blacklist::tag::handle_manage_edit_reason_button(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("mt_etype:") => {
                commands::blacklist::tag::handle_manage_edit_type_button(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("mt_etypego:") => {
                commands::blacklist::tag::handle_manage_edit_type_go(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("mt_etypesel:") => {
                commands::blacklist::tag::handle_manage_edit_type_select(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("mt_back:") => {
                commands::blacklist::tag::handle_manage_back(ctx, component, &self.data).await
            }
            _ if id.starts_with("evidence_add_media") => {
                commands::blacklist::evidence_post::menu::handle_add_media(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("evidence_add_replay") => {
                commands::blacklist::evidence_post::menu::handle_add_replay(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("evidence_remove_replay") => {
                commands::blacklist::evidence_post::menu::handle_remove_replay(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("evidence_rsel:") => {
                commands::blacklist::evidence_post::menu::handle_replay_removal(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("evidence_manage:") => {
                commands::blacklist::evidence_post::menu::handle_manage(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("evidence_msel:")
                || id.starts_with("evidence_mrem:")
                || id.starts_with("evidence_mrem_go:")
                || id.starts_with("evidence_mpick:") =>
            {
                commands::blacklist::evidence_post::menu::handle_menu_action(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("evidence_restore:") => {
                commands::blacklist::evidence_post::confirm::handle_restore(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("evc_type:") => {
                commands::blacklist::evidence_post::confirm::handle_type_select(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("evidence_change:")
                || id.starts_with("evidence_archive")
                || id.starts_with("evidence_mclose:") =>
            {
                commands::blacklist::evidence_post::menu::handle_retired_button(ctx, component)
                    .await
            }
            _ if id.starts_with("evid_pick:") => {
                commands::blacklist::evidence_attach::handle_pick(ctx, component, &self.data).await
            }
            _ if id.starts_with("evid_search:") => {
                commands::blacklist::evidence_attach::handle_search_button(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("tag_history_nav:") => {
                commands::blacklist::channel::handle_history_nav(ctx, component, &self.data).await
            }
            _ if id.starts_with("tag_history:") => {
                commands::blacklist::channel::handle_history_open(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_access_select:") => {
                commands::admin::manage::handle_access_select(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_lock:") => {
                commands::admin::manage::handle_lock_button(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_unlock:") => {
                commands::admin::manage::handle_unlock_button(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_accounts_back:") => {
                commands::admin::accounts_panel::handle_manage_accounts_back(
                    ctx, component, &self.data,
                )
                .await
            }
            _ if id.starts_with("manage_accounts:") => {
                commands::admin::accounts_panel::handle_accounts_button(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("manage_force_link:") => {
                commands::admin::manage::handle_force_link(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_toggle_tagging:") => {
                commands::admin::manage::handle_toggle_tagging(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_strikes_back:") => {
                commands::admin::strike_list::handle_back(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_strikes:") => {
                commands::admin::strike_list::handle_list(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_strike_revoke_go:") => {
                commands::admin::strike_list::handle_revoke_confirm(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("manage_strike_revoke:") => {
                commands::admin::strike_list::handle_revoke_prompt(ctx, component, &self.data).await
            }
            _ if id.starts_with("strike_tag_author:") => {
                commands::admin::strike::handle_strike_author_button(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("manage_register:") => {
                commands::admin::manage::handle_register_button(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_create_dev:") => {
                commands::admin::manage::handle_create_dev_key(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_lock_dev:") => {
                commands::admin::manage::handle_lock_dev_key(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_unlock_dev:") => {
                commands::admin::manage::handle_unlock_dev_key(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_delete_dev:") => {
                commands::admin::manage::handle_delete_dev_key(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_dev_perms:") => {
                commands::admin::manage::handle_dev_perms_select(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_dev_rate_limit:") => {
                commands::admin::manage::handle_dev_rate_limit_button(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("manage_sf_grant:") => {
                commands::admin::manage::handle_sf_grant(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_sf_revoke:") => {
                commands::admin::manage::handle_sf_revoke(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_show_key:") => {
                commands::admin::manage::handle_show_key(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_show_dev_key:") => {
                commands::admin::manage::handle_show_dev_key(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_reviews_action:") => {
                commands::admin::review_scores::handle_action_select(ctx, component, &self.data)
                    .await
            }
            _ if id.starts_with("manage_reviews_back:") => {
                commands::admin::review_scores::handle_back(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_reviews:") => {
                commands::admin::review_scores::handle_open(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_transfer_go:") => {
                commands::admin::transfer::handle_confirm(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_transfer_cancel:") => {
                commands::admin::transfer::handle_cancel(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_transfer:") => {
                commands::admin::transfer::handle_open(ctx, component, &self.data).await
            }
            _ if id.starts_with("manage_toggle_name_updates:") => {
                commands::admin::manage::handle_toggle_name_updates(ctx, component, &self.data)
                    .await
            }
            _ => {
                tracing::warn!("unhandled component interaction: {id}");
                Ok(())
            }
        }
    }

    async fn handle_modal(&self, ctx: &Context, modal: &ModalInteraction) -> anyhow::Result<()> {
        let id = modal.data.custom_id.as_str();
        match id {
            _ if id.starts_with(commands::blacklist::review::ID_PREFIX) => {
                commands::blacklist::review::handle_modal(ctx, modal, &self.data).await
            }
            _ if id.starts_with("session_rename_modal:") => {
                commands::stats::bedwars::handle_rename_modal(ctx, modal, &self.data).await
            }
            _ if id.starts_with("strike_author_modal:") => {
                commands::admin::strike::handle_strike_author_modal(ctx, modal, &self.data).await
            }
            _ if id.starts_with("session_duels_rename_modal:") => {
                commands::stats::duels::handle_rename_modal(ctx, modal, &self.data).await
            }
            _ if id.starts_with("evidence_replay_modal:") => {
                commands::blacklist::evidence_post::menu::handle_replay_modal(
                    ctx, modal, &self.data,
                )
                .await
            }
            _ if id.starts_with("evidence_media_modal:") => {
                commands::blacklist::evidence_post::menu::handle_media_modal(ctx, modal, &self.data)
                    .await
            }
            _ if id.starts_with("evc_reason:") => {
                commands::blacklist::evidence_post::confirm::handle_reason_modal(
                    ctx, modal, &self.data,
                )
                .await
            }
            _ if id.starts_with("evid_query:") => {
                commands::blacklist::evidence_attach::handle_search_modal(ctx, modal, &self.data)
                    .await
            }
            _ if id.starts_with("mt_reason:") => {
                commands::blacklist::tag::handle_manage_reason_modal(ctx, modal, &self.data).await
            }
            _ if id.starts_with("mt_expiry:") => {
                commands::blacklist::tag::handle_manage_expiry_modal(ctx, modal, &self.data).await
            }
            _ if id.starts_with("mt_ereason_m:") => {
                commands::blacklist::tag::handle_manage_edit_reason_modal(ctx, modal, &self.data)
                    .await
            }
            _ if id.starts_with("mt_etyper:") => {
                commands::blacklist::tag::handle_manage_edit_type_modal(ctx, modal, &self.data)
                    .await
            }
            _ if id.starts_with("manage_register_modal:") => {
                commands::admin::manage::handle_register_modal(ctx, modal, &self.data).await
            }
            _ if id.starts_with("manage_transfer_modal:") => {
                commands::admin::transfer::handle_modal(ctx, modal, &self.data).await
            }
            _ if id.starts_with("manage_reviews_modal:") => {
                commands::admin::review_scores::handle_modal(ctx, modal, &self.data).await
            }
            _ if id.starts_with("manage_dev_rate_limit_modal:") => {
                commands::admin::manage::handle_dev_rate_limit_modal(ctx, modal, &self.data).await
            }
            _ if strip_panel_prefix(id).is_some_and(|a| a.starts_with("add_account_modal:")) => {
                commands::admin::accounts_panel::handle_add_account_modal(ctx, modal, &self.data)
                    .await
            }
            _ if strip_panel_prefix(id).is_some_and(|a| a.starts_with("add_code_modal:")) => {
                commands::admin::accounts_panel::handle_add_code_modal(ctx, modal, &self.data).await
            }
            _ => Ok(()),
        }
    }

    async fn handle_interaction(&self, ctx: &Context, interaction: Interaction) {
        let result = match &interaction {
            Interaction::Command(command) => self.handle_command(ctx, command).await,
            Interaction::Component(component) => self.handle_component(ctx, component).await,
            Interaction::Modal(modal) => self.handle_modal(ctx, modal).await,
            Interaction::Autocomplete(command) => self.handle_autocomplete(ctx, command).await,
            _ => return,
        };

        if let Err(e) = result {
            log_failure(&interaction, &e);

            let container = CreateComponent::Container(
                CreateContainer::new(vec![crate::utils::text(
                    "## Something went wrong\nAn unexpected error occurred. Please try again later.",
                )])
                .accent_color(crate::commands::blacklist::channel::COLOR_ERROR),
            );
            let response = CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                    .components(vec![container.clone()]),
            );
            let followup = CreateInteractionResponseFollowup::new()
                .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                .components(vec![container]);

            let error_response_result = match &interaction {
                Interaction::Command(cmd) => cmd.create_response(&ctx.http, response).await,
                Interaction::Component(cmp) => cmp.create_response(&ctx.http, response).await,
                Interaction::Modal(modal) => modal.create_response(&ctx.http, response).await,
                _ => Ok(()),
            };
            if let Err(e) = error_response_result {
                tracing::debug!("Initial error response rejected, trying follow-up: {e}");
                let followup_result = match &interaction {
                    Interaction::Command(cmd) => {
                        cmd.create_followup(&ctx.http, followup).await.map(|_| ())
                    }
                    Interaction::Component(cmp) => {
                        cmp.create_followup(&ctx.http, followup).await.map(|_| ())
                    }
                    Interaction::Modal(modal) => {
                        modal.create_followup(&ctx.http, followup).await.map(|_| ())
                    }
                    _ => Ok(()),
                };
                if let Err(e) = followup_result {
                    tracing::error!("Failed to send error response: {e}");
                }
            }
        }
    }
}

#[async_trait]
impl EventHandler for Handler {
    async fn dispatch(&self, ctx: &Context, event: &FullEvent) {
        match event {
            FullEvent::Ready { data_about_bot, .. } => {
                tracing::info!("Bot connected as {}", data_about_bot.user.name);
                match Command::set_global_commands(&ctx.http, &Self::commands()).await {
                    Ok(cmds) => tracing::info!("Registered {} global commands", cmds.len()),
                    Err(e) => tracing::error!("Failed to register global commands: {}", e),
                }
                if let Some(guild_id) = self.data.home_guild_id
                    && let Err(e) = guild_id
                        .create_command(&ctx.http, commands::blacklist::evidence_attach::register())
                        .await
                {
                    tracing::error!("Failed to register evidence context menu: {}", e);
                }
                // Ready fires again after every session invalidation; the tasks must not stack.
                self.background_started
                    .call_once(|| self.start_background_tasks(ctx));
            }
            FullEvent::GuildCreate { guild, .. } => {
                self.data
                    .guild_member_counts
                    .lock()
                    .unwrap()
                    .insert(guild.id, guild.member_count);
            }
            FullEvent::GuildDelete { incomplete, .. } if !incomplete.unavailable => {
                self.data
                    .guild_member_counts
                    .lock()
                    .unwrap()
                    .remove(&incomplete.id);
            }
            FullEvent::ThreadCreate { thread, .. } => {
                commands::blacklist::evidence_post::index::on_thread_create(
                    ctx, &self.data, thread,
                )
                .await;
            }
            FullEvent::ThreadDelete { thread, .. } => {
                commands::blacklist::evidence_post::index::on_thread_delete(&self.data, thread.id)
                    .await;
            }
            FullEvent::Message { new_message, .. } => {
                crate::events::review_guard_message(ctx, &self.data, new_message).await;
            }
            FullEvent::InteractionCreate { interaction, .. } => {
                let Some(invocation) = invocation_of(interaction) else {
                    return;
                };
                self.data
                    .active_interactions
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                invocation
                    .scope(self.handle_interaction(ctx, interaction.clone()))
                    .await;
                self.data
                    .active_interactions
                    .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SLASH_COMMAND: u8 = 1;
    const SUBCOMMAND: u8 = 1;
    const STRING_OPTION: u8 = 3;

    fn command_data(options: serde_json::Value) -> CommandData {
        serde_json::from_value(json!({
            "id": "1",
            "name": "tag",
            "type": SLASH_COMMAND,
            "options": options,
        }))
        .unwrap()
    }

    #[test]
    fn command_names_include_the_subcommand_but_not_its_values() {
        let data = command_data(json!([{
            "name": "add",
            "type": SUBCOMMAND,
            "options": [{"name": "player", "type": STRING_OPTION, "value": "Coral"}],
        }]));
        assert_eq!(command_name(&data), "tag add");
    }

    #[test]
    fn command_names_without_a_subcommand_stay_bare() {
        let data = command_data(json!([
            {"name": "player", "type": STRING_OPTION, "value": "Coral"},
        ]));
        assert_eq!(command_name(&data), "tag");
    }
}
