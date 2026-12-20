use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serenity::all::*;
use serenity::async_trait;

use database::{Database, Member};

use crate::api::CoralApiClient;
use crate::commands;

pub use database::AccessRank;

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
    pub owner_ids: Vec<u64>,
    pub home_guild_id: Option<GuildId>,
    pub redis_url: String,
    pub redis: Option<coral_redis::RedisPool>,
    pub sync_cooldowns: Arc<Mutex<HashMap<UserId, Instant>>>,
    pub job_cancel_tokens: Arc<Mutex<HashMap<i64, crate::service::CancelToken>>>,
    pub active_interactions: Arc<std::sync::atomic::AtomicUsize>,
    pub feeds: crate::feeds::Feeds,
}

impl Data {
    pub fn is_owner(&self, user_id: u64) -> bool {
        self.owner_ids.contains(&user_id)
    }
}

static STARTUP_DONE: AtomicBool = AtomicBool::new(false);

struct InteractionGuard(Arc<AtomicUsize>);

impl InteractionGuard {
    fn enter(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(counter))
    }
}

impl Drop for InteractionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub struct Handler {
    data: Data,
}

impl Handler {
    pub fn new(data: Data) -> Self {
        Self { data }
    }

    fn commands() -> Vec<CreateCommand<'static>> {
        Vec::new()
    }

    async fn handle_command(
        &self,
        _ctx: &Context,
        _command: &CommandInteraction,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn handle_component(
        &self,
        ctx: &Context,
        component: &ComponentInteraction,
    ) -> anyhow::Result<()> {
        let id = component.data.custom_id.as_str();
        tracing::debug!("component interaction: {id}");

        if let Some(action) = id.strip_prefix("link_") {
            return self.handle_link_component(ctx, component, action).await;
        }

        match id {
            "setup_link" => {
                commands::user::link::handle_link_button(ctx, component, &self.data).await
            }
            _ => {
                tracing::warn!("unhandled component interaction: {id}");
                Ok(())
            }
        }
    }

    async fn handle_link_component(
        &self,
        ctx: &Context,
        component: &ComponentInteraction,
        action: &str,
    ) -> anyhow::Result<()> {
        use commands::admin::accounts_panel;
        match action {
            _ if action.starts_with("swap_primary:") => {
                accounts_panel::handle_swap_primary(ctx, component, &self.data).await
            }
            _ if action.starts_with("link_new:") => {
                accounts_panel::handle_link_new(ctx, component, &self.data).await
            }
            _ if action.starts_with("link_pick:") => {
                accounts_panel::handle_link_pick(ctx, component, &self.data).await
            }
            _ if action.starts_with("add_account:") => {
                accounts_panel::handle_add_account_button(ctx, component, &self.data).await
            }
            _ if action.starts_with("add_code:") => {
                accounts_panel::handle_add_code_button(ctx, component, &self.data).await
            }
            _ if action.starts_with("remove_account:") => {
                accounts_panel::handle_remove_account(ctx, component, &self.data).await
            }
            _ if action.starts_with("force_add:") => {
                accounts_panel::handle_force_add(ctx, component, &self.data).await
            }
            _ if action.starts_with("cancel_add:") => {
                accounts_panel::handle_cancel_add(ctx, component, &self.data).await
            }
            _ if action.starts_with("accounts_back:") => {
                accounts_panel::handle_accounts_back_generic(ctx, component, &self.data).await
            }
            _ => {
                tracing::warn!("unhandled link component: {action}");
                Ok(())
            }
        }
    }

    async fn handle_modal(&self, ctx: &Context, modal: &ModalInteraction) -> anyhow::Result<()> {
        let id = modal.data.custom_id.as_str();

        match id {
            _ if id.starts_with("link_add_account_modal:") => {
                commands::admin::accounts_panel::handle_add_account_modal(ctx, modal, &self.data)
                    .await
            }
            _ if id.starts_with("link_add_code_modal:") => {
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
            _ => return,
        };

        if let Err(e) = result {
            tracing::error!("Interaction error: {e}");

            let container = CreateComponent::Container(
                CreateContainer::new(vec![crate::utils::text(
                    "## Something went wrong\nAn unexpected error occurred. Please try again later.",
                )])
                .accent_color(crate::interact::COLOR_ERROR),
            );
            let response = CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                    .components(vec![container]),
            );

            let error_response_result = match interaction {
                Interaction::Command(cmd) => cmd.create_response(&ctx.http, response).await,
                Interaction::Component(cmp) => cmp.create_response(&ctx.http, response).await,
                Interaction::Modal(modal) => modal.create_response(&ctx.http, response).await,
                _ => Ok(()),
            };
            if let Err(e) = error_response_result {
                tracing::error!("Failed to send error response: {e}");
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
                if STARTUP_DONE.swap(true, Ordering::SeqCst) {
                    return;
                }
                let ctx = ctx.clone();
                let data = self.data.clone();
                crate::events::spawn_sync_subscriber(ctx.clone(), data.clone());
                crate::jobs::spawn_startup_sweep(ctx.clone(), data.clone());
                tokio::spawn(async move { crate::service::startup_sync(ctx, data).await });
            }
            FullEvent::InteractionCreate { interaction, .. } => {
                let _guard = InteractionGuard::enter(&self.data.active_interactions);
                self.handle_interaction(ctx, interaction.clone()).await;
            }
            FullEvent::GuildMemberAddition { new_member, .. } => {
                if let Err(e) =
                    commands::user::link::handle_guild_join(ctx, new_member, &self.data).await
                {
                    tracing::error!("Guild join handler error: {}", e);
                }
            }
            FullEvent::GuildMemberUpdate { event, .. } => {
                if !event.user.bot() && event.user.id != ctx.cache.current_user().id {
                    let ctx = ctx.clone();
                    let data = self.data.clone();
                    let guild_id = event.guild_id;
                    let user_id = event.user.id;
                    tokio::spawn(async move {
                        crate::service::handle_member_update(&ctx, &data, guild_id, user_id).await
                    });
                }
            }
            FullEvent::Message { new_message, .. } => {
                crate::service::handle_message_activity(ctx, &self.data, new_message);
                crate::review_media::relay_thread_media(&self.data, new_message);
            }
            _ => {}
        }
    }
}
