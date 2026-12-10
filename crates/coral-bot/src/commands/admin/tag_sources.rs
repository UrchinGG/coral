use anyhow::Result;
use chrono::{TimeDelta, Utc};
use serenity::all::*;

use database::{
    AddedTag, MemberRepository, TagSource, TagSourceRepository, UntrackedEstimate, busiest_window,
    median_gap,
};

use crate::framework::{AccessRank, AccessRankExt, Data};
use crate::interact;
use crate::utils::{separator, text};

pub const COMMAND_NAME: &str = "tagsources";
const DEFAULT_DAYS: i64 = 30;
const MAX_DAYS: i64 = 400;
const BURST_WINDOW_MINUTES: i64 = 10;
const ALL_SOURCES: [TagSource; 5] = [
    TagSource::Api,
    TagSource::Bot,
    TagSource::Dashboard,
    TagSource::Other,
    TagSource::Untracked,
];

pub fn register() -> CreateCommand<'static> {
    CreateCommand::new(COMMAND_NAME)
        .description("Show how a member's tags were added")
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::User,
                "user",
                "Member whose tags to check",
            )
            .required(true),
        )
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::Integer,
                "days",
                "How many days back to look (default 30)",
            )
            .min_int_value(1)
            .max_int_value(MAX_DAYS),
        )
}

pub async fn run(ctx: &Context, command: &CommandInteraction, data: &Data) -> Result<()> {
    let invoker_id = command.user.id.get();
    let invoker = MemberRepository::new(data.db.pool())
        .get_by_discord_id(invoker_id as i64)
        .await?;
    if AccessRank::of(data, invoker_id, invoker.as_ref()) < AccessRank::Admin
        && !data.is_owner(invoker_id)
    {
        return interact::send_error(
            ctx,
            command,
            "Missing permission",
            "Only admins can check tag sources",
        )
        .await;
    }
    let Some(target_id) = user_option(command) else {
        return interact::send_error(ctx, command, "Missing user", "Pick a member to check").await;
    };
    let days = days_option(command);

    command.defer_ephemeral(&ctx.http).await?;
    let repo = TagSourceRepository::new(data.db.pool());
    let tags = repo
        .added_tags(target_id as i64, Utc::now() - TimeDelta::days(days))
        .await?;
    let untracked: Vec<_> = timestamps(&tags, TagSource::Untracked);
    let estimate = repo
        .estimate_untracked(target_id as i64, &untracked)
        .await?;

    command
        .edit_response(
            &ctx.http,
            EditInteractionResponse::new()
                .flags(MessageFlags::IS_COMPONENTS_V2)
                .allowed_mentions(CreateAllowedMentions::new())
                .components(vec![CreateComponent::Container(CreateContainer::new(
                    view(target_id, days, &tags, estimate),
                ))]),
        )
        .await?;
    Ok(())
}

fn user_option(command: &CommandInteraction) -> Option<u64> {
    command
        .data
        .options
        .iter()
        .find(|o| o.name == "user")
        .and_then(|o| match &o.value {
            CommandDataOptionValue::User(id) => Some(id.get()),
            _ => None,
        })
}

fn days_option(command: &CommandInteraction) -> i64 {
    command
        .data
        .options
        .iter()
        .find(|o| o.name == "days")
        .and_then(|o| o.value.as_i64())
        .unwrap_or(DEFAULT_DAYS)
        .clamp(1, MAX_DAYS)
}

fn timestamps(tags: &[AddedTag], source: TagSource) -> Vec<chrono::DateTime<Utc>> {
    tags.iter()
        .filter(|tag| tag.source == source)
        .map(|tag| tag.ts)
        .collect()
}

fn view(
    target_id: u64,
    days: i64,
    tags: &[AddedTag],
    estimate: UntrackedEstimate,
) -> Vec<CreateContainerComponent<'static>> {
    let mut parts = vec![text(format!(
        "### Tag sources for <@{target_id}>\n-# New tags in the last {days} days: {}",
        tags.len()
    ))];
    if tags.is_empty() {
        return parts;
    }
    parts.push(separator());
    parts.push(text(source_lines(tags)));
    if estimate.tags > 0 {
        parts.push(text(untracked_lines(estimate)));
    }
    parts.push(separator());
    parts.push(text(pace_lines(tags)));
    parts
}

fn source_lines(tags: &[AddedTag]) -> String {
    TagSource::TRACKED
        .iter()
        .map(|&source| {
            let count = tags.iter().filter(|tag| tag.source == source).count();
            format!("**{}** {count}", source.label())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn untracked_lines(estimate: UntrackedEstimate) -> String {
    format!(
        "**{}** {}\n-# {} dashboard, up to {} API, {} not API, {} too old to tell",
        TagSource::Untracked.label(),
        estimate.tags,
        estimate.dashboard,
        estimate.possibly_api,
        estimate.not_api,
        estimate.unknown,
    )
}

fn pace_lines(tags: &[AddedTag]) -> String {
    let all: Vec<_> = tags.iter().map(|tag| tag.ts).collect();
    let busiest = busiest_window(&all, TimeDelta::minutes(BURST_WINDOW_MINUTES));
    let mut lines = vec![
        "### Pace".to_string(),
        format!("**Most in {BURST_WINDOW_MINUTES} minutes** {busiest}"),
    ];
    let gaps: Vec<String> = ALL_SOURCES
        .iter()
        .filter_map(|&source| {
            median_gap(&timestamps(tags, source))
                .map(|gap| format!("{} {}", source.label(), format_gap(gap)))
        })
        .collect();
    if !gaps.is_empty() {
        lines.push(format!("**Median gap** {}", gaps.join(", ")));
    }
    lines.join("\n")
}

fn format_gap(gap: TimeDelta) -> String {
    let secs = gap.num_seconds().max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        3600..86400 => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d {}h", secs / 86400, secs % 86400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeZone};

    use super::*;

    fn tag(minute: u32, second: u32, source: TagSource) -> AddedTag {
        AddedTag {
            ts: Utc
                .with_ymd_and_hms(2026, 11, 2, 18, minute, second)
                .unwrap(),
            source,
        }
    }

    #[test]
    fn gaps_read_in_the_largest_sensible_units() {
        assert_eq!(format_gap(TimeDelta::seconds(4)), "4s");
        assert_eq!(format_gap(TimeDelta::seconds(192)), "3m 12s");
        assert_eq!(format_gap(TimeDelta::minutes(125)), "2h 5m");
        assert_eq!(format_gap(TimeDelta::hours(76)), "3d 4h");
    }

    #[test]
    fn every_tracked_source_gets_a_line_even_at_zero() {
        let tags = [
            tag(0, 0, TagSource::Api),
            tag(0, 4, TagSource::Api),
            tag(5, 0, TagSource::Bot),
        ];
        assert_eq!(
            source_lines(&tags),
            "**API** 2\n**Bot** 1\n**Dashboard** 0\n**Other** 0"
        );
    }

    #[test]
    fn pace_reports_the_burst_and_each_sources_median_gap() {
        let tags = [
            tag(0, 0, TagSource::Api),
            tag(0, 4, TagSource::Api),
            tag(0, 8, TagSource::Api),
            tag(30, 0, TagSource::Bot),
            tag(45, 0, TagSource::Bot),
        ];
        assert_eq!(
            pace_lines(&tags),
            "### Pace\n**Most in 10 minutes** 3\n**Median gap** API 4s, Bot 15m 0s"
        );
    }

    #[test]
    fn untracked_tags_explain_their_estimate() {
        let estimate = UntrackedEstimate {
            tags: 5,
            dashboard: 1,
            possibly_api: 2,
            not_api: 1,
            unknown: 1,
        };
        assert_eq!(
            untracked_lines(estimate),
            "**Before tracking** 5\n-# 1 dashboard, up to 2 API, 1 not API, 1 too old to tell"
        );
    }

    #[test]
    fn timestamps_keep_only_the_requested_source() {
        let tags = [tag(0, 0, TagSource::Api), tag(1, 0, TagSource::Bot)];
        let api: Vec<DateTime<Utc>> = timestamps(&tags, TagSource::Api);
        assert_eq!(api, vec![tags[0].ts]);
    }
}
