//! The dashboard's read-only MCP server, and the OAuth sign-in that lets staff connect apps to it.

use std::sync::Arc;

use axum::Router;
use axum::routing::{any, get, post};
use sqlx::PgPool;
use url::Url;

use crate::auth::AuthConfig;

pub mod connections;
mod grants;
mod oauth;
mod redact;
mod server;
pub mod store;
#[cfg(test)]
mod tests;
mod tools;

use grants::Grants;
use store::Store;

const PATH: &str = "/mcp";
const SCOPE: &str = "mcp";

#[derive(Clone)]
pub struct McpState {
    auth: Arc<AuthConfig>,
    grants: Grants,
    pool: PgPool,
}

impl McpState {
    pub fn new(auth: Arc<AuthConfig>, store: Arc<dyn Store>, pool: PgPool) -> Self {
        Self {
            auth,
            grants: Grants::new(store),
            pool,
        }
    }

    /// Keeps sign-ins in memory and has no database to record actions in.
    #[cfg(test)]
    pub fn unstored(auth: Arc<AuthConfig>) -> Self {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(1))
            .connect_lazy("postgres://127.0.0.1:1/none")
            .unwrap();
        Self::new(auth, Arc::new(store::tests::MemoryStore::default()), pool)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.issuer())
    }

    fn issuer(&self) -> String {
        issuer(&self.auth.base_url)
    }

    fn resource(&self) -> String {
        self.url(PATH)
    }
}

fn issuer(base: &Url) -> String {
    base.origin().ascii_serialization()
}

/// Routes at the site's root, outside the dashboard: apps bring tokens here, never the cookie.
/// `api` must already check permissions, since tools call it as the connected staff member.
pub fn router<S>(state: McpState, api: Router) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let mcp = any(server::entry).with_state(server::McpEndpoint::new(state.clone(), api));
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth::protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(oauth::protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth::authorization_server),
        )
        .route("/oauth/register", post(oauth::register))
        .route("/oauth/authorize", get(oauth::authorize))
        .route("/oauth/token", post(oauth::token))
        .route("/oauth/revoke", post(oauth::revoke))
        .with_state(state)
        .route(PATH, mcp)
}
