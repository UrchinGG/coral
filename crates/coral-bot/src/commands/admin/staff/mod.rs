use anyhow::Result;
use serenity::all::*;

use database::MemberRepository;

use crate::framework::{AccessRank, AccessRankExt, Data};

pub mod evidence_backfill;
pub mod mc_clients;
pub mod tag_history;
pub mod tag_sources;
pub mod waste;

pub const COMMAND_NAME: &str = "staff";

pub fn register() -> CreateCommand<'static> {
    CreateCommand::new(COMMAND_NAME)
        .description("Staff tools")
        .add_option(evidence_backfill::register())
        .add_option(mc_clients::register())
        .add_option(tag_history::register())
        .add_option(tag_sources::register())
        .add_option(waste::register())
}

pub async fn run(ctx: &Context, command: &CommandInteraction, data: &Data) -> Result<()> {
    let Some((name, options)) = command.data.options.first().and_then(subcommand) else {
        return Ok(());
    };
    match name {
        evidence_backfill::SUBCOMMAND_NAME => evidence_backfill::run(ctx, command, data).await,
        mc_clients::SUBCOMMAND_NAME => mc_clients::run(ctx, command, data, options).await,
        tag_history::SUBCOMMAND_NAME => tag_history::run(ctx, command, data, options).await,
        tag_sources::SUBCOMMAND_NAME => tag_sources::run(ctx, command, data, options).await,
        waste::SUBCOMMAND_NAME => waste::run(ctx, command, data, options).await,
        _ => Ok(()),
    }
}

fn subcommand(option: &CommandDataOption) -> Option<(&str, &[CommandDataOption])> {
    match &option.value {
        CommandDataOptionValue::SubCommand(options) => Some((option.name.as_str(), options)),
        _ => None,
    }
}

async fn invoker_rank(data: &Data, user_id: u64) -> Result<AccessRank> {
    if data.is_owner(user_id) {
        return Ok(AccessRank::Owner);
    }
    let member = MemberRepository::new(data.db.pool())
        .get_by_discord_id(user_id as i64)
        .await?;
    Ok(AccessRank::of(data, user_id, member.as_ref()))
}

fn user_option(options: &[CommandDataOption]) -> Option<u64> {
    options
        .iter()
        .find(|o| o.name == "user")
        .and_then(|o| match &o.value {
            CommandDataOptionValue::User(id) => Some(id.get()),
            _ => None,
        })
}

fn integer_option(options: &[CommandDataOption], name: &str) -> Option<i64> {
    options
        .iter()
        .find(|o| o.name == name)
        .and_then(|o| o.value.as_i64())
}
