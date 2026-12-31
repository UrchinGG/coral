use anyhow::Result;
use serenity::all::*;

use database::{MemberRepository, Review, ReviewRepository};

use super::render::{self, ReviewInfo};
use crate::framework::Data;
use crate::interact;

pub const SUBCOMMAND_NAME: &str = "info";

pub fn register() -> CreateCommandOption<'static> {
    CreateCommandOption::new(
        CommandOptionType::SubCommand,
        SUBCOMMAND_NAME,
        "See who submitted the tag review in this thread and who voted on it",
    )
}

pub async fn run(
    ctx: &Context,
    command: &CommandInteraction,
    data: &Data,
    review: &Review,
) -> Result<()> {
    let Some(loaded) = super::load_live(ctx, data, review.id).await? else {
        return interact::send_deferred_error(
            ctx,
            command,
            "Error",
            "This review is still being posted. Try again in a moment.",
        )
        .await;
    };
    let repo = ReviewRepository::new(data.db.pool());
    let info = ReviewInfo {
        submitter: MemberRepository::new(data.db.pool())
            .get_by_discord_id(review.submitter_id)
            .await?,
        votes: repo.active_votes(review.id).await?,
        requests: repo.open_requests(review.id).await?,
        edits: repo.revision_count(review.id).await? - 1,
        paused: repo.edit_session(review.id).await?.is_some(),
    };
    command
        .edit_response(
            &ctx.http,
            EditInteractionResponse::new()
                .flags(MessageFlags::IS_COMPONENTS_V2)
                .components(render::review_info(&loaded, &info)),
        )
        .await?;
    Ok(())
}
