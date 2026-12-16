use std::{ops::Range, sync::Arc};

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use serenity::all::*;

use database::{Leaderboard, LeaderboardRepository, LeaderboardRow, Period};

use crate::{
    framework::Data,
    utils::{format_number, separator, text},
};

pub const SELECT_PREFIX: &str = "lb:";

const TOP: usize = 10;
const NEIGHBOURS: usize = 3;
const CACHE_TTL: TimeDelta = TimeDelta::minutes(5);
const PERIODS: [Option<Period>; 3] = [None, Some(Period::Monthly), Some(Period::Weekly)];

type Page = Vec<CreateComponent<'static>>;
type Ranking = Arc<Vec<LeaderboardRow>>;
pub type LeaderboardCache = std::collections::HashMap<View, (Ranking, DateTime<Utc>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct View {
    board: Leaderboard,
    period: Option<Period>,
    tag: Option<&'static str>,
}

impl View {
    fn new(board: Leaderboard, period: Option<Period>, tag: Option<&str>) -> Self {
        Self {
            board,
            period: period.filter(|_| board.supports_periods()),
            tag: tag
                .and_then(blacklist::lookup)
                .map(|tag| tag.name)
                .filter(|_| board.supports_tag_filter()),
        }
    }

    fn custom_id(self, slot: &str) -> String {
        format!(
            "{SELECT_PREFIX}{slot}:{}:{}:{}",
            self.board.key(),
            period_key(self.period),
            self.tag.unwrap_or(ALL)
        )
    }

    fn from_select(custom_id: &str, selected: &str) -> Option<Self> {
        let mut parts = custom_id.strip_prefix(SELECT_PREFIX)?.split(':');
        let (slot, board, period, tag) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let (board, period, tag) = match slot {
            "board" => (selected, period, tag),
            "period" => (board, selected, tag),
            "tag" => (board, period, selected),
            _ => return None,
        };
        Some(Self::new(
            Leaderboard::from_key(board).unwrap_or(Leaderboard::Taggers),
            Period::from_str(period),
            Some(tag),
        ))
    }
}

const ALL: &str = "all";

pub fn register() -> CreateCommand<'static> {
    let category = Leaderboard::ALL.into_iter().fold(
        CreateCommandOption::new(
            CommandOptionType::String,
            "category",
            "Which leaderboard to show",
        ),
        |option, board| option.add_string_choice(board.label(), board.key()),
    );
    CreateCommand::new("leaderboard")
        .description("Top taggers, voters, reviewers, and requesters")
        .add_option(category)
}

pub async fn run(ctx: &Context, command: &CommandInteraction, data: &Data) -> Result<()> {
    command.defer(&ctx.http).await?;
    let board = command
        .data
        .options
        .iter()
        .find(|option| option.name == "category")
        .and_then(|option| option.value.as_str())
        .and_then(Leaderboard::from_key)
        .unwrap_or(Leaderboard::Taggers);
    let view = View::new(board, None, None);
    command
        .edit_response(
            &ctx.http,
            page_response(build(data, view, command.user.id).await),
        )
        .await?;
    Ok(())
}

pub async fn handle_select(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    component
        .create_response(&ctx.http, CreateInteractionResponse::Acknowledge)
        .await?;
    let ComponentInteractionDataKind::StringSelect { values } = &component.data.kind else {
        return Ok(());
    };
    let selected = values.first().map(String::as_str).unwrap_or_default();
    let Some(view) = View::from_select(&component.data.custom_id, selected) else {
        return Ok(());
    };
    component
        .edit_response(
            &ctx.http,
            page_response(build(data, view, component.user.id).await),
        )
        .await?;
    Ok(())
}

/// The whole board, so any viewer's rank comes from the cache without another query.
async fn ranking(data: &Data, view: View) -> (Ranking, DateTime<Utc>) {
    if let Some((rows, at)) = data.leaderboard_cache.lock().unwrap().get(&view)
        && Utc::now() - *at < CACHE_TTL
    {
        return (rows.clone(), *at);
    }
    let View { board, period, tag } = view;
    let since = period.map(|p| p.last_reset(Utc::now()));
    let rows = LeaderboardRepository::new(data.db.pool())
        .top(board, since, tag, i64::MAX)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("leaderboard {} query failed: {e}", board.key());
            Vec::new()
        });
    let (rows, at) = (Arc::new(rows), Utc::now());
    data.leaderboard_cache
        .lock()
        .unwrap()
        .insert(view, (rows.clone(), at));
    (rows, at)
}

async fn build(data: &Data, view: View, viewer: UserId) -> Page {
    let View { board, period, tag } = view;
    let since = period.map(|p| p.last_reset(Utc::now()));
    let (rows, fetched_at) = ranking(data, view).await;

    let window = match (period, since) {
        (Some(p), Some(since)) => format!("{} · since <t:{}:D>", p.label(), since.timestamp()),
        _ => "All-time".into(),
    };
    let subtitle = [
        board.note().map(String::from),
        tag.and_then(blacklist::lookup)
            .map(|tag| tag.display_name.to_string()),
        Some(window),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let mut parts = vec![
        text(format!(
            "## {}\n-# {subtitle} · updated <t:{}:R>",
            board.label(),
            fetched_at.timestamp()
        )),
        separator(),
        text(format_board(board, &rows, viewer.get() as i64)),
        separator(),
        board_select(view),
    ];
    if board.supports_periods() {
        parts.push(period_select(view));
    }
    if board.supports_tag_filter() {
        parts.push(tag_select(view));
    }
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

fn format_board(board: Leaderboard, rows: &[LeaderboardRow], viewer: i64) -> String {
    if rows.is_empty() {
        return "-# No data yet".into();
    }
    let mut lines = format_rows(board, rows, 0..TOP.min(rows.len()));
    if let Some(around) = viewer_window(rows, viewer) {
        lines += &format!("\n-# Around <@{viewer}>\n");
        lines += &format_rows(board, rows, around);
    }
    lines
}

fn viewer_window(rows: &[LeaderboardRow], viewer: i64) -> Option<Range<usize>> {
    let position = rows.iter().position(|row| row.discord_id == viewer)?;
    (position >= TOP).then(|| {
        position.saturating_sub(NEIGHBOURS).max(TOP)..(position + NEIGHBOURS + 1).min(rows.len())
    })
}

fn format_rows(board: Leaderboard, rows: &[LeaderboardRow], range: Range<usize>) -> String {
    rows[range.clone()]
        .iter()
        .zip(range)
        .map(|(row, i)| {
            let name = row
                .username
                .as_deref()
                .map(|name| format!(" `{name}`"))
                .unwrap_or_default();
            format!(
                "`#{}` {} · <@{}>{name}",
                i + 1,
                format_total(board, row),
                row.discord_id
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_total(board: Leaderboard, row: &LeaderboardRow) -> String {
    match (board, row.correct_votes, row.scored_votes) {
        (Leaderboard::VoteAccuracy, Some(correct), Some(scored)) => format!(
            "**{:.1}%** ({}/{})",
            row.total as f64 / 10.0,
            format_number(correct as u64),
            format_number(scored as u64)
        ),
        _ => format!("**{}**", format_number(row.total as u64)),
    }
}

fn period_key(period: Option<Period>) -> &'static str {
    period.map(|p| p.key()).unwrap_or(ALL)
}

fn board_select(view: View) -> CreateContainerComponent<'static> {
    let options = Leaderboard::ALL
        .into_iter()
        .map(|board| {
            CreateSelectMenuOption::new(board.label(), board.key())
                .default_selection(board == view.board)
        })
        .collect::<Vec<_>>();
    select(view.custom_id("board"), options)
}

fn period_select(view: View) -> CreateContainerComponent<'static> {
    let now = Utc::now();
    let options = PERIODS
        .into_iter()
        .map(|period| {
            let label = period.map_or("All-time".into(), |p| p.dropdown_label(now));
            CreateSelectMenuOption::new(label, period_key(period))
                .default_selection(period == view.period)
        })
        .collect::<Vec<_>>();
    select(view.custom_id("period"), options)
}

fn tag_select(view: View) -> CreateContainerComponent<'static> {
    let options = std::iter::once(
        CreateSelectMenuOption::new("All tag types", ALL).default_selection(view.tag.is_none()),
    )
    .chain(blacklist::all().iter().map(|tag| {
        CreateSelectMenuOption::new(tag.display_name, tag.name)
            .default_selection(view.tag == Some(tag.name))
    }))
    .collect::<Vec<_>>();
    select(view.custom_id("tag"), options)
}

fn select(
    custom_id: String,
    options: Vec<CreateSelectMenuOption<'static>>,
) -> CreateContainerComponent<'static> {
    CreateContainerComponent::ActionRow(CreateActionRow::SelectMenu(CreateSelectMenu::new(
        custom_id,
        CreateSelectMenuKind::String {
            options: options.into(),
        },
    )))
}

fn page_response(components: Page) -> EditInteractionResponse<'static> {
    EditInteractionResponse::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .allowed_mentions(CreateAllowedMentions::new())
        .components(components)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board_of(size: i64) -> Vec<LeaderboardRow> {
        (0..size)
            .map(|discord_id| LeaderboardRow {
                discord_id,
                total: size - discord_id,
                username: None,
                correct_votes: None,
                scored_votes: None,
            })
            .collect()
    }

    #[test]
    fn viewer_window_shows_neighbours_below_the_top() {
        let rows = board_of(50);
        assert_eq!(viewer_window(&rows, 5), None);
        assert_eq!(viewer_window(&rows, 99), None);
        assert_eq!(viewer_window(&rows, 41), Some(38..45));
        assert_eq!(viewer_window(&rows, 11), Some(10..15));
        assert_eq!(viewer_window(&rows, 49), Some(46..50));
    }
}
