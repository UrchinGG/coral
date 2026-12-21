use std::io;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("connection failed: {0}")]
    Io(#[from] io::Error),
    #[error("proxy failed: {0}")]
    Proxy(#[from] tokio_socks::Error),
    #[error("invalid proxy address, expected socks5://[user:pass@]host[:port]")]
    InvalidProxy,
    #[error("timed out {0}")]
    Timeout(&'static str),
    #[error("the server sent a malformed {0}")]
    Malformed(&'static str),
    #[error("the server refused the login: {0}")]
    LoginRefused(String),
    #[error("the server's public key is unusable: {0}")]
    PublicKey(String),
    #[error("kicked: {0}")]
    Kicked(String),
    #[error("the connection ended")]
    ConnectionEnded,
    #[error("request failed: {0}")]
    Http(#[from] ureq::Error),
    #[error("{service} rejected the sign-in ({status}): {detail}")]
    SignIn {
        service: &'static str,
        status: u16,
        detail: String,
    },
    #[error("the sign-in code expired before it was approved")]
    SignInExpired,
    #[error("a background task stopped: {0}")]
    Task(#[from] tokio::task::JoinError),
    #[error("unreadable account file: {0}")]
    Json(#[from] serde_json::Error),
    #[error("could not write the recording: {0}")]
    Recording(#[from] replay_file::Error),
}
