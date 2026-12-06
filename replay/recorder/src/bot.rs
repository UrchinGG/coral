use std::future::Future;
use std::time::Duration;

use replay_protocol::{Clientbound, Reader, decode, plain_text};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{sleep, timeout};

use crate::Error;
use crate::auth::{Http, Identity};
use crate::client::Client;
use crate::connection::{Endpoint, Proxy, connect};
use crate::failure::{Failure, FailureCode};
use crate::flow::Segment;
use crate::recorder::{Control, Recording, record};

const LIMBO_COMMAND: &str = "/limbo";
const LIMBO_ARRIVAL: &str = "spawned in limbo";
const LIMBO_TIMEOUT: Duration = Duration::from_secs(10);
const RECONNECT_DELAYS: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
    Duration::from_secs(300),
];
const IN_USE_DELAY: Duration = Duration::from_secs(300);

pub struct Bot {
    pub endpoint: Endpoint,
    pub proxy: Option<Proxy>,
    pub http: Http,
}

pub struct Job {
    pub segment: Segment,
    pub control: Control,
    pub done: oneshot::Sender<Recording>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotState {
    Connecting,
    Ready,
    Busy,
    Reconnecting(String),
    Stopped(String),
}

enum Ended {
    OwnerLeft,
    Lost(Failure),
}

impl Bot {
    pub async fn run<S, F>(
        self,
        mut identify: S,
        mut jobs: mpsc::Receiver<Job>,
        state: watch::Sender<BotState>,
    ) where
        S: FnMut() -> F,
        F: Future<Output = Result<Identity, Error>>,
    {
        let mut failures = 0;
        loop {
            state.send_replace(BotState::Connecting);
            let lost = match self.open(&mut identify).await {
                Ok(mut client) => {
                    match serve(&mut client, &mut jobs, &state, &mut failures).await {
                        Ended::OwnerLeft => return,
                        Ended::Lost(failure) => failure,
                    }
                }
                Err(error) => error.into(),
            };
            let wait = match lost.code {
                FailureCode::AccountBanned | FailureCode::SignInNeeded => {
                    state.send_replace(BotState::Stopped(lost.message));
                    return;
                }
                FailureCode::AccountInUse => IN_USE_DELAY,
                _ => RECONNECT_DELAYS[failures.min(RECONNECT_DELAYS.len() - 1)],
            };
            failures += 1;
            state.send_replace(BotState::Reconnecting(lost.message));
            sleep(wait).await;
        }
    }

    async fn open<S, F>(&self, identify: &mut S) -> Result<Client, Error>
    where
        S: FnMut() -> F,
        F: Future<Output = Result<Identity, Error>>,
    {
        let identity = identify().await?;
        let (reader, writer) =
            connect(&self.endpoint, self.proxy.as_ref(), &identity, &self.http).await?;
        let mut client = Client::start(reader, writer);
        client.wait_for_spawn().await?;
        park(&mut client).await?;
        Ok(client)
    }
}

async fn serve(
    client: &mut Client,
    jobs: &mut mpsc::Receiver<Job>,
    state: &watch::Sender<BotState>,
    failures: &mut usize,
) -> Ended {
    loop {
        state.send_replace(BotState::Ready);
        let job = loop {
            tokio::select! {
                job = jobs.recv() => match job {
                    Some(job) => break job,
                    None => return Ended::OwnerLeft,
                },
                packet = client.next_packet() => if let Err(error) = packet {
                    return Ended::Lost(error.into());
                },
            }
        };
        state.send_replace(BotState::Busy);
        let recording = record(client, job.segment, job.control).await;
        let lost = recording.failure.clone().filter(Failure::ends_connection);
        let _ = job.done.send(recording);
        if let Some(failure) = lost {
            return Ended::Lost(failure);
        }
        *failures = 0;
        if let Err(error) = park(client).await {
            return Ended::Lost(error.into());
        }
    }
}

async fn park(client: &mut Client) -> Result<(), Error> {
    client.chat(LIMBO_COMMAND);
    let arrival = async {
        while !is_limbo_arrival(&client.next_packet().await?) {}
        Ok(())
    };
    timeout(LIMBO_TIMEOUT, arrival).await.unwrap_or(Ok(()))
}

fn is_limbo_arrival(packet: &[u8]) -> bool {
    let mut body = Reader::new(packet);
    let decoded = body.varint().and_then(|id| decode(id, body.rest()));
    matches!(
        decoded,
        Some(Clientbound::Chat { json, .. })
            if plain_text(&json).to_lowercase().contains(LIMBO_ARRIVAL)
    )
}
