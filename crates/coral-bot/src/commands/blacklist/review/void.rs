use anyhow::Result;
use serenity::all::*;

use database::{Review, ReviewError, ReviewRepository, ReviewStatus};

use super::{custom_id, render};
use crate::audit;
use crate::commands::blacklist::channel::tag_label;
use crate::framework::{AccessRank, Data};
use crate::interact;
use crate::utils::text;

pub const SUBCOMMAND_NAME: &str = "void";

pub fn register() -> CreateCommandOption<'static> {
    CreateCommandOption::new(
        CommandOptionType::SubCommand,
        SUBCOMMAND_NAME,
        "Void the tag review in this thread",
    )
}

pub async fn run(
    ctx: &Context,
    command: &CommandInteraction,
    data: &Data,
    review: &Review,
) -> Result<()> {
    let refusal = match review.status {
        ReviewStatus::Open => None,
        ReviewStatus::Voided => Some("This review was already voided."),
        _ => Some("Only open reviews can be voided."),
    };
    if let Some(refusal) = refusal {
        return interact::send_deferred_error(ctx, command, "Error", refusal).await;
    }
    let player = player_name(ctx, data, review).await?;
    let mut parts = vec![text(format!(
        "Void this review of `{player}`? It will close without applying the tag, and nobody will be scored."
    ))];
    if review.hide_username {
        parts.push(text(format!(
            "-# Submitted anonymously by <@{}>.",
            review.submitter_id
        )));
    }
    parts.push(CreateContainerComponent::ActionRow(
        CreateActionRow::buttons(vec![
            CreateButton::new(custom_id("void_go", review.id))
                .label("Void review")
                .style(ButtonStyle::Danger),
        ]),
    ));
    command
        .edit_response(
            &ctx.http,
            EditInteractionResponse::new()
                .flags(MessageFlags::IS_COMPONENTS_V2)
                .components(vec![CreateComponent::Container(CreateContainer::new(
                    parts,
                ))]),
        )
        .await?;
    Ok(())
}

pub async fn confirm(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
    review_id: i64,
) -> Result<()> {
    let staff = component.user.id.get();
    component
        .create_response(&ctx.http, CreateInteractionResponse::Acknowledge)
        .await?;
    if super::super::tag::get_rank(data, staff).await? < AccessRank::Helper {
        return interact::edit_component(
            ctx,
            component,
            render::simple("Only helpers and above can use /review void"),
        )
        .await;
    }
    let repo = ReviewRepository::new(data.db.pool());
    let message = match repo.void(review_id, staff as i64).await {
        Ok(review) => {
            audit::record(
                data,
                staff,
                "void_review",
                review.id,
                serde_json::json!({ "player": review.player_uuid }),
            )
            .await;
            super::resolve::announce(ctx, data, &review, "voided", Some(staff)).await;
            super::resolve::close_out(ctx, data, &review).await;
            let label = match repo.live_revision(review.id).await? {
                Some(revision) => tag_label(&revision.tag_type),
                None => String::new(),
            };
            format!(
                "You **voided** the review of the {label} tag on `{}`.",
                player_name(ctx, data, &review).await?
            )
        }
        Err(ReviewError::WrongStatus(ReviewStatus::Voided)) => {
            "This review was already voided.".to_string()
        }
        Err(ReviewError::WrongStatus(_)) => "Only open reviews can be voided.".to_string(),
        Err(e) => return Err(anyhow::anyhow!("{e:?}")),
    };
    interact::edit_component(ctx, component, render::simple(message)).await
}

async fn player_name(ctx: &Context, data: &Data, review: &Review) -> Result<String> {
    Ok(super::load_live(ctx, data, review.id)
        .await?
        .map(|loaded| loaded.username)
        .unwrap_or_else(|| review.player_uuid.clone()))
}
