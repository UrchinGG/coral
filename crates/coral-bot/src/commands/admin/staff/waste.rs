use std::collections::HashMap;

use anyhow::Result;
use chrono::{DateTime, Utc};
use coral_redis::waste::{
    self, ALLOWANCE, Block, CHARGE_DAYS, PEAK_DAYS, REFILL_PER_DAY, Reason, Tally, block_length,
};
use serenity::all::*;

use database::{CacheRepository, MemberRepository};

use super::{invoker_rank, user_option};
use crate::framework::{AccessRank, Data};
use crate::interact;
use crate::utils::{separator, text};

pub const SUBCOMMAND_NAME: &str = "waste";
const TOP_PLAYERS: usize = 8;
const TOP_CLIENTS: usize = 3;
const USER_AGENT_CHARS: usize = 80;

struct Standing {
    block: Option<Block>,
    strikes: i64,
    spent: f64,
    peak: f64,
}

pub fn register() -> CreateCommandOption<'static> {
    CreateCommandOption::new(
        CommandOptionType::SubCommand,
        SUBCOMMAND_NAME,
        "Show why a member's key is charged for wasting Hypixel calls",
    )
    .add_sub_option(
        CreateCommandOption::new(CommandOptionType::User, "user", "Member whose key to check")
            .required(true),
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
            "Only admins can check Hypixel waste",
        )
        .await;
    }
    let Some(target_id) = user_option(options) else {
        return interact::send_error(ctx, command, "Missing user", "Pick a member to check").await;
    };
    let Some(member) = MemberRepository::new(data.db.pool())
        .get_by_discord_id(target_id as i64)
        .await?
    else {
        return interact::send_error(
            ctx,
            command,
            "No account",
            "That user has no Urchin account",
        )
        .await;
    };

    command.defer_ephemeral(&ctx.http).await?;
    let now = Utc::now();
    let mut conn = data.redis.connection();
    let standing = Standing {
        block: waste::block(&mut conn, member.id).await?,
        strikes: waste::strikes(&mut conn, member.id).await?,
        spent: waste::spent(&mut conn, member.id, now).await?,
        peak: waste::peak_of(&mut conn, member.id, now).await?,
    };
    let tallies = waste::member_tallies(&mut conn, member.id, now, CHARGE_DAYS).await?;
    let players = waste::charged_players(&mut conn, member.id, now, CHARGE_DAYS).await?;
    let shown: Vec<String> = players
        .iter()
        .take(TOP_PLAYERS)
        .map(|(uuid, _)| uuid.clone())
        .collect();
    let names = CacheRepository::new(data.db.pool())
        .usernames(&shown)
        .await?;

    let mut parts = vec![
        text(format!("### Hypixel waste for <@{target_id}>")),
        text(standing_lines(&standing)),
        separator(),
        text(charge_lines(&tallies)),
    ];
    if !players.is_empty() {
        parts.push(text(player_lines(&players, &names)));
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

fn standing_lines(standing: &Standing) -> String {
    let status = match standing.block {
        Some(block) => format!(
            "Blocked since {} until {} ({})",
            stamp(block.blocked_at, 'f'),
            stamp(block.until, 'f'),
            stamp(block.until, 'R'),
        ),
        None => "Not blocked".to_owned(),
    };
    let next = block_length(standing.strikes + 1).num_days();
    [
        format!("**Status** {status}"),
        format!(
            "**Allowance** {} of {} spent, refills {} a day",
            standing.spent.round() as i64,
            ALLOWANCE as i64,
            REFILL_PER_DAY as i64,
        ),
        format!(
            "**Peak** {} of {} in the last {PEAK_DAYS} days",
            standing.peak.round() as i64,
            ALLOWANCE as i64,
        ),
        format!(
            "**Strikes** {}, next block lasts {next} days",
            standing.strikes
        ),
    ]
    .join("\n")
}

fn stamp(at: DateTime<Utc>, style: char) -> String {
    format!("<t:{}:{style}>", at.timestamp())
}

fn reason_label(reason: Reason) -> &'static str {
    match reason {
        Reason::Lookup => "Lookups",
        Reason::Refresh => "Background refreshes",
        Reason::Unknown => "Unknown to Hypixel",
    }
}

fn charge_lines(tallies: &[Tally]) -> String {
    let total: i64 = tallies.iter().map(|tally| tally.charges).sum();
    let mut lines = vec![format!(
        "### Charges in the last {CHARGE_DAYS} days: {total}"
    )];
    if total == 0 {
        return lines.join("\n");
    }
    let reasons: Vec<String> = Reason::ALL
        .into_iter()
        .filter_map(|reason| {
            let charges: i64 = tallies
                .iter()
                .filter(|tally| tally.reason == reason)
                .map(|tally| tally.charges)
                .sum();
            (charges > 0).then(|| format!("**{}** {charges}", reason_label(reason)))
        })
        .collect();
    lines.push(reasons.join(" · "));
    let mut clients: HashMap<(Option<&str>, Option<&str>), i64> = HashMap::new();
    for tally in tallies {
        *clients
            .entry((tally.route.as_deref(), tally.user_agent.as_deref()))
            .or_insert(0) += tally.charges;
    }
    let mut clients: Vec<_> = clients.into_iter().collect();
    clients.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    lines.push("**Clients**".to_owned());
    lines.extend(
        clients
            .iter()
            .take(TOP_CLIENTS)
            .map(|((route, user_agent), charges)| {
                format!(
                    "`{}` `{}` {charges}",
                    code(route.unwrap_or("unknown route"), USER_AGENT_CHARS),
                    code(user_agent.unwrap_or("no user agent"), USER_AGENT_CHARS),
                )
            }),
    );
    if clients.len() > TOP_CLIENTS {
        lines.push(format!("-# and {} more", clients.len() - TOP_CLIENTS));
    }
    lines.join("\n")
}

fn player_lines(players: &[(String, i64)], names: &HashMap<String, String>) -> String {
    let shown: Vec<String> = players
        .iter()
        .take(TOP_PLAYERS)
        .map(|(uuid, charges)| {
            let name = names
                .get(uuid)
                .map(|name| name.replace('_', "\\_"))
                .unwrap_or_else(|| format!("`{}`", code(uuid, USER_AGENT_CHARS)));
            format!("{name} ×{charges}")
        })
        .collect();
    format!(
        "**Players** ({} in all)\n{}",
        players.len(),
        shown.join(", ")
    )
}

fn code(raw: &str, limit: usize) -> String {
    raw.chars().filter(|c| *c != '`').take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tally(reason: Reason, route: &str, user_agent: &str, charges: i64) -> Tally {
        Tally {
            member_id: 1,
            reason,
            route: Some(route.into()),
            user_agent: Some(user_agent.into()),
            charges,
        }
    }

    #[test]
    fn no_charges_reads_as_a_single_line() {
        assert_eq!(charge_lines(&[]), "### Charges in the last 7 days: 0");
    }

    #[test]
    fn charges_read_by_reason_then_by_client() {
        let tallies = [
            tally(Reason::Lookup, "/v3/player", "Mozilla/5.0", 5),
            tally(Reason::Unknown, "/v3/player", "Mozilla/5.0", 2),
            tally(Reason::Lookup, "/v3/cubelify", "over`lay", 9),
        ];
        assert_eq!(
            charge_lines(&tallies),
            "### Charges in the last 7 days: 16\n\
             **Lookups** 14 · **Unknown to Hypixel** 2\n\
             **Clients**\n\
             `/v3/cubelify` `overlay` 9\n\
             `/v3/player` `Mozilla/5.0` 7"
        );
    }

    #[test]
    fn players_show_names_where_known() {
        let players = vec![("aaa".to_owned(), 4), ("bbb".to_owned(), 1)];
        let names = HashMap::from([("aaa".to_owned(), "some_name".to_owned())]);
        assert_eq!(
            player_lines(&players, &names),
            "**Players** (2 in all)\nsome\\_name ×4, `bbb` ×1"
        );
    }

    #[test]
    fn a_standing_names_the_next_block() {
        let standing = Standing {
            block: None,
            strikes: 2,
            spent: 120.4,
            peak: 480.0,
        };
        assert_eq!(
            standing_lines(&standing),
            "**Status** Not blocked\n\
             **Allowance** 120 of 500 spent, refills 2500 a day\n\
             **Peak** 480 of 500 in the last 30 days\n\
             **Strikes** 2, next block lasts 28 days"
        );
    }
}
