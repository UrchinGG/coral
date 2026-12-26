//! Copies the bot's warnings and errors about reviews, tags and interactions to the mod channel, so
//! staff who cannot read the server's logs can still see what failed.

use std::collections::HashMap;
use std::fmt::{Debug, Write};
use std::time::{Duration, Instant};

use serenity::all::*;
use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::layer::{Context as LayerContext, Layer};

use database::ReviewRepository;

use crate::commands::blacklist::channel::COLOR_ERROR;
use crate::commands::blacklist::review::publish::thread_link;
use crate::framework::Data;
use crate::utils::text;

/// This module is not listed, so a report that cannot be posted never causes another report.
const REPORTED: &[&str] = &[
    "coral_bot::commands::blacklist",
    "coral_bot::events",
    "coral_bot::framework",
    "coral_bot::strikes",
    "coral_bot::utils::standing",
];
const QUEUE: usize = 256;
const BATCH_WINDOW: Duration = Duration::from_secs(5);
const REPEAT_WINDOW: Duration = Duration::from_secs(10 * 60);
const MAX_PER_MESSAGE: usize = 5;
const MAX_CHARS: usize = 600;

/// Failures with the same `message` are one failure repeating, so what differs each time is kept in
/// the other fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Failure {
    message: String,
    user: Option<u64>,
    channel: Option<u64>,
    seconds: Option<f64>,
}

pub struct FailureLayer {
    queue: mpsc::Sender<Failure>,
}

pub fn channel() -> (FailureLayer, mpsc::Receiver<Failure>) {
    let (queue, failures) = mpsc::channel(QUEUE);
    (FailureLayer { queue }, failures)
}

pub fn is_reported(metadata: &Metadata<'_>) -> bool {
    *metadata.level() <= Level::WARN && is_reported_module(metadata.target())
}

fn is_reported_module(target: &str) -> bool {
    REPORTED.iter().any(|module| {
        target
            .strip_prefix(module)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    })
}

impl<S: Subscriber> Layer<S> for FailureLayer {
    fn on_event(&self, event: &Event<'_>, _: LayerContext<'_, S>) {
        let mut failure = Failure::default();
        event.record(&mut failure);
        failure.message = shorten(&hide_urls(&failure.message));
        // A full queue drops the copy; the server's own log still has it.
        let _ = self.queue.try_send(failure);
    }
}

impl Visit for Failure {
    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "user" => self.user = Some(value),
            "channel" => self.channel = Some(value),
            _ => self.record_debug(field, &value),
        }
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        match field.name() {
            "seconds" => self.seconds = Some(value),
            _ => self.record_debug(field, &value),
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = match field.name() {
            "message" => write!(self.message, "{value:?}"),
            name => write!(self.message, " {name}={value:?}"),
        };
    }
}

pub fn spawn(ctx: Context, data: Data, mut failures: mpsc::Receiver<Failure>) {
    tokio::spawn(async move {
        let mut recent = Recent::default();
        while let Some(first) = failures.recv().await {
            tokio::time::sleep(BATCH_WINDOW).await;
            let mut batch = vec![first];
            while let Ok(next) = failures.try_recv() {
                batch.push(next);
            }
            let fresh = recent.keep_new(batch, Instant::now());
            for part in fresh.chunks(MAX_PER_MESSAGE) {
                post(&ctx, &data, part).await;
            }
        }
    });
}

/// Failures posted within [`REPEAT_WINDOW`], with how often each has repeated since.
#[derive(Default)]
struct Recent {
    posted: HashMap<String, (Instant, usize)>,
}

impl Recent {
    fn keep_new(&mut self, batch: Vec<Failure>, now: Instant) -> Vec<(Failure, usize)> {
        let mut fresh: Vec<(Failure, usize)> = Vec::new();
        for failure in batch {
            if let Some((_, repeats)) = fresh
                .iter_mut()
                .find(|(kept, _)| kept.message == failure.message)
            {
                *repeats += 1;
                continue;
            }
            match self.posted.get_mut(&failure.message) {
                Some((at, repeats)) if now.duration_since(*at) < REPEAT_WINDOW => *repeats += 1,
                Some((_, repeats)) => {
                    let missed = *repeats;
                    fresh.push((failure, missed));
                }
                None => fresh.push((failure, 0)),
            }
        }
        self.posted
            .retain(|_, (at, _)| now.duration_since(*at) < REPEAT_WINDOW);
        for (failure, _) in &fresh {
            self.posted.insert(failure.message.clone(), (now, 0));
        }
        fresh
    }
}

async fn post(ctx: &Context, data: &Data, failures: &[(Failure, usize)]) {
    let Some(channel_id) = data.mod_channel_id else {
        return;
    };
    let mut parts = vec![text("## Bot Failure")];
    for (failure, repeats) in failures {
        parts.push(text(describe(
            failure,
            *repeats,
            review_link(data, &failure.message).await.as_deref(),
        )));
    }
    let message = CreateMessage::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .components(vec![CreateComponent::Container(
            CreateContainer::new(parts).accent_color(COLOR_ERROR),
        )])
        .allowed_mentions(CreateAllowedMentions::new());
    if let Err(e) = ctx
        .http
        .send_message(channel_id.into(), Vec::new(), &message)
        .await
    {
        tracing::warn!("Failed to post {} failures: {e}", failures.len());
    }
}

fn describe(failure: &Failure, repeats: usize, review: Option<&str>) -> String {
    let mut lines = format!("```\n{}\n```", failure.message);
    let details: Vec<String> = [
        failure.user.map(|id| format!("User: <@{id}>")),
        failure.channel.map(|id| format!("In: <#{id}>")),
        failure.seconds.map(|s| format!("After {s:.1}s")),
        review.map(|link| format!("[Open review]({link})")),
        (repeats > 0).then(|| format!("Repeated {repeats} more times")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !details.is_empty() {
        lines.push_str(&format!("-# {}", details.join(" | ")));
    }
    lines
}

async fn review_link(data: &Data, message: &str) -> Option<String> {
    let review = ReviewRepository::new(data.db.pool())
        .get(review_id(message)?)
        .await
        .ok()??;
    thread_link(data, review.thread_id)
}

/// The id in "... review 42 ...", which is how the review code names a review in its messages.
fn review_id(message: &str) -> Option<i64> {
    let mut words = message.split_whitespace();
    while let Some(word) = words.next() {
        if word.eq_ignore_ascii_case("review") {
            let next = words.clone().next()?;
            if let Ok(id) = next.trim_end_matches([':', ',', '.']).parse() {
                return Some(id);
            }
        }
    }
    None
}

/// Cuts every URL down to its host. Discord's own request URLs contain interaction tokens.
fn hide_urls(message: &str) -> String {
    const SCHEME_END: &str = "://";
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(at) = rest.find(SCHEME_END) {
        let (before, after) = rest.split_at(at + SCHEME_END.len());
        out.push_str(before);
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | '`'))
            .unwrap_or(after.len());
        let authority = after[..end].split(['/', '?', '#']).next().unwrap_or("");
        out.push_str(authority.rsplit('@').next().unwrap_or(""));
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn shorten(message: &str) -> String {
    let message = message.replace('`', "'");
    match message.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}...", &message[..end]),
        None => message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::prelude::*;

    fn failure(message: &str) -> Failure {
        Failure {
            message: message.into(),
            ..Default::default()
        }
    }

    #[test]
    fn warnings_from_reported_modules_are_queued_with_their_fields() {
        let (layer, mut failures) = channel();
        let layer = layer.with_filter(tracing_subscriber::filter::filter_fn(is_reported));
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
            tracing::warn!(target: "coral_bot::framework", user = 7u64, channel = 8u64, seconds = 0.3, "broke {}", 1);
            tracing::info!(target: "coral_bot::framework", "fine");
            tracing::error!(target: "coral_bot::failure_log", "own failure");
            tracing::error!(target: "coral_bot::commands::stats", "elsewhere");
        });
        assert_eq!(
            failures.try_recv().unwrap(),
            Failure {
                message: "broke 1".into(),
                user: Some(7),
                channel: Some(8),
                seconds: Some(0.3),
            }
        );
        assert!(failures.try_recv().is_err());
    }

    #[test]
    fn urls_lose_everything_but_the_host() {
        assert_eq!(
            hide_urls(
                "failed (https://discord.com/api/v10/webhooks/1/secret-token/messages) then \
                 postgres://coral:pw@db:5432/coral"
            ),
            "failed (https://discord.com) then postgres://db:5432"
        );
        assert_eq!(hide_urls("no links"), "no links");
    }

    #[test]
    fn repeats_are_counted_instead_of_posted_again() {
        let mut recent = Recent::default();
        let start = Instant::now();
        assert_eq!(
            recent.keep_new(vec![failure("a"), failure("a"), failure("b")], start),
            vec![(failure("a"), 1), (failure("b"), 0)]
        );
        let slower = Failure {
            seconds: Some(3.1),
            user: Some(2),
            ..failure("a")
        };
        assert!(recent.keep_new(vec![slower], start).is_empty());
        assert_eq!(
            recent.keep_new(vec![failure("a")], start + REPEAT_WINDOW),
            vec![(failure("a"), 1)]
        );
    }

    #[test]
    fn review_ids_come_from_the_message() {
        assert_eq!(review_id("Failed to re-render review 42: gone"), Some(42));
        assert_eq!(review_id("Review 7 deadline check failed"), Some(7));
        assert_eq!(review_id("Failed to set tags on review thread 99"), None);
    }

    #[test]
    fn long_messages_are_cut_on_a_character_boundary() {
        assert_eq!(
            shorten(&"\u{e9}".repeat(MAX_CHARS + 5)).chars().count(),
            MAX_CHARS + 3
        );
    }
}
