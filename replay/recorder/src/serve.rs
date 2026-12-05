use std::collections::HashMap;
use std::error::Error as StdError;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use database::{Database, PoolSettings, RecorderAccount, RecorderRepository, RecorderState};
use replay_recorder::{
    Bot, BotState, Endpoint, Error, Http, Identity, MIN_NETWORK_LEVEL, Profile, Proxy,
    await_approval, request_device_code, sign_in,
};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval, sleep};
use uuid::Uuid;

use crate::vault::Vault;

const POOL: PoolSettings = PoolSettings {
    max_connections: 4,
    acquire_timeout: Duration::from_secs(10),
    statement_timeout: Duration::from_secs(5),
    application_name: "coral-recorder",
};
const DATABASE_URL: &str = "DATABASE_URL";
const CORAL_API_URL: &str = "CORAL_API_URL";
const INTERNAL_API_KEY: &str = "INTERNAL_API_KEY";
const TOKEN_KEY: &str = "RECORDER_TOKEN_KEY";
const API_KEY_HEADER: &str = "X-API-Key";
const API_TIMEOUT: Duration = Duration::from_secs(30);
const MINECRAFT_PORT: u16 = 25565;
const PROXY_SCHEME: &str = "socks5h://";
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const RESTART_DELAY: Duration = Duration::from_secs(60);
const WAITING_FOR_EXIT: &str = "Waiting for a free exit. Ask the owner to add one.";

pub type Failure = Box<dyn StdError + Send + Sync>;
type Outcome<T> = Result<T, Failure>;

struct Service {
    database: Database,
    vault: Vault,
    api: CoralApi,
    server: String,
}

struct CoralApi {
    agent: ureq::Agent,
    url: String,
    key: String,
}

enum Refusal {
    Stop(String),
    Reject(String),
}

pub async fn serve(server: String) -> Outcome<()> {
    let service = Arc::new(Service::from_environment(server).await?);
    let mut bots: HashMap<i64, JoinHandle<()>> = HashMap::new();
    let mut ticker = interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        match service.accounts().accounts().await {
            Ok(accounts) => reconcile(&service, &mut bots, accounts),
            Err(error) => eprintln!("could not read the recorder accounts: {error}"),
        }
    }
}

fn reconcile(
    service: &Arc<Service>,
    bots: &mut HashMap<i64, JoinHandle<()>>,
    accounts: Vec<RecorderAccount>,
) {
    bots.retain(|id, bot| {
        let wanted = accounts
            .iter()
            .any(|account| account.id == *id && wants_bot(account));
        if !wanted {
            bot.abort();
        }
        wanted && !bot.is_finished()
    });
    for account in accounts.into_iter().filter(wants_bot) {
        bots.entry(account.id)
            .or_insert_with(|| tokio::spawn(run(service.clone(), account)));
    }
}

async fn run(service: Arc<Service>, account: RecorderAccount) {
    if let Err(error) = service.run_account(&account).await {
        eprintln!("recorder account {}: {error}", account.id);
        sleep(RESTART_DELAY).await;
    }
}

impl Service {
    async fn from_environment(server: String) -> Outcome<Service> {
        let variable = |name: &str| std::env::var(name).map_err(|_| format!("{name} is not set"));
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(API_TIMEOUT))
            .build()
            .into();
        Ok(Service {
            database: Database::connect_with(&variable(DATABASE_URL)?, POOL).await?,
            vault: Vault::from_hex(&variable(TOKEN_KEY)?)?,
            api: CoralApi {
                agent,
                url: variable(CORAL_API_URL)?.trim_end_matches('/').to_owned(),
                key: variable(INTERNAL_API_KEY)?,
            },
            server,
        })
    }

    fn accounts(&self) -> RecorderRepository<'_> {
        RecorderRepository::new(self.database.pool())
    }

    async fn run_account(&self, account: &RecorderAccount) -> Outcome<()> {
        let Some(exit) = self.accounts().claim_proxy(account.id).await? else {
            self.accounts()
                .set_state_detail(account.id, WAITING_FOR_EXIT)
                .await?;
            return Ok(());
        };
        let proxy: Proxy = format!("{PROXY_SCHEME}{}", exit.address).parse()?;
        let http = Http::new(Some(&proxy))?;
        if needs_sign_in(account)
            && let Err(refusal) = self.sign_in_account(account, &http).await?
        {
            return self.refuse(account.id, refusal).await;
        }
        self.run_bot(account.id, proxy, http).await
    }

    async fn sign_in_account(
        &self,
        account: &RecorderAccount,
        http: &Http,
    ) -> Outcome<Result<(), Refusal>> {
        let stop = |reason: String| Ok(Err(Refusal::Stop(reason)));
        let code = match request_device_code(http).await {
            Ok(code) => code,
            Err(error) => return stop(format!("Couldn't reach Microsoft: {error}.")),
        };
        let expires_at = Utc::now() + code.lifetime();
        self.accounts()
            .offer_sign_in(
                account.id,
                &code.user_code,
                &code.verification_uri,
                expires_at,
            )
            .await?;
        let approved = match await_approval(http, &code).await {
            Ok(refresh_token) => sign_in(http, &refresh_token).await,
            Err(error) => Err(error),
        };
        let session = match approved {
            Ok(session) => session,
            Err(error) => return stop(format!("The sign-in didn't finish: {error}.")),
        };
        let name = &session.identity.name;
        let uuid = Uuid::parse_str(&session.identity.uuid)?;
        if account
            .minecraft_uuid
            .is_some_and(|expected| expected != uuid)
        {
            return stop(format!(
                "That sign-in was for {name}, a different account. Sign in again with the \
                 right Microsoft account, or add {name} separately."
            ));
        }
        let others = self.accounts().accounts().await?;
        let duplicate =
            |other: &RecorderAccount| other.id != account.id && other.minecraft_uuid == Some(uuid);
        if others.iter().any(duplicate) {
            return Ok(Err(Refusal::Reject(format!(
                "{name} has already been added."
            ))));
        }
        let profile = match self.api.player(uuid).await {
            Ok(player) => Profile::from_player(&player.unwrap_or(Value::Null)),
            Err(error) => {
                return stop(format!(
                    "Couldn't check {name}'s Hypixel level: {error}. Sign in again."
                ));
            }
        };
        if !profile.may_record() {
            return Ok(Err(Refusal::Reject(format!(
                "{name} is Hypixel network level {}. Replay bots need level \
                 {MIN_NETWORK_LEVEL} or above.",
                profile.network_level.floor()
            ))));
        }
        let sealed = self.vault.seal(&session.refresh_token)?;
        let accounts = self.accounts();
        accounts
            .complete_sign_in(account.id, uuid, name, &sealed)
            .await?;
        accounts
            .set_profile(
                account.id,
                profile.rank.as_str(),
                profile.network_level as f32,
            )
            .await?;
        Ok(Ok(()))
    }

    async fn refuse(&self, id: i64, refusal: Refusal) -> Outcome<()> {
        match refusal {
            Refusal::Stop(reason) => {
                self.accounts()
                    .set_state(id, RecorderState::Stopped, &reason)
                    .await?
            }
            Refusal::Reject(reason) => self.accounts().reject(id, &reason).await?,
        }
        Ok(())
    }

    async fn run_bot(&self, id: i64, proxy: Proxy, http: Http) -> Outcome<()> {
        let bot = Bot {
            endpoint: Endpoint {
                host: self.server.clone(),
                port: MINECRAFT_PORT,
            },
            proxy: Some(proxy),
            http: http.clone(),
        };
        let (_job_sender, jobs) = mpsc::channel(1);
        let (state, mut states) = watch::channel(BotState::Connecting);
        let reporting = async {
            loop {
                let current = states.borrow_and_update().clone();
                self.report(id, &current).await?;
                if states.changed().await.is_err() {
                    return Ok(());
                }
            }
        };
        let finished: Outcome<()> = tokio::select! {
            _ = bot.run(|| self.identify(id, &http), jobs, state) => Ok(()),
            reported = reporting => reported,
        };
        finished?;
        let last = states.borrow().clone();
        self.report(id, &last).await
    }

    async fn report(&self, id: i64, state: &BotState) -> Outcome<()> {
        let (state, detail) = describe(state);
        Ok(self.accounts().set_state(id, state, detail).await?)
    }

    async fn identify(&self, id: i64, http: &Http) -> Result<Identity, Error> {
        let accounts = self.accounts();
        let sealed = accounts
            .refresh_token(id)
            .await
            .map_err(unavailable)?
            .ok_or_else(|| unavailable("the account has no stored sign-in"))?;
        let refresh_token = self.vault.open(&sealed).map_err(unavailable)?;
        let session = sign_in(http, &refresh_token).await?;
        let sealed = self
            .vault
            .seal(&session.refresh_token)
            .map_err(unavailable)?;
        accounts
            .store_refresh_token(id, &sealed)
            .await
            .map_err(unavailable)?;
        Ok(session.identity)
    }
}

impl CoralApi {
    async fn player(&self, uuid: Uuid) -> Outcome<Option<Value>> {
        let url = format!("{}/v3/hypixel/player?player={}", self.url, uuid.simple());
        let (agent, key) = (self.agent.clone(), self.key.clone());
        tokio::task::spawn_blocking(move || {
            match agent.get(&url).header(API_KEY_HEADER, &key).call() {
                Ok(mut response) => {
                    let body: Value = response.body_mut().read_json()?;
                    Ok(body
                        .get("player")
                        .filter(|player| !player.is_null())
                        .cloned())
                }
                Err(ureq::Error::StatusCode(404)) => Ok(None),
                Err(error) => Err(error.into()),
            }
        })
        .await?
    }
}

fn wants_bot(account: &RecorderAccount) -> bool {
    account.enabled && account.state != RecorderState::Stopped.as_str()
}

fn needs_sign_in(account: &RecorderAccount) -> bool {
    let signing_in = [
        RecorderState::SignInRequested,
        RecorderState::AwaitingApproval,
    ];
    account.minecraft_uuid.is_none()
        || signing_in
            .iter()
            .any(|state| account.state == state.as_str())
}

fn describe(state: &BotState) -> (RecorderState, &str) {
    match state {
        BotState::Connecting => (RecorderState::Connecting, ""),
        BotState::Ready => (RecorderState::Ready, ""),
        BotState::Busy => (RecorderState::Busy, ""),
        BotState::Reconnecting(detail) => (RecorderState::Reconnecting, detail),
        BotState::Stopped(detail) => (RecorderState::Stopped, detail),
    }
}

fn unavailable(reason: impl Into<Failure>) -> Error {
    Error::Io(io::Error::other(reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(state: RecorderState, signed_in: bool, enabled: bool) -> RecorderAccount {
        RecorderAccount {
            id: 1,
            added_by: 7,
            minecraft_uuid: signed_in.then(Uuid::nil),
            minecraft_name: None,
            hypixel_rank: None,
            network_level: None,
            enabled,
            state: state.as_str().to_owned(),
            state_detail: String::new(),
            state_since: Utc::now(),
            sign_in_code: None,
            sign_in_url: None,
            sign_in_expires_at: None,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn stopped_and_switched_off_accounts_get_no_bot() {
        assert!(wants_bot(&account(
            RecorderState::SignInRequested,
            false,
            true
        )));
        assert!(wants_bot(&account(RecorderState::Ready, true, true)));
        assert!(!wants_bot(&account(RecorderState::Ready, true, false)));
        assert!(!wants_bot(&account(RecorderState::Stopped, true, true)));
    }

    #[test]
    fn a_stale_code_or_a_requested_sign_in_starts_a_fresh_sign_in() {
        assert!(needs_sign_in(&account(
            RecorderState::SignInRequested,
            true,
            true
        )));
        assert!(needs_sign_in(&account(
            RecorderState::AwaitingApproval,
            false,
            true
        )));
        assert!(needs_sign_in(&account(
            RecorderState::Connecting,
            false,
            true
        )));
        assert!(!needs_sign_in(&account(RecorderState::Ready, true, true)));
        assert!(!needs_sign_in(&account(
            RecorderState::Reconnecting,
            true,
            true
        )));
    }
}
