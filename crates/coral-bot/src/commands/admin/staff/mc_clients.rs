use anyhow::{Result, anyhow};
use chrono::{DateTime, TimeDelta, Utc};
use serenity::all::*;

use database::{CLIENT_RETENTION_DAYS, MinecraftClient, MinecraftClientRepository};

use super::{integer_option, invoker_rank};
use crate::framework::{AccessRank, Data};
use crate::interact;
use crate::utils::{separator, text};

pub const SUBCOMMAND_NAME: &str = "mcclients";
pub const PAGE_PREFIX: &str = "staff_mcclients:";
const MAX_DAYS: i64 = CLIENT_RETENTION_DAYS as i64;
const PAGE_SIZE: i64 = 10;
const USER_AGENT_CHARS: usize = 100;
const MISSING_PERMISSION: &str = "Only admins can check Minecraft sign-in clients";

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
        return interact::send_error(ctx, command, "Missing permission", MISSING_PERMISSION).await;
    }
    let days = integer_option(options, "days")
        .unwrap_or(MAX_DAYS)
        .clamp(1, MAX_DAYS);
    command.defer_ephemeral(&ctx.http).await?;
    let parts = view(data, days, 0).await?;
    command.edit_response(&ctx.http, response(parts)).await?;
    Ok(())
}

pub async fn handle_page(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    if invoker_rank(data, component.user.id.get()).await? < AccessRank::Admin {
        return interact::send_component_error(
            ctx,
            component,
            "Missing permission",
            MISSING_PERMISSION,
        )
        .await;
    }
    let (days, page) =
        interact::parse_ids(&component.data.custom_id).ok_or_else(|| anyhow!("Invalid ID"))?;
    component
        .create_response(&ctx.http, CreateInteractionResponse::Acknowledge)
        .await?;
    let days = (days as i64).clamp(1, MAX_DAYS);
    let parts = view(data, days, page.parse().unwrap_or(0)).await?;
    component.edit_response(&ctx.http, response(parts)).await?;
    Ok(())
}

fn response(parts: Vec<CreateContainerComponent<'static>>) -> EditInteractionResponse<'static> {
    EditInteractionResponse::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .allowed_mentions(CreateAllowedMentions::new())
        .components(vec![CreateComponent::Container(CreateContainer::new(
            parts,
        ))])
}

async fn view(data: &Data, days: i64, page: i64) -> Result<Vec<CreateContainerComponent<'static>>> {
    let repo = MinecraftClientRepository::new(data.db.pool());
    let since = Utc::now() - TimeDelta::days(days);
    let mut page = page.max(0);
    let mut clients = repo.user_agents(since, PAGE_SIZE, page * PAGE_SIZE).await?;
    if clients.is_empty() && page > 0 {
        page = 0;
        clients = repo.user_agents(since, PAGE_SIZE, 0).await?;
    }
    let agents = clients.first().map_or(0, |client| client.agents);
    let pages = page_count(agents);

    let mut parts = vec![text(heading(days, agents, page, pages))];
    if clients.is_empty() {
        return Ok(parts);
    }
    parts.push(separator());
    parts.push(text(
        clients
            .iter()
            .map(client_line)
            .collect::<Vec<_>>()
            .join("\n"),
    ));
    if pages > 1 {
        parts.push(page_buttons(days, page, pages));
    }
    Ok(parts)
}

fn page_count(agents: i64) -> i64 {
    (agents.max(0) as u64).div_ceil(PAGE_SIZE as u64).max(1) as i64
}

fn heading(days: i64, agents: i64, page: i64, pages: i64) -> String {
    let noun = if agents == 1 { "agent" } else { "agents" };
    let paging = match pages > 1 {
        true => format!(" • page {} of {pages}", page + 1),
        false => String::new(),
    };
    format!(
        "### Minecraft sign-in clients\n-# Last {days} days: {agents} user {noun}{paging}\n\
         -# Counts sign-in calls and requests made with sign-in tokens"
    )
}

fn page_buttons(days: i64, page: i64, pages: i64) -> CreateContainerComponent<'static> {
    let prev = CreateButton::new(page_id(days, page - 1))
        .label("Prev")
        .style(ButtonStyle::Secondary)
        .disabled(page == 0);
    let next = CreateButton::new(page_id(days, page + 1))
        .label("Next")
        .style(ButtonStyle::Secondary)
        .disabled(page + 1 >= pages);
    CreateContainerComponent::ActionRow(CreateActionRow::buttons(vec![prev, next]))
}

fn page_id(days: i64, page: i64) -> String {
    format!("{PAGE_PREFIX}{days}:{}", page.max(0))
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
    fn pages_hold_ten_agents_and_never_drop_below_one() {
        assert_eq!(page_count(0), 1);
        assert_eq!(page_count(10), 1);
        assert_eq!(page_count(11), 2);
        assert_eq!(page_count(41), 5);
    }

    #[test]
    fn the_heading_names_the_page_only_when_there_are_several() {
        assert_eq!(
            heading(14, 0, 0, 1),
            "### Minecraft sign-in clients\n-# Last 14 days: 0 user agents\n\
             -# Counts sign-in calls and requests made with sign-in tokens"
        );
        assert_eq!(
            heading(7, 41, 1, 5),
            "### Minecraft sign-in clients\n-# Last 7 days: 41 user agents • page 2 of 5\n\
             -# Counts sign-in calls and requests made with sign-in tokens"
        );
    }

    #[test]
    fn each_agent_shows_its_players_requests_and_sign_ins() {
        assert_eq!(
            client_line(&client(Some("Mod/1.2 (+https://x.y)"), 1, 3)),
            "`Mod/1.2 (+https://x.y)`\n\
             -# 1 player · 1 request · 3 sign-ins · last <t:1797249600:R>"
        );
        assert_eq!(
            client_line(&client(None, 0, 3)),
            "*no user agent*\n\
             -# 0 players · 1 request · 3 sign-ins · last <t:1797249600:R>"
        );
    }

    #[test]
    fn buttons_carry_the_window_and_the_page() {
        assert_eq!(page_id(14, 2), "staff_mcclients:14:2");
        assert_eq!(page_id(3, -1), "staff_mcclients:3:0");
        assert_eq!(
            interact::parse_ids(&page_id(14, 2)),
            Some((14, "2".to_owned()))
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
