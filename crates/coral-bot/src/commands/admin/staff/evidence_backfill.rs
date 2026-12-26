use anyhow::Result;
use serenity::all::*;
use tokio::sync::Mutex;

use super::invoker_rank;
use crate::commands::blacklist::review::staff_ping;
use crate::framework::{AccessRank, Data};
use crate::interact;
use crate::utils::text;

pub const SUBCOMMAND_NAME: &str = "evidencebackfill";
const MISSING_PERMISSION: &str = "Only admins can backfill evidence posts";

static RUNNING: Mutex<()> = Mutex::const_new(());

pub fn register() -> CreateCommandOption<'static> {
    CreateCommandOption::new(
        CommandOptionType::SubCommand,
        SUBCOMMAND_NAME,
        "Create missing evidence posts for accepted tag reviews",
    )
}

pub async fn run(ctx: &Context, command: &CommandInteraction, data: &Data) -> Result<()> {
    if invoker_rank(data, command.user.id.get()).await? < AccessRank::Admin {
        return interact::send_error(ctx, command, "Missing permission", MISSING_PERMISSION).await;
    }
    let Ok(_running) = RUNNING.try_lock() else {
        return interact::send_error(ctx, command, "Error", "A backfill is already running").await;
    };
    command.defer_ephemeral(&ctx.http).await?;
    let totals = staff_ping::backfill(ctx, data, command.user.id.get()).await?;
    let summary = format!(
        "Filled in {} evidence posts. {} are missing some evidence and {} reviews failed.",
        totals.created, totals.incomplete, totals.failed
    );
    // A long run can outlive the interaction, so the log keeps the totals too.
    tracing::info!("Evidence backfill finished: {summary}");
    command
        .edit_response(
            &ctx.http,
            EditInteractionResponse::new()
                .flags(MessageFlags::IS_COMPONENTS_V2)
                .components(vec![CreateComponent::Container(CreateContainer::new(
                    vec![text(summary)],
                ))]),
        )
        .await?;
    Ok(())
}
