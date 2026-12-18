use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::routing::get;
use chrono::Utc;
use serde::Deserialize;

use crate::error::AdminError;
use crate::state::AppState;
use crate::status::abuse::{AbuseWindow, abuse};
use crate::status::budgets::budgets;
use crate::status::health::health;
use crate::views::{CachedView, View};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbuseParams {
    #[serde(default)]
    window: AbuseWindow,
}

/// Each section loads on its own, so a slow database never hides the Redis budgets.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(status_health))
        .route("/budgets", get(status_budgets))
        .route("/abuse", get(status_abuse))
}

async fn status_health(State(state): State<AppState>) -> Result<CachedView, AdminError> {
    state
        .views
        .get_or_load(View::Status, "health", || async {
            Ok(health(state.db.pool(), Utc::now()).await)
        })
        .await
}

async fn status_budgets(State(state): State<AppState>) -> Result<CachedView, AdminError> {
    state
        .views
        .get_or_load(View::Status, "budgets", || async {
            Ok(budgets(&state.redis, Utc::now()).await)
        })
        .await
}

async fn status_abuse(
    State(state): State<AppState>,
    params: Result<Query<AbuseParams>, QueryRejection>,
) -> Result<CachedView, AdminError> {
    let Query(params) = params?;
    state
        .views
        .get_or_load(
            View::Status,
            format!("abuse:{:?}", params.window),
            || async { Ok(abuse(state.db.pool(), &state.redis, params.window, Utc::now()).await) },
        )
        .await
}

#[cfg(test)]
mod tests {
    use axum::http::Uri;

    use super::*;

    fn parsed(uri: &'static str) -> Result<AbuseParams, AdminError> {
        let Query(params) = Query::<AbuseParams>::try_from_uri(&Uri::from_static(uri))?;
        Ok(params)
    }

    #[test]
    fn abuse_windows_are_fifteen_minutes_or_an_hour() {
        assert_eq!(
            parsed("/status/abuse").unwrap().window,
            AbuseWindow::Quarter
        );
        assert_eq!(
            parsed("/status/abuse?window=1h").unwrap().window,
            AbuseWindow::Hour
        );
        for uri in ["/status/abuse?window=24h", "/status/abuse?member=1"] {
            assert_eq!(parsed(uri).unwrap_err().code(), "bad_request", "{uri}");
        }
    }
}
