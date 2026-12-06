use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use database::ReplayRecording;
use replay_recorder::schedule::{
    Covered, Gap, HANDOVER_MS, MIN_JOIN_MS, Stretch, chain, choose_split, uncovered,
};
use replay_recorder::{Control, Recording, Remote, Segment, TimedPacket};
use uuid::Uuid;

const FREE_FOR: Duration = Duration::from_secs(12);

#[derive(Default)]
pub struct Splitting {
    replays: Mutex<HashMap<Uuid, Shared>>,
    free: Mutex<HashMap<i64, Free>>,
}

pub struct Assignment {
    pub replay_id: Uuid,
    pub stretch: u32,
    pub segment: Segment,
    pub control: Control,
}

pub enum Progress {
    Recording,
    Missing(Gap),
    Complete,
}

pub struct Recorded {
    pub replay_id: Uuid,
    pub duration_ms: u32,
    pub spans_ms: Vec<i32>,
}

pub struct Pieces {
    pub in_order: Vec<Vec<TimedPacket>>,
    pub duration_ms: u32,
}

struct Free {
    rank: String,
    seen: Instant,
}

struct Shared {
    recording: ReplayRecording,
    duration_ms: Option<u32>,
    stretches_started: u32,
    stretches: Vec<Running>,
    pieces: Vec<Piece>,
    failed_accounts: Vec<i64>,
}

struct Running {
    id: u32,
    account_id: i64,
    from_ms: u32,
    to_ms: Option<u32>,
    stops_at_ms: Option<u32>,
    relieves: Option<u32>,
    remote: Remote,
}

struct Piece {
    covered: Covered,
    packets: Vec<TimedPacket>,
}

impl Splitting {
    pub fn open(&self, recording: &ReplayRecording, account_id: i64) -> Assignment {
        let mut shared = Shared {
            recording: recording.clone(),
            duration_ms: None,
            stretches_started: 0,
            stretches: Vec::new(),
            pieces: Vec::new(),
            failed_accounts: Vec::new(),
        };
        let whole = Gap {
            from_ms: 0,
            to_ms: None,
        };
        let assignment = shared.start(account_id, whole, None);
        self.replays().insert(recording.replay_id, shared);
        assignment
    }

    pub fn fill(&self, replay_id: Uuid, account_id: i64, gap: Gap) -> Option<Assignment> {
        let mut replays = self.replays();
        Some(
            replays
                .get_mut(&replay_id)?
                .start(account_id, gap, gap.to_ms),
        )
    }

    pub fn help(&self, account_id: i64, rank: &str) -> Option<Assignment> {
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        free.retain(|_, bot| bot.seen.elapsed() < FREE_FOR);
        let seen = Instant::now();
        free.insert(
            account_id,
            Free {
                rank: rank.to_owned(),
                seen,
            },
        );
        let mut replays = self.replays();
        let (shared, split, _) = replays
            .values_mut()
            .filter(|shared| shared.accepts(account_id, rank))
            .filter_map(|shared| {
                let duration_ms = shared.known_duration()?;
                let stretches = shared.planned();
                let able = |bot: &&Free| shared.recording.may_be_opened_by(&bot.rank);
                let free_bots = free.values().filter(able).count() as u32;
                let split = choose_split(&stretches, duration_ms, free_bots)?;
                let remaining = stretches[split.stretch].remaining_ms(duration_ms);
                Some((shared, split, remaining))
            })
            .max_by_key(|(_, _, remaining)| *remaining)?;
        free.remove(&account_id);
        let relieved = &mut shared.stretches[split.stretch];
        relieved.to_ms = Some(split.at_ms);
        let (relieved, stops_at_ms) = (relieved.id, relieved.stops_at_ms);
        let back_half = Gap {
            from_ms: split.at_ms,
            to_ms: split.to_ms,
        };
        let assignment = shared.start(account_id, back_half, stops_at_ms);
        shared.relieve_instead(relieved, Some(assignment.stretch));
        if let Some(helper) = shared.stretches.last_mut() {
            helper.relieves = Some(relieved);
        }
        Some(assignment)
    }

    pub fn hand_over(&self) {
        for shared in self.replays().values_mut() {
            let playing: Vec<(usize, u32, u32)> = shared
                .stretches
                .iter()
                .enumerate()
                .filter_map(|(index, helper)| {
                    let corrected = (*helper.remote.coverage.borrow())?.corrected_clock_ms?;
                    Some((index, helper.relieves?, corrected))
                })
                .collect();
            for (index, relieved, corrected_ms) in playing {
                shared.stretches[index].relieves = None;
                shared.end_stretch(relieved, Some(corrected_ms + HANDOVER_MS));
            }
        }
    }

    pub fn finish(&self, replay_id: Uuid, stretch: u32, recording: Option<Recording>) {
        let mut replays = self.replays();
        let Some(shared) = replays.get_mut(&replay_id) else {
            return;
        };
        let Some(index) = shared
            .stretches
            .iter()
            .position(|running| running.id == stretch)
        else {
            return;
        };
        let finished = shared.stretches.remove(index);
        shared.relieve_instead(finished.id, finished.relieves);
        let never_relieved = shared
            .stretches
            .iter_mut()
            .find(|running| Some(running.id) == finished.relieves);
        if let Some(relieved) = never_relieved {
            relieved.to_ms = finished.to_ms;
        }
        let Some(recording) = recording else {
            shared.failed_accounts.push(finished.account_id);
            return;
        };
        if recording.failure.is_some() {
            shared.failed_accounts.push(finished.account_id);
        }
        let Some(coverage) = recording.coverage else {
            return;
        };
        shared.duration_ms.get_or_insert(coverage.duration_ms);
        let covered = Covered {
            start_ms: coverage.start_clock_ms,
            end_ms: coverage.end_clock_ms,
        };
        if covered.end_ms.saturating_sub(covered.start_ms) >= 2 * MIN_JOIN_MS {
            shared.pieces.push(Piece {
                covered,
                packets: recording.packets,
            });
        }
    }

    pub fn progress(&self, replay_id: Uuid) -> Progress {
        let replays = self.replays();
        let Some(shared) = replays.get(&replay_id) else {
            return Progress::Complete;
        };
        if !shared.stretches.is_empty() {
            return Progress::Recording;
        }
        let whole = Gap {
            from_ms: 0,
            to_ms: None,
        };
        let Some(duration_ms) = shared.duration_ms else {
            return Progress::Missing(whole);
        };
        let covered: Vec<Covered> = shared.pieces.iter().map(|piece| piece.covered).collect();
        match uncovered(&covered, duration_ms).first() {
            Some(gap) => Progress::Missing(*gap),
            None => Progress::Complete,
        }
    }

    pub fn recorded(&self) -> Vec<Recorded> {
        let replays = self.replays();
        let recorded = |shared: &Shared| {
            Some(Recorded {
                replay_id: shared.recording.replay_id,
                duration_ms: shared.known_duration()?,
                spans_ms: shared.spans_ms(),
            })
        };
        replays.values().filter_map(recorded).collect()
    }

    pub fn close(&self, replay_id: Uuid) -> Option<Pieces> {
        let shared = self.replays().remove(&replay_id)?;
        let covered: Vec<Covered> = shared.pieces.iter().map(|piece| piece.covered).collect();
        let mut pieces: Vec<Option<Piece>> = shared.pieces.into_iter().map(Some).collect();
        let in_order = chain(&covered)
            .into_iter()
            .filter_map(|index| Some(pieces[index].take()?.packets))
            .collect();
        Some(Pieces {
            in_order,
            duration_ms: shared.duration_ms?,
        })
    }

    fn replays(&self) -> MutexGuard<'_, HashMap<Uuid, Shared>> {
        self.replays.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Shared {
    fn start(&mut self, account_id: i64, gap: Gap, stops_at_ms: Option<u32>) -> Assignment {
        let (control, remote) = Control::remote();
        self.stretches_started += 1;
        self.stretches.push(Running {
            id: self.stretches_started,
            account_id,
            from_ms: gap.from_ms,
            to_ms: gap.to_ms,
            stops_at_ms,
            relieves: None,
            remote,
        });
        Assignment {
            replay_id: self.recording.replay_id,
            stretch: self.stretches_started,
            segment: Segment {
                replay_id: self.recording.replay_id.to_string(),
                start_ms: gap.from_ms,
                end_ms: stops_at_ms,
            },
            control,
        }
    }

    fn end_stretch(&mut self, id: u32, to_ms: Option<u32>) {
        let Some(stretch) = self.stretches.iter_mut().find(|running| running.id == id) else {
            return;
        };
        (stretch.to_ms, stretch.stops_at_ms) = (to_ms, to_ms);
        stretch.remote.end_ms.send_replace(to_ms);
    }

    fn relieve_instead(&mut self, was: u32, now: Option<u32>) {
        let waiting = |running: &&mut Running| running.relieves == Some(was);
        for helper in self.stretches.iter_mut().filter(waiting) {
            helper.relieves = now;
        }
    }

    fn accepts(&self, account_id: i64, rank: &str) -> bool {
        !self.failed_accounts.contains(&account_id) && self.recording.may_be_opened_by(rank)
    }

    fn known_duration(&self) -> Option<u32> {
        let playing =
            |running: &Running| Some(running.remote.coverage.borrow().as_ref()?.duration_ms);
        self.duration_ms
            .or_else(|| self.stretches.iter().find_map(playing))
    }

    fn spans_ms(&self) -> Vec<i32> {
        let finished = self.pieces.iter().map(|piece| piece.covered);
        let playing = self.stretches.iter().filter_map(|running| {
            let coverage = (*running.remote.coverage.borrow())?;
            Some(Covered {
                start_ms: coverage.start_clock_ms,
                end_ms: coverage.end_clock_ms,
            })
        });
        finished
            .chain(playing)
            .flat_map(|span| [span.start_ms as i32, span.end_ms as i32])
            .collect()
    }

    fn planned(&self) -> Vec<Stretch> {
        let planned = |running: &Running| Stretch {
            from_ms: running.from_ms,
            to_ms: running.to_ms,
            position_ms: running
                .remote
                .coverage
                .borrow()
                .as_ref()
                .map(|coverage| coverage.end_clock_ms),
        };
        self.stretches.iter().map(planned).collect()
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use replay_recorder::Coverage;

    use super::*;

    const TEN_MINUTES: u32 = 600_000;
    const OWNER: i64 = 1;
    const HELPER: i64 = 2;

    fn queued(played_hours_ago: i64) -> ReplayRecording {
        ReplayRecording {
            replay_id: Uuid::new_v4(),
            requested_by: 0,
            public: true,
            share_key: String::new(),
            state: "recording".to_owned(),
            state_detail: String::new(),
            account_id: Some(OWNER),
            attempts: 1,
            needs_rank_above: None,
            duration_ms: None,
            size_bytes: None,
            played_before: Utc::now() - chrono::Duration::hours(played_hours_ago),
            recorded_ms: Vec::new(),
            queued_at: Utc::now(),
            started_at: None,
            finished_at: None,
        }
    }

    fn recorded(start_clock_ms: u32, end_clock_ms: u32) -> Option<Recording> {
        let packet = |time_ms| TimedPacket {
            time_ms,
            data: vec![start_clock_ms as u8],
        };
        Some(Recording {
            packets: vec![packet(0)],
            coverage: Some(Coverage {
                start_clock_ms,
                end_clock_ms,
                duration_ms: TEN_MINUTES,
                corrected_clock_ms: Some(start_clock_ms),
            }),
            failure: None,
        })
    }

    #[test]
    fn a_helper_takes_the_back_half_and_the_pieces_come_back_in_order() {
        let splitting = Splitting::default();
        let replay = queued(1);
        let whole = splitting.open(&replay, OWNER);
        assert!(splitting.help(HELPER, "vip").is_none());

        let playing = Coverage {
            start_clock_ms: 0,
            end_clock_ms: 100_000,
            duration_ms: TEN_MINUTES,
            corrected_clock_ms: Some(0),
        };
        splitting
            .replays()
            .get_mut(&replay.replay_id)
            .unwrap()
            .stretches[0]
            .remote
            .coverage = tokio::sync::watch::channel(Some(playing)).1;
        let back_half = splitting.help(HELPER, "vip").unwrap();
        assert_eq!(back_half.segment.start_ms, 354_000);
        assert_eq!(back_half.segment.end_ms, None);
        let told_to_end = |stretch: usize| {
            let replays = splitting.replays();
            *replays[&replay.replay_id].stretches[stretch]
                .remote
                .end_ms
                .borrow()
        };
        splitting.hand_over();
        assert_eq!(told_to_end(0), None);

        let [shown] = &splitting.recorded()[..] else {
            panic!("expected one replay in progress");
        };
        assert_eq!(shown.duration_ms, TEN_MINUTES);
        assert_eq!(shown.spans_ms, [0, 100_000]);

        let mut landed = Coverage {
            start_clock_ms: 355_000,
            end_clock_ms: 356_000,
            duration_ms: TEN_MINUTES,
            corrected_clock_ms: None,
        };
        let show = |coverage: Coverage| {
            splitting
                .replays()
                .get_mut(&replay.replay_id)
                .unwrap()
                .stretches[1]
                .remote
                .coverage = tokio::sync::watch::channel(Some(coverage)).1;
        };
        show(landed);
        splitting.hand_over();
        assert_eq!(told_to_end(0), None);
        landed.corrected_clock_ms = Some(358_000);
        show(landed);
        splitting.hand_over();
        assert_eq!(told_to_end(0), Some(363_000));

        splitting.finish(
            replay.replay_id,
            back_half.stretch,
            recorded(355_000, 599_500),
        );
        assert!(matches!(
            splitting.progress(replay.replay_id),
            Progress::Recording
        ));
        splitting.finish(replay.replay_id, whole.stretch, recorded(0, 363_000));
        assert!(matches!(
            splitting.progress(replay.replay_id),
            Progress::Complete
        ));

        let pieces = splitting.close(replay.replay_id).unwrap();
        let first_bytes: Vec<u8> = pieces
            .in_order
            .iter()
            .map(|piece| piece[0].data[0])
            .collect();
        assert_eq!(first_bytes, [0, 355_000u32 as u8]);
        assert_eq!(pieces.duration_ms, TEN_MINUTES);
    }

    #[test]
    fn a_bot_joining_between_two_others_waits_for_its_own_hand_over() {
        let splitting = Splitting::default();
        let replay = queued(1);
        splitting.open(&replay, OWNER);
        let show = |stretch: usize, end_clock_ms: u32, corrected_clock_ms: Option<u32>| {
            let coverage = Coverage {
                start_clock_ms: end_clock_ms,
                end_clock_ms,
                duration_ms: TEN_MINUTES,
                corrected_clock_ms,
            };
            splitting
                .replays()
                .get_mut(&replay.replay_id)
                .unwrap()
                .stretches[stretch]
                .remote
                .coverage = tokio::sync::watch::channel(Some(coverage)).1;
        };
        let told_to_end = |stretch: usize| {
            let replays = splitting.replays();
            *replays[&replay.replay_id].stretches[stretch]
                .remote
                .end_ms
                .borrow()
        };
        show(0, 100_000, Some(0));
        let last = splitting.help(HELPER, "vip").unwrap();
        let middle = splitting.help(3, "vip").unwrap();
        assert_eq!(
            (last.segment.start_ms, middle.segment.start_ms),
            (354_000, 231_000)
        );
        assert_eq!(middle.segment.end_ms, None);

        show(1, 357_000, Some(357_000));
        splitting.hand_over();
        assert_eq!((told_to_end(0), told_to_end(2)), (None, Some(362_000)));
        show(2, 234_000, Some(234_000));
        splitting.hand_over();
        assert_eq!(told_to_end(0), Some(239_000));
    }

    #[test]
    fn a_lost_stretch_leaves_a_gap_and_its_bot_is_not_asked_again() {
        let splitting = Splitting::default();
        let replay = queued(30);
        let whole = splitting.open(&replay, OWNER);
        splitting.finish(replay.replay_id, whole.stretch, recorded(0, 200_000));
        let Progress::Missing(gap) = splitting.progress(replay.replay_id) else {
            panic!("expected a gap");
        };
        assert_eq!((gap.from_ms, gap.to_ms), (194_000, None));

        let helping = splitting.help(HELPER, "vip_plus");
        assert!(helping.is_none());
        let filling = splitting.fill(replay.replay_id, HELPER, gap).unwrap();
        splitting.finish(replay.replay_id, filling.stretch, None);
        let shared = splitting.replays();
        let shared = &shared[&replay.replay_id];
        assert!(!shared.accepts(HELPER, "mvp_plus_plus"));
        assert!(shared.accepts(3, "vip_plus"));
        assert!(!shared.accepts(3, "vip"));
    }
}
