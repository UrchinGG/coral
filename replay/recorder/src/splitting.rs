use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use database::ReplayRecording;
use replay_recorder::schedule::{
    Covered, GAP_MARGIN_MS, Gap, HANDOVER_MS, MIN_JOIN_MS, Stretch, chain, choose_split, uncovered,
};
use replay_recorder::{
    Control, Coverage, Failure, FailureCode, Recording, Remote, Segment, TimedPacket,
};
use tokio::sync::{Notify, watch};
use uuid::Uuid;

pub const UNCLAIMED_FOR: Duration = Duration::from_secs(120);
const MAX_RETRIES: u32 = 3;
pub const INCOMPLETE: &str = "Parts of the replay could not be recorded.";
const BOT_STOPPED: &str = "The bot stopped before recording.";
const CLOCK_STEP_MS: u32 = 1_000;

#[derive(Default)]
pub struct Splitting {
    pub changed: Arc<Notify>,
    replays: Mutex<HashMap<Uuid, Shared>>,
    free_ranks: Mutex<HashMap<i64, String>>,
}

pub struct Assignment {
    pub replay_id: Uuid,
    pub claimed_at: Option<DateTime<Utc>>,
    pub stretch: u32,
    pub segment: Segment,
    pub control: Control,
    pub coverage: watch::Receiver<Option<Coverage>>,
}

pub enum Progress {
    Recording,
    Complete,
    Failed(Failure),
}

pub struct Recorded {
    pub replay_id: Uuid,
    pub duration_ms: u32,
    pub spans_ms: Vec<i32>,
    pub remaining_ms: u32,
}

pub struct Pieces {
    pub in_order: Vec<Vec<TimedPacket>>,
    pub duration_ms: u32,
}

struct Shared {
    recording: ReplayRecording,
    duration_ms: Option<u32>,
    stretches_started: u32,
    stretches: Vec<Running>,
    abandoned: Vec<Gap>,
    retries: u32,
    idle_since: Option<Instant>,
    failure: Option<Failure>,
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
            abandoned: Vec::new(),
            retries: 0,
            idle_since: None,
            failure: None,
            pieces: Vec::new(),
            failed_accounts: Vec::new(),
        };
        let whole = Gap {
            from_ms: 0,
            to_ms: None,
        };
        let assignment = shared.start(account_id, whole, None);
        self.leave(account_id);
        self.replays().insert(recording.replay_id, shared);
        assignment
    }

    pub fn leave(&self, account_id: i64) {
        self.free_ranks().remove(&account_id);
    }

    pub fn help(&self, account_id: i64, rank: &str) -> Option<Assignment> {
        let mut free = self.free_ranks();
        free.insert(account_id, rank.to_owned());
        let mut replays = self.replays();
        let abandoned = replays
            .values_mut()
            .filter(|shared| shared.accepts(account_id, rank))
            .find(|shared| !shared.abandoned.is_empty());
        if let Some(shared) = abandoned {
            free.remove(&account_id);
            let gap = shared.abandoned.remove(0);
            return Some(shared.start(account_id, gap, gap.to_ms));
        }
        let (shared, split, _) = replays
            .values_mut()
            .filter(|shared| shared.accepts(account_id, rank))
            .filter_map(|shared| {
                let duration_ms = shared.known_duration()?;
                let stretches = shared.planned();
                let able = |rank: &&String| shared.recording.may_be_opened_by(rank);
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
        self.changed.notify_waiters();
    }

    pub fn finish(
        &self,
        replay_id: Uuid,
        claimed_at: Option<DateTime<Utc>>,
        stretch: u32,
        recording: Option<Recording>,
    ) {
        let mut replays = self.replays();
        let Some(shared) = replays
            .get_mut(&replay_id)
            .filter(|shared| shared.recording.started_at == claimed_at)
        else {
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
        let failure = match &recording {
            Some(recording) => recording.failure.clone(),
            None => Some(Failure::new(FailureCode::ConnectionEnded, BOT_STOPPED)),
        };
        let coverage = recording.as_ref().and_then(|recording| recording.coverage);
        if let Some(failure) = failure {
            shared.failed_accounts.push(finished.account_id);
            let reached_ms = coverage.map(|coverage| coverage.end_clock_ms);
            shared.recover(&finished, reached_ms, failure);
        }
        let (Some(recording), Some(coverage)) = (recording, coverage) else {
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

    /// `finish`, `progress` and `close` treat a later claim's state as absent, so a bot or
    /// coordinator left over from an abandoned claim can't touch that claim's recording.
    pub fn progress(&self, claim: &ReplayRecording) -> Progress {
        let mut replays = self.replays();
        let Some(shared) = replays
            .get_mut(&claim.replay_id)
            .filter(|shared| shared.recording.started_at == claim.started_at)
        else {
            return Progress::Complete;
        };
        if let Some(failure) = &shared.failure {
            return Progress::Failed(failure.clone());
        }
        if !shared.stretches.is_empty() {
            shared.idle_since = None;
            return Progress::Recording;
        }
        let covered: Vec<Covered> = shared.pieces.iter().map(|piece| piece.covered).collect();
        let missing = shared
            .duration_ms
            .and_then(|duration_ms| uncovered(&covered, duration_ms).first().copied());
        let waited = shared.idle_since.get_or_insert_with(Instant::now).elapsed();
        match missing {
            None if shared.duration_ms.is_some() => Progress::Complete,
            Some(gap) if shared.abandoned.is_empty() && shared.retries < MAX_RETRIES => {
                shared.retries += 1;
                shared.abandoned.push(gap);
                self.changed.notify_waiters();
                Progress::Recording
            }
            _ if !shared.abandoned.is_empty() && waited < UNCLAIMED_FOR => Progress::Recording,
            _ => Progress::Failed(Failure::new(FailureCode::RecordingTimeout, INCOMPLETE)),
        }
    }

    pub fn recorded(&self) -> Vec<Recorded> {
        let replays = self.replays();
        let recorded = |shared: &Shared| {
            let duration_ms = shared.known_duration()?;
            Some(Recorded {
                replay_id: shared.recording.replay_id,
                duration_ms,
                spans_ms: shared.spans_ms(),
                remaining_ms: shared.remaining_ms(duration_ms),
            })
        };
        replays.values().filter_map(recorded).collect()
    }

    pub fn close(&self, claim: &ReplayRecording) -> Option<Pieces> {
        let shared = {
            let mut replays = self.replays();
            let current = replays.get(&claim.replay_id)?.recording.started_at == claim.started_at;
            current.then(|| replays.remove(&claim.replay_id))??
        };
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

    fn free_ranks(&self) -> MutexGuard<'_, HashMap<i64, String>> {
        self.free_ranks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn replays(&self) -> MutexGuard<'_, HashMap<Uuid, Shared>> {
        self.replays.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Shared {
    fn start(&mut self, account_id: i64, gap: Gap, stops_at_ms: Option<u32>) -> Assignment {
        let (control, remote) = Control::remote();
        let coverage = remote.coverage.clone();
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
            claimed_at: self.recording.started_at,
            stretch: self.stretches_started,
            segment: Segment {
                replay_id: self.recording.replay_id.to_string(),
                start_ms: gap.from_ms,
                end_ms: stops_at_ms,
            },
            control,
            coverage,
        }
    }

    fn recover(&mut self, finished: &Running, reached_ms: Option<u32>, failure: Failure) {
        let handed_on = finished.relieves.is_some();
        let Some(planned_end_ms) = finished.to_ms.or(self.known_duration()) else {
            self.failure.get_or_insert(failure);
            return;
        };
        let reached_ms = reached_ms.unwrap_or(finished.from_ms);
        if handed_on || reached_ms + CLOCK_STEP_MS >= planned_end_ms {
            return;
        }
        let rejoins_ms = finished.to_ms.map(|to_ms| to_ms + GAP_MARGIN_MS);
        self.abandoned.push(Gap {
            from_ms: reached_ms
                .saturating_sub(GAP_MARGIN_MS)
                .max(finished.from_ms),
            to_ms: finished.stops_at_ms.or(rejoins_ms),
        });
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
        self.failure.is_none()
            && !self.failed_accounts.contains(&account_id)
            && self.recording.may_be_opened_by(rank)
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

    fn remaining_ms(&self, duration_ms: u32) -> u32 {
        let remaining = |stretch: Stretch| stretch.remaining_ms(duration_ms);
        self.planned().into_iter().map(remaining).max().unwrap_or(0)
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
    const FIRST: i64 = 1;
    const HELPER: i64 = 2;

    fn queued(played_hours_ago: i64) -> ReplayRecording {
        ReplayRecording {
            replay_id: Uuid::new_v4(),
            requested_by: 0,
            public: true,
            share_key: String::new(),
            state: "recording".to_owned(),
            state_detail: String::new(),
            account_id: Some(FIRST),
            attempts: 1,
            needs_rank_above: None,
            duration_ms: None,
            size_bytes: None,
            played_before: Utc::now() - chrono::Duration::hours(played_hours_ago),
            recorded_ms: Vec::new(),
            ready_estimate: None,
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
        let whole = splitting.open(&replay, FIRST);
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
            replay.started_at,
            back_half.stretch,
            recorded(355_000, 599_500),
        );
        assert!(matches!(splitting.progress(&replay), Progress::Recording));
        splitting.finish(
            replay.replay_id,
            replay.started_at,
            whole.stretch,
            recorded(0, 363_000),
        );
        assert!(matches!(splitting.progress(&replay), Progress::Complete));

        let pieces = splitting.close(&replay).unwrap();
        let first_bytes: Vec<u8> = pieces
            .in_order
            .iter()
            .map(|piece| piece[0].data[0])
            .collect();
        assert_eq!(first_bytes, [0, 355_000u32 as u8]);
        assert_eq!(pieces.duration_ms, TEN_MINUTES);
    }

    fn playing(splitting: &Splitting, replay: &ReplayRecording, stretch: usize, clock_ms: u32) {
        let coverage = Coverage {
            start_clock_ms: clock_ms,
            end_clock_ms: clock_ms,
            duration_ms: TEN_MINUTES,
            corrected_clock_ms: Some(clock_ms),
        };
        splitting
            .replays()
            .get_mut(&replay.replay_id)
            .unwrap()
            .stretches[stretch]
            .remote
            .coverage = tokio::sync::watch::channel(Some(coverage)).1;
    }

    #[test]
    fn a_bot_that_took_a_replay_no_longer_counts_as_free() {
        let splitting = Splitting::default();
        let replay = queued(1);
        assert!(splitting.help(FIRST, "vip").is_none());
        splitting.open(&replay, FIRST);
        playing(&splitting, &replay, 0, 100_000);
        let split = splitting.help(HELPER, "vip").unwrap();
        assert_eq!(split.segment.start_ms, 354_000);
    }

    #[test]
    fn an_abandoned_claim_cannot_take_the_next_claims_pieces() {
        let splitting = Splitting::default();
        let abandoned = ReplayRecording {
            started_at: Some(Utc::now() - chrono::Duration::hours(1)),
            ..queued(1)
        };
        let current = ReplayRecording {
            started_at: Some(Utc::now()),
            ..abandoned.clone()
        };
        let stale = splitting.open(&abandoned, FIRST);
        splitting.open(&current, HELPER);
        splitting.finish(
            abandoned.replay_id,
            abandoned.started_at,
            stale.stretch,
            recorded(0, TEN_MINUTES),
        );
        assert!(matches!(splitting.progress(&abandoned), Progress::Complete));
        assert!(splitting.close(&abandoned).is_none());
        assert!(matches!(splitting.progress(&current), Progress::Recording));
    }

    #[test]
    fn a_replay_nobody_could_open_fails_with_the_first_bots_reason() {
        let splitting = Splitting::default();
        let replay = queued(1);
        let whole = splitting.open(&replay, FIRST);
        splitting.finish(replay.replay_id, replay.started_at, whole.stretch, None);
        let Progress::Failed(failure) = splitting.progress(&replay) else {
            panic!("expected a failure");
        };
        assert_eq!(failure.code, FailureCode::ConnectionEnded);
        assert!(splitting.help(HELPER, "vip").is_none());
    }

    #[test]
    fn a_failed_bots_remainder_goes_to_the_next_free_bot() {
        let splitting = Splitting::default();
        let replay = queued(1);
        splitting.open(&replay, FIRST);
        playing(&splitting, &replay, 0, 100_000);
        let last = splitting.help(HELPER, "vip").unwrap();
        playing(&splitting, &replay, 1, 357_000);
        splitting.hand_over();
        splitting.finish(replay.replay_id, replay.started_at, last.stretch, None);
        let rescue = splitting.help(3, "vip").unwrap();
        assert_eq!(
            (rescue.segment.start_ms, rescue.segment.end_ms),
            (354_000, None)
        );
        assert!(matches!(splitting.progress(&replay), Progress::Recording));
        assert!(splitting.help(HELPER, "vip").is_none());
    }

    #[test]
    fn a_bot_joining_between_two_others_waits_for_its_own_hand_over() {
        let splitting = Splitting::default();
        let replay = queued(1);
        splitting.open(&replay, FIRST);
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
        let whole = splitting.open(&replay, FIRST);
        splitting.finish(
            replay.replay_id,
            replay.started_at,
            whole.stretch,
            recorded(0, 200_000),
        );
        assert!(matches!(splitting.progress(&replay), Progress::Recording));
        let filling = splitting.help(HELPER, "vip_plus").unwrap();
        assert_eq!(
            (filling.segment.start_ms, filling.segment.end_ms),
            (194_000, None)
        );
        splitting.finish(replay.replay_id, replay.started_at, filling.stretch, None);
        let shared = splitting.replays();
        let shared = &shared[&replay.replay_id];
        assert!(!shared.accepts(HELPER, "mvp_plus_plus"));
        assert!(shared.accepts(3, "vip_plus"));
        assert!(!shared.accepts(3, "vip"));
    }
}
