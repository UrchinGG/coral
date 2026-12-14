use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use serenity::all::*;

use database::{CLIENT_RETENTION_DAYS, MinecraftClient, MinecraftClientRepository};

use super::{integer_option, invoker_rank};
use crate::framework::{AccessRank, Data};
use crate::interact;
use crate::utils::{separator, text};

pub const SUBCOMMAND_NAME: &str = "mcclients";
const MAX_DAYS: i64 = CLIENT_RETENTION_DAYS as i64;
const SHOWN: i64 = 15;
const USER_AGENT_CHARS: usize = 100;

pub fn register() -> CreateCommandOption<'static> {
    CreateCommandOption::new(
        CommandOptionType::SubCommand,
        SUBCOMMAND_NAME,
        "Show which user agents use Minecraft sign-in",
    )
    .add_sub_option(
        CreateCommandOption::new(
            CommandOptionType::Integer,
            "days",
            format!("How many days back to look (default and most {MAX_DAYS})"),
        )
        .min_int_value(1)
        .max_int_value(MAX_DAYS),
    )
}

pub async fn run(
    ctx: &Context,
    command: &CommandInteraction,
    data: &Data,
    options: &[CommandDataOption],
) -> Result<()> {
    if invoker_rank(data, command.user.id.get()).await? < AccessRank::Admin {
        return interact::send_error(
            ctx,
            command,
            "Missing permission",
            "Only admins can check Minecraft sign-in clients",
        )
        .await;
    }
    let days = integer_option(options, "days")
        .unwrap_or(MAX_DAYS)
        .clamp(1, MAX_DAYS);

    command.defer_ephemeral(&ctx.http).await?;
    let clients = MinecraftClientRepository::new(data.db.pool())
        .user_agents(Utc::now() - TimeDelta::days(days), SHOWN)
        .await?;

    let mut parts = vec![text(heading(days, &clients))];
    if !clients.is_empty() {
        parts.push(separator());
        parts.push(text(client_lines(&clients)));
    }
    command
        .edit_response(
            &ctx.http,
            EditInteractionResponse::new()
                .flags(MessageFlags::IS_COMPONENTS_V2)
                .allowed_mentions(CreateAllowedMentions::new())
                .components(vec![CreateComponent::Container(CreateContainer::new(
                    parts,
                ))]),
        )
        .await?;
    Ok(())
}

fn heading(days: i64, clients: &[MinecraftClient]) -> String {
    let agents = clients.first().map_or(0, |client| client.agents);
    format!(
        "### Minecraft sign-in clients\n-# Last {days} days: {agents} user {}, \
         counting sign-in calls and requests made with sign-in tokens",
        if agents == 1 { "agent" } else { "agents" }
    )
}

fn client_lines(clients: &[MinecraftClient]) -> String {
    let mut lines: Vec<String> = clients.iter().map(client_line).collect();
    let agents = clients.first().map_or(0, |client| client.agents);
    let hidden = agents - clients.len() as i64;
    if hidden > 0 {
        lines.push(format!("-# and {hidden} more"));
    }
    lines.join("\n")
}

fn client_line(client: &MinecraftClient) -> String {
    let agent = client
        .user_agent
        .as_deref()
        .map(|agent| format!("`{}`", code(agent)))
        .unwrap_or_else(|| "*no user agent*".to_owned());
    format!(
        "{agent}\n-# {} · {} · {} · last {}",
        count(client.players, "player"),
        count(client.requests, "request"),
        count(client.sign_ins, "sign-in"),
        stamp(client.last_seen),
    )
}

fn count(n: i64, noun: &str) -> String {
    match n {
        1 => format!("1 {noun}"),
        _ => format!("{n} {noun}s"),
    }
}

fn stamp(at: DateTime<Utc>) -> String {
    format!("<t:{}:R>", at.timestamp())
}

fn code(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|c| *c != '`').collect();
    match cleaned.chars().count() > USER_AGENT_CHARS {
        true => format!(
            "{}…",
            cleaned.chars().take(USER_AGENT_CHARS).collect::<String>()
        ),
        false => cleaned,
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn client(user_agent: Option<&str>, players: i64, agents: i64) -> MinecraftClient {
        MinecraftClient {
            user_agent: user_agent.map(str::to_owned),
            sign_ins: 3,
            requests: 1,
            players,
            last_seen: Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap(),
            agents,
        }
    }

    #[test]
    fn an_empty_window_reads_as_no_agents() {
        assert_eq!(
            heading(14, &[]),
            "### Minecraft sign-in clients\n-# Last 14 days: 0 user agents, \
             counting sign-in calls and requests made with sign-in tokens"
        );
    }

    #[test]
    fn each_agent_shows_its_players_requests_and_sign_ins() {
        let clients = [
            client(Some("Mod/1.2 (+https://x.y)"), 1, 3),
            client(None, 0, 3),
        ];
        assert_eq!(
            client_lines(&clients),
            "`Mod/1.2 (+https://x.y)`\n\
             -# 1 player · 1 request · 3 sign-ins · last <t:1797249600:R>\n\
             *no user agent*\n\
             -# 0 players · 1 request · 3 sign-ins · last <t:1797249600:R>\n\
             -# and 1 more"
        );
    }

    #[test]
    fn long_agents_are_cut_and_lose_backticks() {
        assert_eq!(code("a`b"), "ab");
        let long = "x".repeat(USER_AGENT_CHARS + 5);
        assert_eq!(code(&long).chars().count(), USER_AGENT_CHARS + 1);
        assert!(code(&long).ends_with('…'));
    }
}
