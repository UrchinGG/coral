use std::collections::HashMap;
use std::error::Error as StdError;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use database::{
    Database, PoolSettings, RecorderAccount, RecorderRepository, RecorderState, ReplayLibrary,
    ReplayRecording, ReplayRecordingRepository, ReplaySummary,
};
use replay_recorder::{
    Bot, BotState, Coverage, Endpoint, Error, Failure as RecordingFailure, FailureCode,
    FailureKind, Http, HypixelRank, Identity, Job, MIN_NETWORK_LEVEL, Profile, Proxy, Recording,
    await_approval, merge, request_device_code, sign_in, write_mcpr,
};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use uuid::Uuid;

use crate::splitting::{Assignment, INCOMPLETE, Progress, Splitting, UNCLAIMED_FOR};
use crate::summary::summarize;
use crate::vault::Vault;

const POOL: PoolSettings = PoolSettings {
    max_connections: 5,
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
const RECORDINGS_DIRECTORY: &str = "RECORDINGS_DIR";
const DEFAULT_RECORDINGS_DIRECTORY: &str = "/recordings";
const RECORDING_EXTENSION: &str = "mcpr";
const SWEEP_EVERY_TICKS: u32 = 15;
const REVIEW_WINDOW_DAYS: i32 = 3;
const WAITING_PER_SUBMITTER: i64 = 5;
const ABANDONED_AFTER_HOURS: i32 = 3;
const WORK_CHANNEL: &str = "recorder_work";
const LISTEN_AGAIN: Duration = Duration::from_secs(5);
const LIST_AGAIN: Duration = Duration::from_secs(30);
const DAILY_WINDOW_HOURS: i32 = 24;
const DAILY_RECORDINGS: i64 = 60;
const DAILY_CAP_RECHECK: Duration = Duration::from_secs(600);
const RETRY_DELAYS_SECONDS: [f64; 3] = [5.0, 20.0, 60.0];
const UNRANKED: &str = "none";
const WAITING_FOR_EXIT: &str = "Waiting for a free exit. Ask the owner to add one.";

pub type Failure = Box<dyn StdError + Send + Sync>;
type Outcome<T> = Result<T, Failure>;

struct Service {
    database: Database,
    vault: Vault,
    api: CoralApi,
    server: String,
    recordings: PathBuf,
    splitting: Splitting,
}

struct CoralApi {
    agent: ureq::Agent,
    url: String,
    key: String,
}

struct LeavesOnDrop<'a> {
    splitting: &'a Splitting,
    account_id: i64,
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
    service.queue().requeue_all_recording().await?;
    tokio::spawn(service.clone().summarize_older_recordings());
    tokio::spawn(service.clone().watch_for_work());
    let mut ticks = 0u32;
    loop {
        ticker.tick().await;
        if ticks.is_multiple_of(SWEEP_EVERY_TICKS)
            && let Err(error) = service.sweep().await
        {
            eprintln!("could not sweep the recording queue: {error}");
        }
        ticks = ticks.wrapping_add(1);
        if let Err(error) = service.publish_progress().await {
            eprintln!("could not publish recording progress: {error}");
        }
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
            recordings: std::env::var(RECORDINGS_DIRECTORY)
                .unwrap_or_else(|_| DEFAULT_RECORDINGS_DIRECTORY.to_owned())
                .into(),
            splitting: Splitting::default(),
        })
    }

    fn queue(&self) -> ReplayRecordingRepository<'_> {
        ReplayRecordingRepository::new(self.database.pool())
    }

    fn library(&self) -> ReplayLibrary<'_> {
        ReplayLibrary::new(self.database.pool())
    }

    async fn watch_for_work(self: Arc<Self>) {
        loop {
            if let Err(error) = self.wake_on_work().await {
                eprintln!("could not listen for recording work: {error}");
            }
            sleep(LISTEN_AGAIN).await;
        }
    }

    async fn wake_on_work(&self) -> Outcome<()> {
        let mut listener = self.database.listen(WORK_CHANNEL).await?;
        loop {
            let queue = self.queue();
            queue
                .enqueue_from_reviews(REVIEW_WINDOW_DAYS, WAITING_PER_SUBMITTER)
                .await?;
            self.splitting.changed.notify_waiters();
            let retry_due = queue
                .seconds_until_next_retry()
                .await?
                .map(Duration::from_secs_f64);
            tokio::select! {
                notified = listener.try_recv() => { notified?; }
                _ = sleep(retry_due.unwrap_or_default()), if retry_due.is_some() => {}
            }
        }
    }

    async fn sweep(&self) -> Outcome<()> {
        let queue = self.queue();
        queue
            .enqueue_from_reviews(REVIEW_WINDOW_DAYS, WAITING_PER_SUBMITTER)
            .await?;
        queue.requeue_abandoned(ABANDONED_AFTER_HOURS).await?;
        Ok(())
    }

    /// Retries until the list can be read, as coral-api may not have added the summary columns yet.
    async fn summarize_older_recordings(self: Arc<Self>) {
        let replays = loop {
            match self.library().unsummarized().await {
                Ok(replays) => break replays,
                Err(error) => eprintln!("could not list the recordings to summarize: {error}"),
            }
            sleep(LIST_AGAIN).await;
        };
        for replay_id in replays {
            self.summarize(replay_id).await;
        }
    }

    async fn summarize(&self, replay_id: Uuid) {
        if let Err(error) = self.read_and_store_summary(replay_id).await {
            eprintln!("could not summarize replay {replay_id}: {error}");
        }
    }

    async fn read_and_store_summary(&self, replay_id: Uuid) -> Outcome<()> {
        let path = self
            .recordings
            .join(format!("{replay_id}.{RECORDING_EXTENSION}"));
        let summary = tokio::task::spawn_blocking(move || -> Outcome<ReplaySummary> {
            let bytes = std::fs::read(path)?;
            Ok(summarize(&replay_file::Recording::open(&bytes)?))
        })
        .await??;
        self.library().store_summary(replay_id, &summary).await?;
        Ok(())
    }

    async fn publish_progress(&self) -> Outcome<()> {
        for recorded in self.splitting.recorded() {
            self.queue()
                .set_progress(
                    recorded.replay_id,
                    recorded.duration_ms as i32,
                    &recorded.spans_ms,
                    recorded.remaining_ms as i32,
                )
                .await?;
        }
        Ok(())
    }

    fn accounts(&self) -> RecorderRepository<'_> {
        RecorderRepository::new(self.database.pool())
    }

    async fn run_account(self: &Arc<Self>, account: &RecorderAccount) -> Outcome<()> {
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

    async fn run_bot(self: &Arc<Self>, id: i64, proxy: Proxy, http: Http) -> Outcome<()> {
        let bot = Bot {
            endpoint: Endpoint {
                host: self.server.clone(),
                port: MINECRAFT_PORT,
            },
            proxy: Some(proxy),
            http: http.clone(),
        };
        let (job_sender, jobs) = mpsc::channel(1);
        let (state, mut states) = watch::channel(BotState::Connecting);
        let dispatching = self.dispatch(id, job_sender, states.clone());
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
            dispatched = dispatching => dispatched,
        };
        finished?;
        let last = states.borrow().clone();
        self.report(id, &last).await
    }

    async fn dispatch(
        self: &Arc<Self>,
        id: i64,
        jobs: mpsc::Sender<Job>,
        mut states: watch::Receiver<BotState>,
    ) -> Outcome<()> {
        let _leaves = LeavesOnDrop {
            splitting: &self.splitting,
            account_id: id,
        };
        loop {
            if states
                .wait_for(|state| *state == BotState::Ready)
                .await
                .is_err()
            {
                return std::future::pending().await;
            }
            let changed = self.splitting.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let queue = self.queue();
            if queue.started_recently(id, DAILY_WINDOW_HOURS).await? >= DAILY_RECORDINGS {
                self.splitting.leave(id);
                sleep(DAILY_CAP_RECHECK).await;
                continue;
            }
            let rank = self
                .accounts()
                .account(id)
                .await?
                .and_then(|account| account.hypixel_rank)
                .unwrap_or_else(|| UNRANKED.to_owned());
            let assignment = match queue.claim(id, &rank).await? {
                Some(claimed) => {
                    let whole = self.splitting.open(&claimed, id);
                    tokio::spawn(self.clone().coordinate(claimed, rank));
                    whole
                }
                None => match self.splitting.help(id, &rank) {
                    Some(assignment) => assignment,
                    None => {
                        tokio::select! {
                            _ = changed => {}
                            _ = states.wait_for(|state| *state != BotState::Ready) => {
                                self.splitting.leave(id);
                            }
                        }
                        continue;
                    }
                },
            };
            if self.record_stretch(&jobs, assignment).await.is_none() {
                return std::future::pending().await;
            }
        }
    }

    async fn record_stretch(
        &self,
        jobs: &mpsc::Sender<Job>,
        assignment: Assignment,
    ) -> Option<Option<RecordingFailure>> {
        let Assignment {
            replay_id,
            claimed_at,
            stretch,
            segment,
            control,
            mut coverage,
        } = assignment;
        let (done, mut finished) = oneshot::channel();
        let job = Job {
            segment,
            control,
            done,
        };
        let sent = jobs.send(job).await.is_ok();
        let mut reached = (false, false);
        let recording = loop {
            tokio::select! {
                recording = &mut finished => break recording.ok().filter(|_| sent),
                Ok(()) = coverage.changed() => {
                    let playing = *coverage.borrow_and_update();
                    let corrected = playing.and_then(|playing| playing.corrected_clock_ms);
                    let now = (playing.is_some(), corrected.is_some());
                    if std::mem::replace(&mut reached, now) != now {
                        self.splitting.hand_over();
                    }
                }
            }
        };
        let failure = recording
            .as_ref()
            .map(|recording| recording.failure.clone());
        self.splitting
            .finish(replay_id, claimed_at, stretch, recording);
        self.splitting.hand_over();
        failure
    }

    async fn coordinate(self: Arc<Self>, claimed: ReplayRecording, rank: String) {
        let replay_id = claimed.replay_id;
        if let Err(error) = self.finish_shared(&claimed, &rank).await {
            eprintln!("could not finish replay {replay_id}: {error}");
        }
        self.splitting.close(&claimed);
    }

    async fn finish_shared(&self, claimed: &ReplayRecording, rank: &str) -> Outcome<()> {
        let replay_id = claimed.replay_id;
        let failure = loop {
            let changed = self.splitting.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            match self.splitting.progress(claimed) {
                Progress::Recording => drop(timeout(UNCLAIMED_FOR, changed).await),
                Progress::Complete => break None,
                Progress::Failed(failure) => break Some(failure),
            }
        };
        let pieces = self.splitting.close(claimed).filter(|_| failure.is_none());
        let Some(pieces) = pieces else {
            let failure = failure.unwrap_or_else(|| {
                RecordingFailure::new(FailureCode::RecordingTimeout, INCOMPLETE)
            });
            let failed = Recording {
                packets: Vec::new(),
                coverage: None,
                failure: Some(failure),
            };
            return self.settle(claimed, rank, failed).await;
        };
        let duration_ms = pieces.duration_ms;
        let merged = tokio::task::spawn_blocking(move || merge(pieces.in_order)).await??;
        for seam in &merged.seams {
            eprintln!(
                "replay {replay_id}: joined at {} ms, offset {} ms, {} samples, mean distance {:?}",
                seam.at_ms, seam.offset_ms, seam.samples, seam.position_error
            );
        }
        let recorded = Recording {
            packets: merged.packets,
            coverage: Some(Coverage {
                start_clock_ms: 0,
                end_clock_ms: duration_ms,
                duration_ms,
                corrected_clock_ms: Some(0),
            }),
            failure: None,
        };
        self.settle(claimed, rank, recorded).await
    }

    async fn settle(
        &self,
        claimed: &ReplayRecording,
        rank: &str,
        recording: Recording,
    ) -> Outcome<()> {
        let queue = self.queue();
        let (replay_id, claimed_at) = (claimed.replay_id, claimed.started_at);
        let Some(failure) = recording.failure else {
            let duration_ms = recording
                .coverage
                .map_or(0, |coverage| coverage.duration_ms);
            // The file is shared by every claim of this replay, so an earlier claim must not
            // overwrite what a later one already finished.
            let current = queue.get(replay_id).await?;
            if current.is_none_or(|row| row.started_at != claimed_at) {
                return Ok(());
            }
            let size_bytes = self.store(replay_id, recording).await?;
            let marked = queue
                .mark_ready(replay_id, claimed_at, duration_ms as i32, size_bytes as i64)
                .await?;
            if marked {
                self.summarize(replay_id).await;
            }
            return Ok(());
        };
        let top_rank = rank == HypixelRank::MvpPlusPlus.as_str();
        let retry = RETRY_DELAYS_SECONDS.get(claimed.attempts as usize - 1);
        match (failure.kind(), retry) {
            (FailureKind::Rank, _) if !top_rank => {
                queue
                    .requeue(replay_id, claimed_at, &failure.message, 0.0, Some(rank))
                    .await?
            }
            (FailureKind::Account | FailureKind::Transient, Some(delay)) => {
                queue
                    .requeue(replay_id, claimed_at, &failure.message, *delay, None)
                    .await?
            }
            _ => {
                queue
                    .mark_failed(replay_id, claimed_at, &failure.message)
                    .await?
            }
        }
        Ok(())
    }

    async fn store(&self, replay_id: Uuid, recording: Recording) -> Outcome<u64> {
        let finished = self
            .recordings
            .join(format!("{replay_id}.{RECORDING_EXTENSION}"));
        let partial = finished.with_extension("partial");
        let server = self.server.clone();
        tokio::task::spawn_blocking(move || {
            write_mcpr(&partial, &recording.packets, &server)?;
            std::fs::rename(&partial, &finished)?;
            Ok(std::fs::metadata(&finished)?.len())
        })
        .await?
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

impl Drop for LeavesOnDrop<'_> {
    fn drop(&mut self) {
        self.splitting.leave(self.account_id);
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
