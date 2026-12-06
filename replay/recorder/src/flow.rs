use std::time::{Duration, Instant};

use replay_model::ActionBar;
use replay_protocol::{Clientbound, Reader, decode, plain_text};

use crate::failure::{Failure, FailureCode};

const LOBBY_SETTLE: Duration = Duration::from_millis(1500);
const REPLAY_RESEND: Duration = Duration::from_secs(15);
const REPLAY_OPEN_TIMEOUT: Duration = Duration::from_secs(35);
const START_TIMEOUT: Duration = Duration::from_secs(30);
const CLICK_CHECK: Duration = Duration::from_secs(5);
const USE_ITEM_DELAY: Duration = Duration::from_millis(150);
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(2);
const STALL: Duration = Duration::from_secs(20);
const WAITING_STALL: Duration = Duration::from_secs(45);
const JUMP_SETTLE: Duration = Duration::from_millis(300);
const JUMP_TIMEOUT: Duration = Duration::from_secs(10);
const END_GRACE: Duration = Duration::from_secs(2);
const FINISH_TAIL: Duration = Duration::from_millis(500);
const RECORDING_SLACK: Duration = Duration::from_secs(120);
const RECORDING_PACE: f64 = 1.5;
const MAX_START_CLICKS: u8 = 3;
const MAX_RESUMES: u8 = 5;
const MAX_JUMPS: u8 = 2;
const CORRECTION_QUIET: Duration = Duration::from_secs(1);
const CORRECTION_WINDOW: Duration = Duration::from_millis(500);
const CORRECTION_TELEPORTS: u32 = 30;
const CORRECTION_TIMEOUT: Duration = Duration::from_secs(8);
const JUMP_EARLY_MS: u32 = 1000;
const JUMP_LATE_MS: u32 = 3000;
const END_MARGIN_MS: u32 = 2000;
const ACTION_BAR: i8 = 2;
const PLAYING: &str = "Playing";
const PAUSED: &str = "Paused";
const WAITING: &str = "Waiting";
const FINISHED: &str = "Finished";
const ALREADY_VIEWING: &str = "already viewing that replay";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub replay_id: String,
    pub start_ms: u32,
    pub end_ms: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Coverage {
    pub start_clock_ms: u32,
    pub end_clock_ms: u32,
    pub duration_ms: u32,
    pub corrected_clock_ms: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Chat(String),
    SelectPlayItem,
    UseItem,
    Finish,
    Fail(Failure),
}

pub(crate) struct Flow {
    segment: Segment,
    command_sent: bool,
    in_replay: bool,
    viewer_ready: bool,
    play_state: Option<&'static str>,
    clock_ms: u32,
    clock_seen_at: Instant,
    playback: Option<Playback>,
    jump: Jump,
    start_clicks: u8,
    resumes: u8,
    last_resume_at: Option<Instant>,
    timers: Timers,
}

struct Playback {
    start_clock_ms: u32,
    duration_ms: u32,
    began_at: Instant,
    corrected_clock_ms: Option<u32>,
    teleports: (Instant, u32),
}

struct Jump {
    landed: bool,
    sent_at: Option<Instant>,
    attempts: u8,
}

#[derive(Default)]
struct Timers {
    open: Option<Instant>,
    resend: Option<Instant>,
    open_deadline: Option<Instant>,
    start_deadline: Option<Instant>,
    click_check: Option<Instant>,
    use_item: Option<Instant>,
    watchdog: Option<Instant>,
    end_grace: Option<Instant>,
    recording_deadline: Option<Instant>,
    correction_deadline: Option<Instant>,
    finish: Option<Instant>,
}

impl Flow {
    pub fn new(segment: Segment, now: Instant) -> Flow {
        let landed = segment.start_ms == 0;
        Flow {
            segment,
            command_sent: false,
            in_replay: false,
            viewer_ready: false,
            play_state: None,
            clock_ms: 0,
            clock_seen_at: now,
            playback: None,
            jump: Jump {
                landed,
                sent_at: None,
                attempts: 0,
            },
            start_clicks: 0,
            resumes: 0,
            last_resume_at: None,
            timers: Timers {
                open: Some(now + LOBBY_SETTLE),
                open_deadline: Some(now + REPLAY_OPEN_TIMEOUT),
                ..Timers::default()
            },
        }
    }

    pub fn on_packet(&mut self, now: Instant, packet: &[u8]) -> Vec<Action> {
        let mut actions = Vec::new();
        if self.timers.finish.is_some() {
            return actions;
        }
        let mut body = Reader::new(packet);
        let decoded = body.varint().and_then(|id| decode(id, body.rest()));
        match decoded {
            Some(Clientbound::Respawn { .. }) if self.command_sent => self.in_replay = true,
            Some(Clientbound::Chat {
                json,
                position: ACTION_BAR,
            }) => self.on_action_bar(now, &json, &mut actions),
            Some(Clientbound::Chat { json, .. }) => self.on_chat(&plain_text(&json), &mut actions),
            Some(Clientbound::EntityTeleport { .. }) => self.on_teleport(now),
            _ => {}
        }
        actions
    }

    pub fn on_time(&mut self, now: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        if let Some(finish) = self.timers.finish {
            if now >= finish {
                actions.push(Action::Finish);
            }
            return actions;
        }
        if due(&mut self.timers.use_item, now) {
            actions.push(Action::UseItem);
        }
        if due(&mut self.timers.open, now) {
            self.command_sent = true;
            self.timers.resend = Some(now + REPLAY_RESEND);
            actions.push(Action::Chat(self.replay_command()));
        }
        if due(&mut self.timers.resend, now) && !self.viewer_ready {
            actions.push(Action::Chat(self.replay_command()));
        }
        if due(&mut self.timers.open_deadline, now) {
            actions.push(fail(
                FailureCode::ReplayOpenTimeout,
                "Hypixel did not open the replay viewer in time.",
            ));
        }
        if due(&mut self.timers.start_deadline, now) {
            actions.push(playback_not_started());
        }
        if due(&mut self.timers.click_check, now) {
            self.check_started(now, &mut actions);
        }
        if due(&mut self.timers.end_grace, now) {
            self.request_finish(now);
        }
        if due(&mut self.timers.recording_deadline, now) {
            actions.push(fail(
                FailureCode::RecordingTimeout,
                "Replay recording took far longer than the replay itself.",
            ));
        }
        if due(&mut self.timers.correction_deadline, now) {
            self.corrected();
        }
        if due(&mut self.timers.watchdog, now) {
            self.timers.watchdog = Some(now + WATCHDOG_INTERVAL);
            self.check_playback(now, &mut actions);
        }
        actions
    }

    pub fn shorten(&mut self, end_ms: u32) {
        self.segment.end_ms = Some(end_ms);
    }

    pub fn next_wake(&self) -> Option<Instant> {
        self.timers.earliest()
    }

    pub fn coverage(&self) -> Option<Coverage> {
        self.playback.as_ref().map(|playback| Coverage {
            start_clock_ms: playback.start_clock_ms,
            end_clock_ms: self.clock_ms,
            duration_ms: playback.duration_ms,
            corrected_clock_ms: playback.corrected_clock_ms,
        })
    }

    fn replay_command(&self) -> String {
        format!("/replay {}", self.segment.replay_id.replace('_', " "))
    }

    fn on_chat(&mut self, line: &str, actions: &mut Vec<Action>) {
        if let Some(failure) = Failure::from_chat(line) {
            actions.push(Action::Fail(failure));
        } else if self.playback.is_none() && line.to_lowercase().contains(ALREADY_VIEWING) {
            self.in_replay = true;
            self.jump.landed = false;
        }
    }

    fn on_action_bar(&mut self, now: Instant, json: &str, actions: &mut Vec<Action>) {
        if !self.in_replay {
            return;
        }
        let Some(bar) = ActionBar::parse(json) else {
            return;
        };
        self.play_state = bar.state;
        if bar.current > self.clock_ms {
            self.clock_ms = bar.current;
            self.clock_seen_at = now;
        }
        if !self.viewer_ready && bar.state.is_some_and(|state| state != WAITING) {
            self.viewer_opened(now, actions);
        }
        match &self.playback {
            Some(playback) => self.check_end(now, &bar, playback.duration_ms),
            None if bar.state == Some(PLAYING) => self.try_begin(now, &bar, actions),
            None => {}
        }
    }

    fn viewer_opened(&mut self, now: Instant, actions: &mut Vec<Action>) {
        self.viewer_ready = true;
        self.timers.resend = None;
        self.timers.open_deadline = None;
        self.timers.start_deadline = Some(now + START_TIMEOUT);
        self.check_started(now, actions);
    }

    fn check_started(&mut self, now: Instant, actions: &mut Vec<Action>) {
        if self.playback.is_some() {
            return;
        }
        if self.play_state == Some(PAUSED) {
            if self.start_clicks >= MAX_START_CLICKS {
                actions.push(playback_not_started());
                return;
            }
            self.start_clicks += 1;
            self.click_play(now, actions);
        }
        self.timers.click_check = Some(now + CLICK_CHECK);
    }

    fn click_play(&mut self, now: Instant, actions: &mut Vec<Action>) {
        actions.push(Action::SelectPlayItem);
        self.timers.use_item = Some(now + USE_ITEM_DELAY);
    }

    fn try_begin(&mut self, now: Instant, bar: &ActionBar, actions: &mut Vec<Action>) {
        if !self.jump.landed {
            self.check_jump(now, bar.current, actions);
        }
        if self.jump.landed {
            self.begin(now, bar);
        }
    }

    fn check_jump(&mut self, now: Instant, current: u32, actions: &mut Vec<Action>) {
        let Some(sent_at) = self.jump.sent_at else {
            self.send_jump(now, actions);
            return;
        };
        let since = now.duration_since(sent_at);
        let start = self.segment.start_ms;
        let landing = start.saturating_sub(JUMP_EARLY_MS)..=start.saturating_add(JUMP_LATE_MS);
        if since >= JUMP_SETTLE && landing.contains(&current) {
            self.jump.landed = true;
            self.clock_ms = current;
            self.clock_seen_at = now;
        } else if since > JUMP_TIMEOUT && self.jump.attempts >= MAX_JUMPS {
            actions.push(fail(
                FailureCode::GotoFailed,
                format!("The replay did not jump to {}.", minutes_seconds(start)),
            ));
        } else if since > JUMP_TIMEOUT {
            self.send_jump(now, actions);
        }
    }

    fn send_jump(&mut self, now: Instant, actions: &mut Vec<Action>) {
        self.jump.attempts += 1;
        self.jump.sent_at = Some(now);
        self.timers.start_deadline = Some(now + START_TIMEOUT);
        actions.push(Action::Chat(format!(
            "/goto {}",
            self.segment.start_ms / 1000
        )));
    }

    fn begin(&mut self, now: Instant, bar: &ActionBar) {
        let end_ms = self.segment.end_ms.unwrap_or(bar.duration);
        let span = Duration::from_millis(u64::from(end_ms.saturating_sub(bar.current)));
        let jumped = self.segment.start_ms > 0;
        self.playback = Some(Playback {
            start_clock_ms: bar.current,
            duration_ms: bar.duration,
            began_at: now,
            corrected_clock_ms: (!jumped).then_some(bar.current),
            teleports: (now, 0),
        });
        self.timers.correction_deadline = jumped.then_some(now + CORRECTION_TIMEOUT);
        self.clock_seen_at = now;
        self.timers.start_deadline = None;
        self.timers.click_check = None;
        self.timers.watchdog = Some(now + WATCHDOG_INTERVAL);
        self.timers.recording_deadline = Some(now + span.mul_f64(RECORDING_PACE) + RECORDING_SLACK);
    }

    fn on_teleport(&mut self, now: Instant) {
        let Some(playback) = &mut self.playback else {
            return;
        };
        if playback.corrected_clock_ms.is_some() || now < playback.began_at + CORRECTION_QUIET {
            return;
        }
        let (window_began, teleports) = &mut playback.teleports;
        if now > *window_began + CORRECTION_WINDOW {
            (*window_began, *teleports) = (now, 0);
        }
        *teleports += 1;
        if *teleports >= CORRECTION_TELEPORTS {
            self.corrected();
        }
    }

    fn corrected(&mut self) {
        self.timers.correction_deadline = None;
        if let Some(playback) = &mut self.playback {
            playback.corrected_clock_ms.get_or_insert(self.clock_ms);
        }
    }

    fn check_end(&mut self, now: Instant, bar: &ActionBar, duration_ms: u32) {
        let segment_done = self.segment.end_ms.is_some_and(|end| self.clock_ms >= end);
        let stopped = matches!(bar.state, Some(PAUSED | FINISHED));
        if segment_done || (stopped && bar.current >= duration_ms.saturating_sub(END_MARGIN_MS)) {
            self.request_finish(now);
        } else if bar.current >= duration_ms && self.timers.end_grace.is_none() {
            self.timers.end_grace = Some(now + END_GRACE);
        }
    }

    fn request_finish(&mut self, now: Instant) {
        self.timers.finish.get_or_insert(now + FINISH_TAIL);
    }

    fn check_playback(&mut self, now: Instant, actions: &mut Vec<Action>) {
        let Some(playback) = &self.playback else {
            return;
        };
        let duration_ms = playback.duration_ms;
        let paused_early = self.play_state == Some(PAUSED)
            && self.clock_ms < duration_ms.saturating_sub(END_MARGIN_MS);
        if paused_early {
            self.resume(now, actions);
            return;
        }
        let limit = if self.play_state == Some(WAITING) {
            WAITING_STALL
        } else {
            STALL
        };
        if now.duration_since(self.clock_seen_at) > limit {
            actions.push(fail(
                FailureCode::PlaybackStalled,
                format!(
                    "Playback stopped at {} of {}.",
                    minutes_seconds(self.clock_ms),
                    minutes_seconds(duration_ms)
                ),
            ));
        }
    }

    fn resume(&mut self, now: Instant, actions: &mut Vec<Action>) {
        let clicked_recently = self
            .last_resume_at
            .is_some_and(|at| now.duration_since(at) < CLICK_CHECK);
        if clicked_recently {
            return;
        }
        if self.resumes >= MAX_RESUMES {
            actions.push(fail(
                FailureCode::PlaybackStalled,
                format!(
                    "Playback kept pausing at {}.",
                    minutes_seconds(self.clock_ms)
                ),
            ));
            return;
        }
        self.resumes += 1;
        self.clock_seen_at = now;
        self.last_resume_at = Some(now);
        self.click_play(now, actions);
    }
}

impl Timers {
    fn earliest(&self) -> Option<Instant> {
        [
            self.open,
            self.resend,
            self.open_deadline,
            self.start_deadline,
            self.click_check,
            self.use_item,
            self.watchdog,
            self.end_grace,
            self.recording_deadline,
            self.correction_deadline,
            self.finish,
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

fn due(timer: &mut Option<Instant>, now: Instant) -> bool {
    let is_due = timer.is_some_and(|at| now >= at);
    if is_due {
        *timer = None;
    }
    is_due
}

fn fail(code: FailureCode, message: impl Into<String>) -> Action {
    Action::Fail(Failure::new(code, message))
}

fn playback_not_started() -> Action {
    fail(
        FailureCode::PlaybackNotStarted,
        "Hypixel did not start replay playback.",
    )
}

fn minutes_seconds(ms: u32) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Writer;

    const CHAT: i32 = 0x02;
    const RESPAWN: i32 = 0x07;
    const ENTITY_TELEPORT: i32 = 0x18;
    const SYSTEM_MESSAGE: i8 = 1;

    struct Script {
        flow: Flow,
        now: Instant,
    }

    impl Script {
        fn new(start_ms: u32, end_ms: Option<u32>) -> Script {
            let now = Instant::now();
            let segment = Segment {
                replay_id: "32dceb5f".to_owned(),
                start_ms,
                end_ms,
            };
            Script {
                flow: Flow::new(segment, now),
                now,
            }
        }

        fn wait(&mut self, time: Duration) -> Vec<Action> {
            self.now += time;
            self.flow.on_time(self.now)
        }

        fn chat(&mut self, text: &str, position: i8) -> Vec<Action> {
            let json = serde_json::json!({ "text": text }).to_string();
            let packet = Writer::packet(CHAT).string(&json).i8(position).finish();
            self.flow.on_packet(self.now, &packet)
        }

        fn teleports(&mut self, count: u32) {
            let teleport = Writer::packet(ENTITY_TELEPORT)
                .varint(7)
                .bytes(&[0; 12])
                .i8(0)
                .i8(0)
                .bool(true)
                .finish();
            for _ in 0..count {
                self.flow.on_packet(self.now, &teleport);
            }
        }

        fn corrected(&self) -> Option<u32> {
            self.flow.coverage()?.corrected_clock_ms
        }

        fn bar(&mut self, text: &str) -> Vec<Action> {
            self.chat(text, ACTION_BAR)
        }

        fn enter_viewer(&mut self) {
            assert_eq!(
                self.wait(LOBBY_SETTLE),
                [Action::Chat("/replay 32dceb5f".to_owned())]
            );
            let respawn = Writer::packet(RESPAWN)
                .bytes(&0i32.to_be_bytes())
                .u8(0)
                .u8(3)
                .string("flat")
                .finish();
            assert_eq!(self.flow.on_packet(self.now, &respawn), []);
        }

        fn start_playing(&mut self) {
            self.enter_viewer();
            assert_eq!(
                self.bar("Paused 00:00 / 00:10 1.0x"),
                [Action::SelectPlayItem]
            );
            assert_eq!(self.wait(USE_ITEM_DELAY), [Action::UseItem]);
        }

        fn code(actions: Vec<Action>) -> Option<FailureCode> {
            actions.into_iter().find_map(|action| match action {
                Action::Fail(failure) => Some(failure.code),
                _ => None,
            })
        }
    }

    #[test]
    fn a_whole_replay_is_opened_played_and_finished() {
        let mut script = Script::new(0, None);
        script.start_playing();
        assert_eq!(script.bar("Playing 00:00 / 00:10 1.0x"), []);
        script.wait(Duration::from_secs(5));
        assert_eq!(script.bar("Playing 00:05 / 00:10 1.0x"), []);
        script.wait(Duration::from_secs(5));
        assert_eq!(script.bar("Finished 00:10 / 00:10 1.0x"), []);
        assert_eq!(script.wait(FINISH_TAIL), [Action::Finish]);
        assert_eq!(
            script.flow.coverage(),
            Some(Coverage {
                start_clock_ms: 0,
                end_clock_ms: 10_000,
                duration_ms: 10_000,
                corrected_clock_ms: Some(0),
            })
        );
    }

    #[test]
    fn action_bars_from_an_earlier_replay_are_ignored() {
        let mut script = Script::new(0, None);
        assert_eq!(script.bar("Playing 03:00 / 07:43 1.0x"), []);
        assert_eq!(script.flow.coverage(), None);
    }

    #[test]
    fn a_later_segment_jumps_then_stops_at_its_end() {
        let mut script = Script::new(180_000, Some(190_000));
        script.enter_viewer();
        script.bar("Paused 00:00 / 07:43 1.0x");
        script.wait(USE_ITEM_DELAY);
        assert_eq!(
            script.bar("Playing 00:00 / 07:43 1.0x"),
            [Action::Chat("/goto 180".to_owned())]
        );
        script.wait(Duration::from_millis(100));
        assert_eq!(script.bar("Playing 02:19 / 07:43 1.0x"), []);
        assert_eq!(script.flow.coverage(), None);
        script.wait(Duration::from_millis(600));
        assert_eq!(script.bar("Playing 03:00 / 07:43 1.0x"), []);
        assert_eq!(
            script.flow.coverage().map(|c| c.start_clock_ms),
            Some(180_000)
        );
        script.teleports(CORRECTION_TELEPORTS);
        assert_eq!(script.corrected(), None);
        script.wait(Duration::from_secs(3));
        assert_eq!(script.bar("Playing 03:03 / 07:43 1.0x"), []);
        script.teleports(CORRECTION_TELEPORTS - 1);
        script.wait(CORRECTION_WINDOW * 2);
        script.teleports(CORRECTION_TELEPORTS - 1);
        assert_eq!(script.corrected(), None);
        script.teleports(1);
        assert_eq!(script.corrected(), Some(183_000));
        script.wait(Duration::from_secs(6));
        assert_eq!(script.bar("Playing 03:10 / 07:43 1.0x"), []);
        assert_eq!(script.wait(FINISH_TAIL), [Action::Finish]);
    }

    #[test]
    fn a_jump_without_a_correction_burst_counts_as_corrected_after_a_wait() {
        let mut script = Script::new(180_000, None);
        script.enter_viewer();
        script.bar("Paused 00:00 / 07:43 1.0x");
        script.wait(USE_ITEM_DELAY);
        script.bar("Playing 00:00 / 07:43 1.0x");
        script.wait(Duration::from_millis(700));
        script.bar("Playing 03:00 / 07:43 1.0x");
        script.wait(CORRECTION_TIMEOUT - Duration::from_secs(1));
        script.bar("Playing 03:07 / 07:43 1.0x");
        assert_eq!(script.corrected(), None);
        script.wait(Duration::from_secs(1));
        assert_eq!(script.corrected(), Some(187_000));
    }

    #[test]
    fn a_missing_replay_fails_at_once() {
        let mut script = Script::new(0, None);
        script.enter_viewer();
        let actions = script.chat("Couldn't find a replay by that UUID!", SYSTEM_MESSAGE);
        assert_eq!(Script::code(actions), Some(FailureCode::InvalidReplay));
    }

    #[test]
    fn a_viewer_that_never_opens_times_out_after_one_resend() {
        let mut script = Script::new(0, None);
        script.enter_viewer();
        assert_eq!(
            script.wait(REPLAY_RESEND),
            [Action::Chat("/replay 32dceb5f".to_owned())]
        );
        let actions = script.wait(REPLAY_OPEN_TIMEOUT);
        assert_eq!(Script::code(actions), Some(FailureCode::ReplayOpenTimeout));
    }

    #[test]
    fn a_pause_is_resumed_and_a_frozen_clock_fails() {
        let mut script = Script::new(0, None);
        script.start_playing();
        script.bar("Playing 00:01 / 00:10 1.0x");
        script.bar("Paused 00:01 / 00:10 1.0x");
        assert_eq!(script.wait(WATCHDOG_INTERVAL), [Action::SelectPlayItem]);
        assert_eq!(script.wait(USE_ITEM_DELAY), [Action::UseItem]);
        script.bar("Playing 00:01 / 00:10 1.0x");
        let actions = script.wait(STALL + WATCHDOG_INTERVAL);
        assert_eq!(Script::code(actions), Some(FailureCode::PlaybackStalled));
    }
}
