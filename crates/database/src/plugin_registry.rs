use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};

const SEARCH_TERMS_MATCH: &str = "($1::text IS NULL OR NOT EXISTS (
    SELECT 1 FROM regexp_split_to_table(trim($1), '\\s+') AS raw(term),
        LATERAL (SELECT '%' || replace(replace(replace(raw.term, '\\', '\\\\'), '%', '\\%'), '_', '\\_') || '%' AS pattern) AS escaped
    WHERE p.slug NOT ILIKE escaped.pattern
      AND p.display_name NOT ILIKE escaped.pattern
      AND p.description NOT ILIKE escaped.pattern
))";

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Plugin {
    pub id: i64,
    pub slug: String,
    pub owner_user_id: i64,
    pub repo: String,
    pub github_repo_id: i64,
    pub display_name: String,
    pub description: String,
    pub homepage: Option<String>,
    pub unlisted: bool,
    pub unlisted_at: Option<DateTime<Utc>>,
    pub official: bool,
    pub disabled: bool,
    pub disabled_reason: Option<String>,
    pub disabled_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PluginRelease {
    pub id: i64,
    pub plugin_id: i64,
    pub version: String,
    pub git_sha: String,
    pub asset_url: String,
    pub asset_sha256: Vec<u8>,
    pub content_sha256: Option<Vec<u8>>,
    pub asset_size: i32,
    pub manifest_json: serde_json::Value,
    pub changelog: Option<String>,
    pub yanked: bool,
    pub yanked_at: Option<DateTime<Utc>>,
    pub yanked_reason: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ReleaseBody {
    pub body_cache: Option<Vec<u8>>,
    pub asset_url: String,
    pub asset_sha256: Vec<u8>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct OwnedPluginSummary {
    pub slug: String,
    pub display_name: String,
    pub description: String,
    pub repo: String,
    pub homepage: Option<String>,
    pub unlisted: bool,
    pub unlisted_at: Option<DateTime<Utc>>,
    pub official: bool,
    pub disabled: bool,
    pub disabled_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub latest_version: Option<String>,
    pub latest_content_sha256: Option<Vec<u8>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PluginInstall {
    pub user_id: i64,
    pub plugin_id: i64,
    pub release_id: i64,
    pub installed_at: DateTime<Utc>,
    pub last_updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PluginRating {
    pub user_id: i64,
    pub plugin_id: i64,
    pub stars: i16,
    pub review: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PluginSortConfig {
    pub id: i32,
    pub velocity_weight: f32,
    pub rating_weight: f32,
    pub recency_weight: f32,
    pub rating_prior_confidence: f32,
    pub rating_prior_mean: f32,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginSortMode {
    Popular,
    Rating,
    Recent,
    New,
}

impl Default for PluginSortMode {
    fn default() -> Self {
        Self::Popular
    }
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PluginSummary {
    pub slug: String,
    pub display_name: String,
    pub description: String,
    pub author: String,
    pub owner_discord_id: i64,
    pub official: bool,
    pub unlisted: bool,
    pub disabled: bool,
    pub latest_version: String,
    pub updated_at: DateTime<Utc>,
    pub installs_30d: i64,
    pub installs_total: i64,
    pub rating_mean: Option<f32>,
    pub rating_count: i64,
    pub rating_bayesian: f32,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct DisabledEntry {
    pub slug: String,
    pub reason: Option<String>,
    pub disabled_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct InstalledWithLatest {
    pub slug: String,
    pub installed_version: String,
    pub latest_version: String,
    pub latest_git_sha: String,
    pub disabled: bool,
    pub latest_release_id: i64,
    pub latest_changelog: Option<String>,
    pub latest_asset_sha256: Vec<u8>,
    pub latest_asset_size: i32,
    pub latest_created_at: DateTime<Utc>,
    pub latest_manifest_json: serde_json::Value,
}

pub struct PluginRegistryRepository<'a> {
    pool: &'a PgPool,
}

pub struct NewPlugin<'a> {
    pub slug: &'a str,
    pub owner_user_id: i64,
    pub repo: &'a str,
    pub github_repo_id: i64,
    pub display_name: &'a str,
    pub description: &'a str,
    pub homepage: Option<&'a str>,
}

pub struct NewRelease<'a> {
    pub plugin_id: i64,
    pub version: &'a str,
    pub git_sha: &'a str,
    pub asset_url: &'a str,
    pub asset_sha256: &'a [u8],
    pub content_sha256: &'a [u8],
    pub asset_size: i32,
    pub body_cache: &'a [u8],
    pub manifest_json: &'a serde_json::Value,
    pub changelog: Option<&'a str>,
}

impl<'a> PluginRegistryRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn get_plugin_by_slug(&self, slug: &str) -> Result<Option<Plugin>, sqlx::Error> {
        sqlx::query_as("SELECT * FROM plugins WHERE slug = $1")
            .bind(slug)
            .fetch_optional(self.pool)
            .await
    }

    pub async fn get_plugin_by_github_repo_id(
        &self,
        github_repo_id: i64,
    ) -> Result<Option<Plugin>, sqlx::Error> {
        sqlx::query_as("SELECT * FROM plugins WHERE github_repo_id = $1")
            .bind(github_repo_id)
            .fetch_optional(self.pool)
            .await
    }

    pub async fn create_plugin(&self, p: NewPlugin<'_>) -> Result<Plugin, sqlx::Error> {
        sqlx::query_as(
            "INSERT INTO plugins (slug, owner_user_id, repo, github_repo_id, display_name, description, homepage)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             RETURNING *",
        )
        .bind(p.slug)
        .bind(p.owner_user_id)
        .bind(p.repo)
        .bind(p.github_repo_id)
        .bind(p.display_name)
        .bind(p.description)
        .bind(p.homepage)
        .fetch_one(self.pool)
        .await
    }

    pub async fn update_plugin_metadata(
        &self,
        plugin_id: i64,
        repo: &str,
        display_name: &str,
        description: &str,
        homepage: Option<&str>,
    ) -> Result<Plugin, sqlx::Error> {
        sqlx::query_as(
            "UPDATE plugins SET
                repo = $2, display_name = $3, description = $4,
                homepage = $5, updated_at = NOW()
             WHERE id = $1 RETURNING *",
        )
        .bind(plugin_id)
        .bind(repo)
        .bind(display_name)
        .bind(description)
        .bind(homepage)
        .fetch_one(self.pool)
        .await
    }

    pub async fn set_official(
        &self,
        plugin_id: i64,
        official: bool,
    ) -> Result<Plugin, sqlx::Error> {
        sqlx::query_as(
            "UPDATE plugins SET official = $2, updated_at = NOW()
             WHERE id = $1 RETURNING *",
        )
        .bind(plugin_id)
        .bind(official)
        .fetch_one(self.pool)
        .await
    }

    pub async fn set_unlisted(
        &self,
        plugin_id: i64,
        unlisted: bool,
    ) -> Result<Plugin, sqlx::Error> {
        sqlx::query_as(
            "UPDATE plugins SET
                unlisted = $2,
                unlisted_at = CASE WHEN $2 THEN NOW() ELSE NULL END,
                updated_at = NOW()
             WHERE id = $1 RETURNING *",
        )
        .bind(plugin_id)
        .bind(unlisted)
        .fetch_one(self.pool)
        .await
    }

    pub async fn unyank_release(&self, plugin_id: i64, version: &str) -> Result<bool, sqlx::Error> {
        sqlx::query(
            "UPDATE plugin_releases SET yanked = false, yanked_at = NULL, yanked_reason = NULL
             WHERE plugin_id = $1 AND version = $2",
        )
        .bind(plugin_id)
        .bind(version)
        .execute(self.pool)
        .await
        .map(|r| r.rows_affected() > 0)
    }

    pub async fn delete_plugin(&self, plugin_id: i64) -> Result<bool, sqlx::Error> {
        sqlx::query("DELETE FROM plugins WHERE id = $1")
            .bind(plugin_id)
            .execute(self.pool)
            .await
            .map(|r| r.rows_affected() > 0)
    }

    pub async fn release_install_count(
        &self,
        plugin_id: i64,
        version: &str,
    ) -> Result<i64, sqlx::Error> {
        let row: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM plugin_installs i
               JOIN plugin_releases r ON r.id = i.release_id
              WHERE r.plugin_id = $1 AND r.version = $2",
        )
        .bind(plugin_id)
        .bind(version)
        .fetch_one(self.pool)
        .await?;
        Ok(row.0)
    }

    pub async fn delete_release(&self, plugin_id: i64, version: &str) -> Result<bool, sqlx::Error> {
        sqlx::query("DELETE FROM plugin_releases WHERE plugin_id = $1 AND version = $2")
            .bind(plugin_id)
            .bind(version)
            .execute(self.pool)
            .await
            .map(|r| r.rows_affected() > 0)
    }

    pub async fn list_my_plugins_with_latest(
        &self,
        owner_user_id: i64,
    ) -> Result<Vec<OwnedPluginSummary>, sqlx::Error> {
        sqlx::query_as(
            "SELECT
                p.slug, p.display_name, p.description, p.repo, p.homepage,
                p.unlisted, p.unlisted_at, p.official, p.disabled, p.disabled_reason,
                p.created_at, p.updated_at,
                r.version AS latest_version, r.content_sha256 AS latest_content_sha256
             FROM plugins p
             LEFT JOIN LATERAL (
                SELECT version, content_sha256 FROM plugin_releases
                WHERE plugin_id = p.id AND NOT yanked
                ORDER BY created_at DESC LIMIT 1
             ) r ON true
             WHERE p.owner_user_id = $1
             ORDER BY p.created_at DESC",
        )
        .bind(owner_user_id)
        .fetch_all(self.pool)
        .await
    }

    pub async fn set_disabled(
        &self,
        plugin_id: i64,
        disabled: bool,
        reason: Option<&str>,
    ) -> Result<Plugin, sqlx::Error> {
        sqlx::query_as(
            "UPDATE plugins SET
                disabled = $2,
                disabled_reason = CASE WHEN $2 THEN $3 ELSE NULL END,
                disabled_at = CASE WHEN $2 THEN NOW() ELSE NULL END,
                updated_at = NOW()
             WHERE id = $1 RETURNING *",
        )
        .bind(plugin_id)
        .bind(disabled)
        .bind(reason)
        .fetch_one(self.pool)
        .await
    }

    pub async fn list_disabled_since(
        &self,
        since: DateTime<Utc>,
    ) -> Result<Vec<DisabledEntry>, sqlx::Error> {
        sqlx::query_as(
            "SELECT slug, disabled_reason AS reason, disabled_at
             FROM plugins
             WHERE disabled = true AND disabled_at IS NOT NULL AND disabled_at > $1
             ORDER BY disabled_at",
        )
        .bind(since)
        .fetch_all(self.pool)
        .await
    }

    pub async fn create_release(&self, r: NewRelease<'_>) -> Result<PluginRelease, sqlx::Error> {
        sqlx::query_as(
            "INSERT INTO plugin_releases
                (plugin_id, version, git_sha, asset_url, asset_sha256, content_sha256, asset_size,
                 body_cache, manifest_json, changelog)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             RETURNING id, plugin_id, version, git_sha, asset_url, asset_sha256, content_sha256,
                       asset_size, manifest_json, changelog, yanked, yanked_at, yanked_reason, created_at",
        )
        .bind(r.plugin_id)
        .bind(r.version)
        .bind(r.git_sha)
        .bind(r.asset_url)
        .bind(r.asset_sha256)
        .bind(r.content_sha256)
        .bind(r.asset_size)
        .bind(r.body_cache)
        .bind(r.manifest_json)
        .bind(r.changelog)
        .fetch_one(self.pool)
        .await
    }

    pub async fn get_release_by_version(
        &self,
        plugin_id: i64,
        version: &str,
    ) -> Result<Option<PluginRelease>, sqlx::Error> {
        sqlx::query_as(
            "SELECT id, plugin_id, version, git_sha, asset_url, asset_sha256, content_sha256,
                    asset_size, manifest_json, changelog, yanked, yanked_at, yanked_reason, created_at
             FROM plugin_releases WHERE plugin_id = $1 AND version = $2",
        )
        .bind(plugin_id)
        .bind(version)
        .fetch_optional(self.pool)
        .await
    }

    pub async fn get_latest_release(
        &self,
        plugin_id: i64,
    ) -> Result<Option<PluginRelease>, sqlx::Error> {
        sqlx::query_as(
            "SELECT id, plugin_id, version, git_sha, asset_url, asset_sha256, content_sha256,
                    asset_size, manifest_json, changelog, yanked, yanked_at, yanked_reason, created_at
             FROM plugin_releases
             WHERE plugin_id = $1 AND NOT yanked
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(plugin_id)
        .fetch_optional(self.pool)
        .await
    }

    pub async fn list_releases(&self, plugin_id: i64) -> Result<Vec<PluginRelease>, sqlx::Error> {
        sqlx::query_as(
            "SELECT id, plugin_id, version, git_sha, asset_url, asset_sha256, content_sha256,
                    asset_size, manifest_json, changelog, yanked, yanked_at, yanked_reason, created_at
             FROM plugin_releases
             WHERE plugin_id = $1
             ORDER BY created_at DESC",
        )
        .bind(plugin_id)
        .fetch_all(self.pool)
        .await
    }

    pub async fn get_release_body(
        &self,
        release_id: i64,
    ) -> Result<Option<ReleaseBody>, sqlx::Error> {
        sqlx::query_as(
            "SELECT body_cache, asset_url, asset_sha256 FROM plugin_releases WHERE id = $1",
        )
        .bind(release_id)
        .fetch_optional(self.pool)
        .await
    }

    pub async fn clear_old_body_caches(
        &self,
        plugin_id: i64,
        keep_release_id: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE plugin_releases SET body_cache = NULL
             WHERE plugin_id = $1 AND id != $2 AND body_cache IS NOT NULL",
        )
        .bind(plugin_id)
        .bind(keep_release_id)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_releases_missing_content_hash(
        &self,
    ) -> Result<Vec<(i64, Vec<u8>)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT id, body_cache FROM plugin_releases
             WHERE content_sha256 IS NULL AND body_cache IS NOT NULL",
        )
        .fetch_all(self.pool)
        .await
    }

    pub async fn set_release_content_hash(
        &self,
        release_id: i64,
        content_sha256: &[u8],
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE plugin_releases SET content_sha256 = $2 WHERE id = $1")
            .bind(release_id)
            .bind(content_sha256)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    pub async fn yank_release(
        &self,
        plugin_id: i64,
        version: &str,
        reason: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query(
            "UPDATE plugin_releases SET yanked = true, yanked_at = NOW(), yanked_reason = $3
             WHERE plugin_id = $1 AND version = $2",
        )
        .bind(plugin_id)
        .bind(version)
        .bind(reason)
        .execute(self.pool)
        .await
        .map(|r| r.rows_affected() > 0)
    }

    pub async fn upsert_install(
        &self,
        user_id: i64,
        plugin_id: i64,
        release_id: i64,
    ) -> Result<PluginInstall, sqlx::Error> {
        sqlx::query_as(
            "INSERT INTO plugin_installs (user_id, plugin_id, release_id)
             VALUES ($1, $2, $3)
             ON CONFLICT (user_id, plugin_id) DO UPDATE SET
                release_id = EXCLUDED.release_id,
                last_updated_at = NOW()
             RETURNING *",
        )
        .bind(user_id)
        .bind(plugin_id)
        .bind(release_id)
        .fetch_one(self.pool)
        .await
    }

    pub async fn get_install(
        &self,
        user_id: i64,
        plugin_id: i64,
    ) -> Result<Option<PluginInstall>, sqlx::Error> {
        sqlx::query_as("SELECT * FROM plugin_installs WHERE user_id = $1 AND plugin_id = $2")
            .bind(user_id)
            .bind(plugin_id)
            .fetch_optional(self.pool)
            .await
    }

    pub async fn delete_install(&self, user_id: i64, plugin_id: i64) -> Result<bool, sqlx::Error> {
        sqlx::query("DELETE FROM plugin_installs WHERE user_id = $1 AND plugin_id = $2")
            .bind(user_id)
            .bind(plugin_id)
            .execute(self.pool)
            .await
            .map(|r| r.rows_affected() > 0)
    }

    pub async fn list_user_installs(
        &self,
        user_id: i64,
    ) -> Result<Vec<InstalledWithLatest>, sqlx::Error> {
        sqlx::query_as(
            "SELECT
                p.slug,
                ir.version AS installed_version,
                COALESCE(lr.version, ir.version) AS latest_version,
                COALESCE(lr.git_sha, ir.git_sha) AS latest_git_sha,
                p.disabled,
                COALESCE(lr.id, ir.id) AS latest_release_id,
                lr.changelog AS latest_changelog,
                COALESCE(lr.asset_sha256, ir.asset_sha256) AS latest_asset_sha256,
                COALESCE(lr.asset_size, ir.asset_size) AS latest_asset_size,
                COALESCE(lr.created_at, ir.created_at) AS latest_created_at,
                COALESCE(lr.manifest_json, ir.manifest_json) AS latest_manifest_json
             FROM plugin_installs pi
             JOIN plugins p ON p.id = pi.plugin_id
             JOIN plugin_releases ir ON ir.id = pi.release_id
             LEFT JOIN LATERAL (
                SELECT * FROM plugin_releases
                WHERE plugin_id = pi.plugin_id AND NOT yanked
                ORDER BY created_at DESC LIMIT 1
             ) lr ON true
             WHERE pi.user_id = $1
             ORDER BY p.slug",
        )
        .bind(user_id)
        .fetch_all(self.pool)
        .await
    }

    pub async fn upsert_rating(
        &self,
        user_id: i64,
        plugin_id: i64,
        stars: i16,
        review: Option<&str>,
    ) -> Result<PluginRating, sqlx::Error> {
        sqlx::query_as(
            "INSERT INTO plugin_ratings (user_id, plugin_id, stars, review)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (user_id, plugin_id) DO UPDATE SET
                stars = EXCLUDED.stars,
                review = EXCLUDED.review,
                updated_at = NOW()
             RETURNING *",
        )
        .bind(user_id)
        .bind(plugin_id)
        .bind(stars)
        .bind(review)
        .fetch_one(self.pool)
        .await
    }

    pub async fn delete_rating(&self, user_id: i64, plugin_id: i64) -> Result<bool, sqlx::Error> {
        sqlx::query("DELETE FROM plugin_ratings WHERE user_id = $1 AND plugin_id = $2")
            .bind(user_id)
            .bind(plugin_id)
            .execute(self.pool)
            .await
            .map(|r| r.rows_affected() > 0)
    }

    pub async fn get_user_rating(
        &self,
        user_id: i64,
        plugin_id: i64,
    ) -> Result<Option<PluginRating>, sqlx::Error> {
        sqlx::query_as("SELECT * FROM plugin_ratings WHERE user_id = $1 AND plugin_id = $2")
            .bind(user_id)
            .bind(plugin_id)
            .fetch_optional(self.pool)
            .await
    }

    pub async fn list_plugin_ratings(
        &self,
        plugin_id: i64,
        limit: i64,
    ) -> Result<Vec<PluginRating>, sqlx::Error> {
        sqlx::query_as(
            "SELECT * FROM plugin_ratings WHERE plugin_id = $1 AND review IS NOT NULL
             ORDER BY updated_at DESC LIMIT $2",
        )
        .bind(plugin_id)
        .bind(limit)
        .fetch_all(self.pool)
        .await
    }

    pub async fn get_sort_config(&self) -> Result<PluginSortConfig, sqlx::Error> {
        sqlx::query_as("SELECT * FROM plugin_sort_config WHERE id = 1")
            .fetch_one(self.pool)
            .await
    }

    pub async fn list_plugins(
        &self,
        sort: PluginSortMode,
        query: Option<&str>,
        official: Option<bool>,
        include_hidden: bool,
        limit: i64,
        offset: i64,
    ) -> Result<(i64, Vec<PluginSummary>), sqlx::Error> {
        let (total,): (i64,) = sqlx::query_as(&format!(
            "SELECT COUNT(*)::bigint FROM plugins p
             WHERE ($3::bool OR (NOT p.disabled AND NOT p.unlisted))
               AND {SEARCH_TERMS_MATCH}
               AND ($2::bool IS NULL OR p.official = $2)",
        ))
        .bind(query)
        .bind(official)
        .bind(include_hidden)
        .fetch_one(self.pool)
        .await?;

        let order_sql = match sort {
            PluginSortMode::Popular => "score DESC",
            PluginSortMode::Rating => "rating_bayesian DESC, rating_count DESC",
            PluginSortMode::Recent => "last_released_at DESC NULLS LAST",
            PluginSortMode::New => "created_at DESC",
        };

        let sql = format!(
            r#"
            WITH stats AS (
                SELECT
                    p.id, p.slug, p.display_name, p.description, p.official,
                    p.unlisted, p.disabled,
                    p.updated_at, p.created_at,
                    COALESCE((
                        SELECT u.github_username FROM starfish_users u WHERE u.id = p.owner_user_id
                    ), 'unknown') AS author,
                    (SELECT u.discord_id FROM starfish_users u WHERE u.id = p.owner_user_id) AS owner_discord_id,
                    COALESCE((
                        SELECT COUNT(*) FROM plugin_installs pi
                        WHERE pi.plugin_id = p.id AND pi.installed_at > NOW() - INTERVAL '30 days'
                    ), 0)::bigint AS installs_30d,
                    COALESCE((
                        SELECT COUNT(*) FROM plugin_installs WHERE plugin_id = p.id
                    ), 0)::bigint AS installs_total,
                    (SELECT AVG(stars)::real FROM plugin_ratings WHERE plugin_id = p.id) AS rating_mean,
                    COALESCE((
                        SELECT COUNT(*) FROM plugin_ratings WHERE plugin_id = p.id
                    ), 0)::bigint AS rating_count,
                    (SELECT version FROM plugin_releases
                        WHERE plugin_id = p.id AND NOT yanked
                        ORDER BY created_at DESC LIMIT 1) AS latest_version,
                    (SELECT MAX(created_at) FROM plugin_releases
                        WHERE plugin_id = p.id AND NOT yanked) AS last_released_at
                FROM plugins p
                WHERE ($5::bool OR (NOT p.disabled AND NOT p.unlisted))
                  AND {SEARCH_TERMS_MATCH}
                  AND ($2::bool IS NULL OR p.official = $2)
                  AND EXISTS (SELECT 1 FROM plugin_releases WHERE plugin_id = p.id AND NOT yanked)
            ),
            bayes AS (
                SELECT s.*,
                    ((c.rating_prior_confidence * c.rating_prior_mean) + COALESCE(s.rating_mean, 0) * s.rating_count)
                        / (c.rating_prior_confidence + s.rating_count) AS rating_bayesian
                FROM stats s, plugin_sort_config c WHERE c.id = 1
            ),
            ranked AS (
                SELECT b.*,
                    PERCENT_RANK() OVER (ORDER BY installs_30d)                    AS velocity_pct,
                    PERCENT_RANK() OVER (ORDER BY rating_bayesian)                 AS rating_pct,
                    PERCENT_RANK() OVER (ORDER BY last_released_at NULLS FIRST)    AS recency_pct
                FROM bayes b
            )
            SELECT
                r.slug, r.display_name, r.description, r.author, r.owner_discord_id, r.official,
                r.unlisted, r.disabled,
                r.latest_version, r.updated_at,
                r.installs_30d, r.installs_total,
                r.rating_mean, r.rating_count, r.rating_bayesian::real AS rating_bayesian,
                (r.velocity_pct * c.velocity_weight + r.rating_pct * c.rating_weight + r.recency_pct * c.recency_weight) AS score
            FROM ranked r, plugin_sort_config c WHERE c.id = 1
            ORDER BY {order_sql}
            LIMIT $3 OFFSET $4
            "#,
        );

        let plugins: Vec<PluginSummary> = sqlx::query_as(&sql)
            .bind(query)
            .bind(official)
            .bind(limit)
            .bind(offset)
            .bind(include_hidden)
            .fetch_all(self.pool)
            .await?;

        Ok((total, plugins))
    }

    pub async fn plugin_rating_stats(
        &self,
        plugin_id: i64,
    ) -> Result<(Option<f32>, i64, f32), sqlx::Error> {
        let row: (Option<f32>, i64, f32) = sqlx::query_as(
            "SELECT
                (SELECT AVG(stars)::real FROM plugin_ratings WHERE plugin_id = $1),
                (SELECT COUNT(*)::bigint FROM plugin_ratings WHERE plugin_id = $1),
                (
                    SELECT ((c.rating_prior_confidence * c.rating_prior_mean) + COALESCE((SELECT SUM(stars)::real FROM plugin_ratings WHERE plugin_id = $1), 0))
                        / (c.rating_prior_confidence + COALESCE((SELECT COUNT(*)::real FROM plugin_ratings WHERE plugin_id = $1), 0))
                    FROM plugin_sort_config c WHERE c.id = 1
                )::real
            ",
        )
        .bind(plugin_id)
        .fetch_one(self.pool)
        .await?;
        Ok(row)
    }

    pub async fn plugin_install_counts(&self, plugin_id: i64) -> Result<(i64, i64), sqlx::Error> {
        let row: (i64, i64) = sqlx::query_as(
            "SELECT
                (SELECT COUNT(*)::bigint FROM plugin_installs WHERE plugin_id = $1 AND installed_at > NOW() - INTERVAL '30 days'),
                (SELECT COUNT(*)::bigint FROM plugin_installs WHERE plugin_id = $1)",
        )
        .bind(plugin_id)
        .fetch_one(self.pool)
        .await?;
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        let url = std::env::var("DATABASE_URL").ok()?;
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .ok()
    }

    async fn cleanup_rating_fixtures(pool: &PgPool, discord_id: i64, github_repo_id: i64) {
        sqlx::query(
            "DELETE FROM plugins WHERE github_repo_id = $1;
             DELETE FROM starfish_users WHERE discord_id = $2",
        )
        .bind(github_repo_id)
        .bind(discord_id)
        .execute(pool)
        .await
        .ok();
    }

    #[tokio::test]
    async fn delete_rating_removes_an_upserted_review() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = PluginRegistryRepository::new(&pool);
        let nonce = Utc::now().timestamp_nanos_opt().unwrap();
        let discord_id = nonce;
        let github_repo_id = nonce;
        cleanup_rating_fixtures(&pool, discord_id, github_repo_id).await;

        let (user_id,): (i64,) =
            sqlx::query_as("INSERT INTO starfish_users (discord_id) VALUES ($1) RETURNING id")
                .bind(discord_id)
                .fetch_one(&pool)
                .await
                .unwrap();

        let plugin = repo
            .create_plugin(NewPlugin {
                slug: &format!("test-plugin-{nonce}"),
                owner_user_id: user_id,
                repo: "test/repo",
                github_repo_id,
                display_name: "Test Plugin",
                description: "fixture",
                homepage: None,
            })
            .await
            .unwrap();

        repo.upsert_rating(user_id, plugin.id, 5, Some("great plugin"))
            .await
            .unwrap();
        assert!(
            repo.get_user_rating(user_id, plugin.id)
                .await
                .unwrap()
                .is_some()
        );

        let deleted = repo.delete_rating(user_id, plugin.id).await.unwrap();
        assert!(deleted);
        assert!(
            repo.get_user_rating(user_id, plugin.id)
                .await
                .unwrap()
                .is_none()
        );

        let deleted_again = repo.delete_rating(user_id, plugin.id).await.unwrap();
        assert!(!deleted_again);

        cleanup_rating_fixtures(&pool, discord_id, github_repo_id).await;
    }

    #[tokio::test]
    async fn delete_plugin_with_installs_clears_every_trace() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = PluginRegistryRepository::new(&pool);
        let nonce = Utc::now().timestamp_nanos_opt().unwrap();
        let discord_id = nonce;
        let github_repo_id = nonce;
        cleanup_rating_fixtures(&pool, discord_id, github_repo_id).await;

        let (user_id,): (i64,) =
            sqlx::query_as("INSERT INTO starfish_users (discord_id) VALUES ($1) RETURNING id")
                .bind(discord_id)
                .fetch_one(&pool)
                .await
                .unwrap();

        let slug = format!("test-delete-{nonce}");
        let plugin = repo
            .create_plugin(NewPlugin {
                slug: &slug,
                owner_user_id: user_id,
                repo: "test/delete-repo",
                github_repo_id,
                display_name: "Delete Fixture",
                description: "fixture",
                homepage: None,
            })
            .await
            .unwrap();

        let release = repo
            .create_release(NewRelease {
                plugin_id: plugin.id,
                version: "1.0.0",
                git_sha: "0000000000000000000000000000000000000000",
                asset_url: "https://example.com/plugin.zip",
                asset_sha256: &[0u8; 32],
                content_sha256: &[0u8; 32],
                asset_size: 1,
                body_cache: b"zip",
                manifest_json: &serde_json::json!({}),
                changelog: None,
            })
            .await
            .unwrap();

        repo.upsert_install(user_id, plugin.id, release.id)
            .await
            .unwrap();
        repo.upsert_rating(user_id, plugin.id, 4, None)
            .await
            .unwrap();

        let (_, installs_total) = repo.plugin_install_counts(plugin.id).await.unwrap();
        assert_eq!(installs_total, 1);

        assert!(repo.delete_plugin(plugin.id).await.unwrap());

        assert!(repo.get_plugin_by_slug(&slug).await.unwrap().is_none());
        assert!(
            repo.get_install(user_id, plugin.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            repo.get_user_rating(user_id, plugin.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(repo.get_latest_release(plugin.id).await.unwrap().is_none());
        assert!(repo.list_user_installs(user_id).await.unwrap().is_empty());

        cleanup_rating_fixtures(&pool, discord_id, github_repo_id).await;
    }

    #[tokio::test]
    async fn list_plugins_hidden_is_superset_of_visible() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = PluginRegistryRepository::new(&pool);
        let nonce = Utc::now().timestamp_nanos_opt().unwrap();

        let (user_id,): (i64,) =
            sqlx::query_as("INSERT INTO starfish_users (discord_id) VALUES ($1) RETURNING id")
                .bind(nonce)
                .fetch_one(&pool)
                .await
                .unwrap();

        let mut plugins = Vec::new();
        for (offset, name) in ["visible", "unlisted", "disabled"].into_iter().enumerate() {
            let plugin = repo
                .create_plugin(NewPlugin {
                    slug: &format!("test-listing-{nonce}-{name}"),
                    owner_user_id: user_id,
                    repo: "test/listing-repo",
                    github_repo_id: nonce + offset as i64,
                    display_name: "Listing Fixture",
                    description: "fixture",
                    homepage: None,
                })
                .await
                .unwrap();
            repo.create_release(NewRelease {
                plugin_id: plugin.id,
                version: "1.0.0",
                git_sha: "0000000000000000000000000000000000000000",
                asset_url: "https://example.com/plugin.zip",
                asset_sha256: &[0u8; 32],
                content_sha256: &[0u8; 32],
                asset_size: 1,
                body_cache: b"zip",
                manifest_json: &serde_json::json!({}),
                changelog: None,
            })
            .await
            .unwrap();
            plugins.push(plugin);
        }
        repo.set_unlisted(plugins[1].id, true).await.unwrap();
        repo.set_disabled(plugins[2].id, true, None).await.unwrap();

        // Searching for the nonce scopes both listings to this test's plugins,
        // so plugins other tests create or delete concurrently can't skew them.
        let query = nonce.to_string();
        let (visible_total, visible) = repo
            .list_plugins(PluginSortMode::New, Some(&query), None, false, 200, 0)
            .await
            .expect("visible listing runs");
        let (hidden_total, hidden) = repo
            .list_plugins(PluginSortMode::New, Some(&query), None, true, 200, 0)
            .await
            .expect("hidden listing runs");

        assert_eq!(visible_total, 1);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].slug, plugins[0].slug);
        assert_eq!(hidden_total, 3);
        assert_eq!(hidden.len(), 3);

        for plugin in &plugins {
            repo.delete_plugin(plugin.id).await.unwrap();
        }
        cleanup_rating_fixtures(&pool, nonce, nonce).await;
    }

    #[tokio::test]
    async fn backfill_accessors_find_and_fill_missing_content_hashes() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = PluginRegistryRepository::new(&pool);
        let nonce = Utc::now().timestamp_nanos_opt().unwrap();
        cleanup_rating_fixtures(&pool, nonce, nonce).await;

        let (user_id,): (i64,) =
            sqlx::query_as("INSERT INTO starfish_users (discord_id) VALUES ($1) RETURNING id")
                .bind(nonce)
                .fetch_one(&pool)
                .await
                .unwrap();

        let plugin = repo
            .create_plugin(NewPlugin {
                slug: &format!("test-backfill-plugin-{nonce}"),
                owner_user_id: user_id,
                repo: "test/backfill-repo",
                github_repo_id: nonce,
                display_name: "Test Backfill Plugin",
                description: "fixture",
                homepage: None,
            })
            .await
            .unwrap();

        let release = repo
            .create_release(NewRelease {
                plugin_id: plugin.id,
                version: "1.0.0",
                git_sha: "0123456789abcdef0123456789abcdef01234567",
                asset_url: "https://example.com/plugin.zip",
                asset_sha256: b"asset-hash",
                content_sha256: b"placeholder",
                asset_size: 42,
                body_cache: b"zip-bytes",
                manifest_json: &serde_json::json!({}),
                changelog: None,
            })
            .await
            .unwrap();

        sqlx::query("UPDATE plugin_releases SET content_sha256 = NULL WHERE id = $1")
            .bind(release.id)
            .execute(&pool)
            .await
            .unwrap();

        let missing = repo.list_releases_missing_content_hash().await.unwrap();
        let row = missing
            .iter()
            .find(|(id, _)| *id == release.id)
            .expect("nulled release appears in backfill listing");
        assert_eq!(row.1.as_slice(), b"zip-bytes");

        repo.set_release_content_hash(release.id, b"computed-hash")
            .await
            .unwrap();

        let missing = repo.list_releases_missing_content_hash().await.unwrap();
        assert!(missing.iter().all(|(id, _)| *id != release.id));

        let refreshed = repo
            .get_release_by_version(plugin.id, "1.0.0")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            refreshed.content_sha256.as_deref(),
            Some(b"computed-hash".as_slice())
        );

        cleanup_rating_fixtures(&pool, nonce, nonce).await;
    }

    #[tokio::test]
    async fn list_my_plugins_with_latest_carries_release_version_and_hash() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = PluginRegistryRepository::new(&pool);
        let nonce = Utc::now().timestamp_nanos_opt().unwrap();
        let discord_id = nonce;
        let github_repo_id = nonce;
        cleanup_rating_fixtures(&pool, discord_id, github_repo_id).await;

        let (user_id,): (i64,) =
            sqlx::query_as("INSERT INTO starfish_users (discord_id) VALUES ($1) RETURNING id")
                .bind(discord_id)
                .fetch_one(&pool)
                .await
                .unwrap();

        let plugin = repo
            .create_plugin(NewPlugin {
                slug: &format!("test-owned-plugin-{nonce}"),
                owner_user_id: user_id,
                repo: "test/owned-repo",
                github_repo_id,
                display_name: "Test Owned Plugin",
                description: "fixture",
                homepage: None,
            })
            .await
            .unwrap();

        let content_hash = b"deterministic-test-content-hash";
        repo.create_release(NewRelease {
            plugin_id: plugin.id,
            version: "1.1.0",
            git_sha: "0123456789abcdef0123456789abcdef01234567",
            asset_url: "https://example.com/plugin.zip",
            asset_sha256: b"asset-hash",
            content_sha256: content_hash,
            asset_size: 42,
            body_cache: b"",
            manifest_json: &serde_json::json!({}),
            changelog: None,
        })
        .await
        .unwrap();

        let owned = repo.list_my_plugins_with_latest(user_id).await.unwrap();
        let row = owned
            .iter()
            .find(|p| p.slug == plugin.slug)
            .expect("owned plugin appears in listing");

        assert_eq!(row.latest_version.as_deref(), Some("1.1.0"));
        assert_eq!(
            row.latest_content_sha256.as_deref(),
            Some(content_hash.as_slice())
        );

        cleanup_rating_fixtures(&pool, discord_id, github_repo_id).await;
    }
}
