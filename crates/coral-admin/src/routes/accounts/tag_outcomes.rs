use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use chrono::{DateTime, Utc};
use database::{BlacklistRepository, TagOutcomes};
use serde::Deserialize;

use super::AccountTarget;
use crate::error::{AdminError, Context};
use crate::state::AppState;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutcomesQuery {
    from: Option<DateTime<Utc>>,
}

pub async fn tag_outcomes(
    State(state): State<AppState>,
    Path(raw): Path<String>,
    query: Result<Query<OutcomesQuery>, QueryRejection>,
) -> Result<Json<TagOutcomes>, AdminError> {
    let Query(query) = query?;
    let target = AccountTarget::resolve(&state, &raw).await?;
    let outcomes = BlacklistRepository::new(state.db.pool())
        .tag_outcomes(target.discord_id, query.from)
        .await
        .context("count the account's tags")?;
    Ok(Json(outcomes))
}
