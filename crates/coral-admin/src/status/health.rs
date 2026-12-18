use std::sync::LazyLock;

use chrono::{DateTime, TimeDelta, Utc};
use reqlog::KeyKind;
use reqlog::rollup::{MINUTE, Span, TRAFFIC_WATERMARK, floor_to};
use serde::Serialize;
use sqlx::{FromRow, PgPool, QueryBuilder};

use super::Failures;
use crate::error::{AdminError, Context};
use crate::serde_ts;
use crate::traffic::class::{Outcome, requests_where};
use crate::traffic::latency::{BUCKET_SUMS, Histogram};
use crate::traffic::range::{RangeBounds, Source, Step, TrafficRange};
use crate::traffic::rows::{RowSpans, TrafficFilter};

pub const WINDOWS: [(&str, TimeDelta); 3] = [
    ("5m", TimeDelta::minutes(5)),
    ("1h", TimeDelta::hours(1)),
    ("24h", TimeDelta::days(1)),
];

const UNAUTHORIZED: i16 = 401;
const REQUEST_TIMEOUT: i16 = 408;
const PAYLOAD_TOO_LARGE: i16 = 413;

static HEALTH_SUMS: LazyLock<String> = LazyLock::new(|| {
    let invalid = KeyKind::Invalid.code();
    [
        (Outcome::ServerError.predicate(), "c5xx"),
        (Outcome::CallerLimited.predicate(), "c429_caller"),
        (Outcome::UpstreamLimited.predicate(), "c429_upstream"),
        (
            format!("status = {UNAUTHORIZED} AND key_kind = {invalid}"),
            "c401_invalid",
        ),
        (format!("status = {REQUEST_TIMEOUT}"), "c408"),
        (format!("status = {PAYLOAD_TOO_LARGE}"), "c413"),
    ]
    .iter()
    .map(|(predicate, column)| format!("{} AS {column}", requests_where(predicate)))
    .collect::<Vec<_>>()
    .join(", ")
});

#[derive(Debug, Serialize)]
pub struct Health {
    #[serde(serialize_with = "serde_ts::micros")]
    pub rolled_to: DateTime<Utc>,
    pub lag_s: i64,
    pub windows: Vec<HealthWindow>,
    pub failures: Failures,
    #[serde(serialize_with = "serde_ts::micros")]
    pub generated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct HealthWindow {
    pub label: &'static str,
    #[serde(flatten)]
    pub range: RangeBounds,
    pub totals: Option<WindowTotals>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, FromRow)]
pub struct StatusCounts {
    pub requests: i64,
    pub c5xx: i64,
    pub c429_caller: i64,
    pub c429_upstream: i64,
    pub c401_invalid: i64,
    pub c408: i64,
    pub c413: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WindowTotals {
    #[serde(flatten)]
    pub counts: StatusCounts,
    pub p95: Option<i64>,
}

#[derive(Debug, FromRow)]
struct TotalsRow {
    #[sqlx(flatten)]
    counts: StatusCounts,
    latency_max_ms: Option<i32>,
    buckets: Vec<Option<i64>>,
}

/// Windows end at the newest rolled-up minute, so a lagging rollup reads as lag, not a dip.
pub async fn health(pool: &PgPool, now: DateTime<Utc>) -> Health {
    let mut failures = Failures::default();
    let rolled_to = failures
        .read("rollup watermark", watermark(pool).await)
        .flatten()
        .unwrap_or_else(|| floor_to(now, MINUTE));
    let mut windows = Vec::with_capacity(WINDOWS.len());
    for (label, length) in WINDOWS {
        let span = Span {
            from: rolled_to - length,
            to: rolled_to,
        };
        let totals = failures.read(label, window_totals(pool, span).await);
        windows.push(HealthWindow {
            label,
            range: RangeBounds {
                from: span.from,
                to: span.to,
            },
            totals,
        });
    }
    Health {
        rolled_to,
        lag_s: (now - rolled_to).num_seconds().max(0),
        windows,
        failures,
        generated_at: now,
    }
}

async fn watermark(pool: &PgPool) -> Result<Option<DateTime<Utc>>, AdminError> {
    sqlx::query_scalar("SELECT watermark FROM api_rollup_state WHERE name = $1")
        .bind(TRAFFIC_WATERMARK)
        .fetch_optional(pool)
        .await
        .context("read the traffic rollup watermark")
}

pub(super) async fn window_totals(pool: &PgPool, span: Span) -> Result<WindowTotals, AdminError> {
    let range = TrafficRange {
        span,
        step: Step::Minute,
        source: Source::Minutes,
    };
    let mut query = QueryBuilder::new(format!(
        "SELECT coalesce(sum(requests), 0)::bigint AS requests, {}, \
         max(latency_max_ms) AS latency_max_ms, {} AS buckets FROM (",
        *HEALTH_SUMS, *BUCKET_SUMS
    ));
    RowSpans::covering(range).push_rows(&mut query, &TrafficFilter::default());
    query.push(") rows");
    let row: TotalsRow = query
        .build_query_as()
        .fetch_one(pool)
        .await
        .context("sum the traffic rollups for the status page")?;
    Ok(totals(row))
}

fn totals(row: TotalsRow) -> WindowTotals {
    let buckets: Vec<i64> = row
        .buckets
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect();
    let mut histogram = Histogram::default();
    histogram.add(&buckets, row.latency_max_ms);
    WindowTotals {
        counts: row.counts,
        p95: histogram.percentiles().p95,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_sums_name_each_status_column_once() {
        for column in [
            "c5xx",
            "c429_caller",
            "c429_upstream",
            "c401_invalid",
            "c408",
            "c413",
        ] {
            assert_eq!(
                HEALTH_SUMS.matches(&format!("AS {column}")).count(),
                1,
                "{column}"
            );
        }
        assert!(HEALTH_SUMS.contains(&format!(
            "status = 401 AND key_kind = {}",
            KeyKind::Invalid.code()
        )));
    }

    #[test]
    fn an_empty_window_has_zero_counts_and_no_p95() {
        let empty = totals(TotalsRow {
            counts: StatusCounts::default(),
            latency_max_ms: None,
            buckets: vec![None; 12],
        });
        assert_eq!(empty.counts, StatusCounts::default());
        assert_eq!(empty.p95, None);
    }

    #[test]
    fn the_p95_comes_from_the_summed_buckets() {
        let mut buckets = vec![Some(0); 12];
        buckets[1] = Some(100);
        let filled = totals(TotalsRow {
            counts: StatusCounts {
                requests: 100,
                ..StatusCounts::default()
            },
            latency_max_ms: Some(20),
            buckets,
        });
        assert!(filled.p95.is_some_and(|p95| (10..=25).contains(&p95)));
    }
}
