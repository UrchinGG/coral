mod codes;
mod connection;
mod protocol;

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tracing::{info, warn};

use crate::connection::ServerState;

const DEFAULT_MOTD: &str = "Coral Account Linking\nJoin and copy the provided 4-digit code";
const DEFAULT_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SESSION_CHECKS: usize = 4;
const MAX_CONNECTIONS: usize = 256;
const ACCEPT_BACKOFF_MIN: Duration = Duration::from_millis(100);
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(1);

type FormatFn = Box<dyn Fn(&str) -> String + Send + Sync>;

pub struct VerifyServer {
    address: String,
    api_url: String,
    api_key: String,
    disconnect_message: Option<FormatFn>,
}

impl VerifyServer {
    pub fn new(
        address: impl Into<String>,
        api_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            address: address.into(),
            api_url: api_url.into(),
            api_key: api_key.into(),
            disconnect_message: None,
        }
    }

    pub fn disconnect_message(
        mut self,
        f: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> Self {
        self.disconnect_message = Some(Box::new(f));
        self
    }

    pub async fn start(self) -> std::io::Result<()> {
        info!("generating RSA keypair...");
        let http = reqwest::Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(std::io::Error::other)?;
        let state = Arc::new(ServerState {
            key: mc_proto::crypto::ServerKey::generate(),
            codes: codes::CodeStore::new(http.clone(), self.api_url, self.api_key),
            http,
            session_permits: Semaphore::new(MAX_SESSION_CHECKS),
            motd: DEFAULT_MOTD.into(),
            server_icon: Some(base64::engine::general_purpose::STANDARD.encode(DEFAULT_ICON_PNG)),
            format_disconnect: self.disconnect_message.unwrap_or_else(|| {
                Box::new(|code| {
                    format!("Your verification code is: §a§l{code}\n\n§7Expires in 2 minutes.")
                })
            }),
        });
        let listener = TcpListener::bind(&self.address).await?;
        info!("verify server listening on {}", self.address);
        let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let mut backoff = ACCEPT_BACKOFF_MIN;
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    backoff = ACCEPT_BACKOFF_MIN;
                    let Ok(permit) = Arc::clone(&connections).try_acquire_owned() else {
                        warn!("connection limit reached, dropping connection");
                        continue;
                    };
                    tokio::spawn(connection::handle_connection(
                        stream,
                        Arc::clone(&state),
                        permit,
                    ));
                }
                Err(e) => {
                    tracing::error!("accept failed: {e}");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(ACCEPT_BACKOFF_MAX);
                }
            }
        }
    }
}
