use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio::time::sleep_until;

use crate::client::Client;
use crate::failure::Failure;
use crate::flow::{Action, Coverage, Flow, Segment};
use crate::steady::spread_stalls;

const PLAY_ITEM_SLOT: u8 = 4;
const NUDGE_INTERVAL: Duration = Duration::from_secs(20);

pub struct TimedPacket {
    pub time_ms: u32,
    pub data: Vec<u8>,
}

pub struct Recording {
    pub packets: Vec<TimedPacket>,
    pub coverage: Option<Coverage>,
    pub failure: Option<Failure>,
}

pub struct Control {
    end_ms: watch::Receiver<Option<u32>>,
    coverage: watch::Sender<Option<Coverage>>,
}

pub struct Remote {
    pub end_ms: watch::Sender<Option<u32>>,
    pub coverage: watch::Receiver<Option<Coverage>>,
}

enum Outcome {
    Finished,
    Failed(Failure),
}

impl Control {
    pub fn remote() -> (Control, Remote) {
        let (end_sender, end_ms) = watch::channel(None);
        let (coverage, coverage_receiver) = watch::channel(None);
        let remote = Remote {
            end_ms: end_sender,
            coverage: coverage_receiver,
        };
        (Control { end_ms, coverage }, remote)
    }

    pub fn unattended() -> Control {
        Control::remote().0
    }
}

pub async fn record(client: &mut Client, segment: Segment, control: Control) -> Recording {
    let started_at = Instant::now();
    let mut flow = Flow::new(segment, started_at);
    let mut packets = Vec::new();
    let mut nudge_at = started_at + NUDGE_INTERVAL;
    let outcome = loop {
        let wake = flow.next_wake().map_or(nudge_at, |wake| wake.min(nudge_at));
        let mut actions = tokio::select! {
            packet = client.next_packet() => match packet {
                Ok(data) => {
                    let actions = flow.on_packet(Instant::now(), &data);
                    packets.push(TimedPacket {
                        time_ms: started_at.elapsed().as_millis() as u32,
                        data,
                    });
                    actions
                }
                Err(error) => break Outcome::Failed(error.into()),
            },
            _ = sleep_until(wake.into()) => Vec::new(),
        };
        if let Some(end_ms) = *control.end_ms.borrow() {
            flow.shorten(end_ms);
        }
        let now = Instant::now();
        actions.extend(flow.on_time(now));
        control
            .coverage
            .send_if_modified(|seen| std::mem::replace(seen, flow.coverage()) != flow.coverage());
        if now >= nudge_at {
            client.nudge();
            nudge_at = now + NUDGE_INTERVAL;
        }
        if let Some(outcome) = perform(client, actions) {
            break outcome;
        }
    };
    spread_stalls(&mut packets);
    Recording {
        packets,
        coverage: flow.coverage(),
        failure: match outcome {
            Outcome::Finished => None,
            Outcome::Failed(failure) => Some(failure),
        },
    }
}

fn perform(client: &mut Client, actions: Vec<Action>) -> Option<Outcome> {
    for action in actions {
        match action {
            Action::Chat(message) => client.chat(&message),
            Action::SelectPlayItem => client.select_hotbar(PLAY_ITEM_SLOT),
            Action::UseItem => client.use_item(),
            Action::Finish => return Some(Outcome::Finished),
            Action::Fail(failure) => return Some(Outcome::Failed(failure)),
        }
    }
    None
}
