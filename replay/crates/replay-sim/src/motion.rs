use std::{f32::consts::FRAC_PI_2, ops::Range};

use glam::{Vec3, Vec3Swizzles};
use replay_model::{MoveKind, Moves, Player};

use crate::{SWING_MS, TICK_MS, since, wrap};

const WHOLE_TICK_MS: u32 = TICK_MS as u32;
const LOOK_LERP_TICKS: f32 = 3.0;
const LONGEST_MOVING_GAP_MS: u32 = 4 * WHOLE_TICK_MS;
const STEP_AFTER_REST_MS: u32 = 2 * WHOLE_TICK_MS;
const MAX_TWIST: f32 = 75f32.to_radians();
const CATCH_UP_TWIST: f32 = 50f32.to_radians();
const WALKING: f32 = 0.0025;

#[derive(Clone, Copy)]
pub struct Tick {
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub head_yaw: f32,
    pub body_yaw: f32,
    pub limb_swing: f32,
    pub limb_amount: f32,
}

pub struct Life {
    pub spawn: u32,
    pub until: u32,
    start: u32,
    ticks: Vec<Tick>,
}

struct Motion {
    now: Tick,
    from: Vec3,
    from_ms: u32,
    target_yaw: f32,
    target_pitch: f32,
    remaining: f32,
}

pub fn lives(player: &Player, swings: &[u32], end: u32) -> Vec<Life> {
    let moves = &player.moves;
    let spawns: Vec<usize> = (0..moves.kind.len())
        .filter(|&index| moves.kind[index] == MoveKind::Spawn)
        .collect();
    let mut spans = Vec::new();
    let mut open = None;
    for &(t, present) in &player.presence {
        spans.extend(open.take().map(|spawn| (spawn, t)));
        open = present.then_some(t);
    }
    spans.extend(open.map(|spawn| (spawn, u32::MAX)));
    let ends = spawns.iter().skip(1).copied().chain([moves.t.len()]);
    spans
        .into_iter()
        .zip(spawns.iter().zip(ends))
        .map(|((spawn, until), (&first, last))| {
            let start = spawn / WHOLE_TICK_MS * WHOLE_TICK_MS;
            Life {
                spawn,
                until,
                start,
                ticks: simulate(moves, first..last, start, until.min(end), swings),
            }
        })
        .collect()
}

fn simulate(
    moves: &Moves,
    range: Range<usize>,
    start: u32,
    last: u32,
    swings: &[u32],
) -> Vec<Tick> {
    let mut motion = Motion::spawn(moves, range.start);
    let mut pending = range.clone().skip(1).peekable();
    let mut ahead = range
        .skip(1)
        .filter(|&index| carries_position(moves.kind[index]))
        .peekable();
    (0..=last.saturating_sub(start) / WHOLE_TICK_MS + 1)
        .map(|tick| {
            let now = start + tick * WHOLE_TICK_MS;
            while let Some(index) = pending.next_if(|&index| moves.t[index] <= now) {
                motion.receive(moves, index);
            }
            while ahead.next_if(|&index| moves.t[index] <= now).is_some() {}
            let next = ahead
                .peek()
                .map(|&index| (moves.t[index], Vec3::from(moves.pos[index])));
            let swinging =
                since(swings, now as f32).is_some_and(|elapsed| elapsed < SWING_MS as f32);
            motion.tick(now, next, swinging)
        })
        .collect()
}

impl Life {
    pub fn sample(&self, t: f32) -> Tick {
        let at = ((t - self.start as f32) / TICK_MS).max(0.0);
        let index = (at as usize).min(self.ticks.len() - 2);
        self.ticks[index].lerp(self.ticks[index + 1], (at - index as f32).min(1.0))
    }
}

impl Tick {
    fn lerp(self, to: Tick, alpha: f32) -> Tick {
        let mix = |from: f32, to: f32| from + (to - from) * alpha;
        Tick {
            position: self.position.lerp(to.position, alpha),
            yaw: mix(self.yaw, to.yaw),
            pitch: mix(self.pitch, to.pitch),
            head_yaw: mix(self.head_yaw, to.head_yaw),
            body_yaw: mix(self.body_yaw, to.body_yaw),
            limb_swing: mix(self.limb_swing, to.limb_swing),
            limb_amount: mix(self.limb_amount, to.limb_amount),
        }
    }
}

fn carries_position(kind: MoveKind) -> bool {
    !matches!(kind, MoveKind::Look | MoveKind::HeadLook)
}

impl Motion {
    fn position_at(&self, ms: u32, next: Option<(u32, Vec3)>) -> Vec3 {
        let Some((next_ms, next_position)) = next else {
            return self.from;
        };
        let gap = next_ms - self.from_ms;
        let glide = if gap <= LONGEST_MOVING_GAP_MS {
            gap
        } else {
            STEP_AFTER_REST_MS
        };
        let begun = next_ms - glide;
        if ms <= begun {
            return self.from;
        }
        self.from
            .lerp(next_position, (ms - begun) as f32 / glide as f32)
    }

    fn spawn(moves: &Moves, index: usize) -> Motion {
        let position = Vec3::from(moves.pos[index]);
        let yaw = moves.yaw[index];
        let pitch = moves.pitch[index];
        Motion {
            now: Tick {
                position,
                yaw,
                pitch,
                head_yaw: moves.head_yaw[index],
                body_yaw: yaw,
                limb_swing: 0.0,
                limb_amount: 0.0,
            },
            from: position,
            from_ms: moves.t[index],
            target_yaw: yaw,
            target_pitch: pitch,
            remaining: 0.0,
        }
    }

    fn receive(&mut self, moves: &Moves, index: usize) {
        let now = &mut self.now;
        let kind = moves.kind[index];
        if matches!(
            kind,
            MoveKind::Spawn | MoveKind::Teleport | MoveKind::HeadLook
        ) {
            now.head_yaw += wrap(moves.head_yaw[index] - now.head_yaw);
        }
        if kind == MoveKind::HeadLook {
            return;
        }
        let looked = kind != MoveKind::Relative;
        if carries_position(kind) {
            self.from = moves.pos[index].into();
            self.from_ms = moves.t[index];
        }
        self.target_yaw = if looked { moves.yaw[index] } else { now.yaw };
        self.target_pitch = if looked {
            moves.pitch[index]
        } else {
            now.pitch
        };
        self.remaining = LOOK_LERP_TICKS;
    }

    fn tick(&mut self, ms: u32, next: Option<(u32, Vec3)>, swinging: bool) -> Tick {
        let position = self.position_at(ms, next);
        let now = &mut self.now;
        let previous = now.position;
        now.position = position;
        if self.remaining > 0.0 {
            now.yaw += wrap(self.target_yaw - now.yaw) / self.remaining;
            now.pitch += (self.target_pitch - now.pitch) / self.remaining;
            self.remaining -= 1.0;
        }
        let step = (now.position - previous).xz();
        let facing = if swinging {
            now.yaw
        } else if step.length_squared() > WALKING {
            step.y.atan2(step.x) - FRAC_PI_2
        } else {
            now.body_yaw
        };
        now.body_yaw += wrap(facing - now.body_yaw) * 0.3;
        let twist = wrap(now.yaw - now.body_yaw).clamp(-MAX_TWIST, MAX_TWIST);
        now.body_yaw = now.yaw - twist;
        if twist.abs() > CATCH_UP_TWIST {
            now.body_yaw += twist * 0.2;
        }
        now.limb_amount += ((step.length() * 4.0).min(1.0) - now.limb_amount) * 0.4;
        now.limb_swing += now.limb_amount;
        *now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(samples: &[(u32, f32)]) -> Vec<Tick> {
        let mut moves = Moves::default();
        for (index, &(t, x)) in samples.iter().enumerate() {
            moves.t.push(t);
            moves.pos.push([x, 64.0, 0.0]);
            moves.yaw.push(0.0);
            moves.pitch.push(0.0);
            moves.head_yaw.push(0.0);
            moves.kind.push(if index == 0 {
                MoveKind::Spawn
            } else {
                MoveKind::Relative
            });
        }
        simulate(&moves, 0..samples.len(), 0, samples.last().unwrap().0, &[])
    }

    #[test]
    fn a_player_is_drawn_where_each_position_sample_puts_them() {
        let ticks = walk(&[(0, 0.0), (100, 0.4), (200, 0.6), (700, 0.8)]);
        let x = |ms: usize| ticks[ms / 50].position.x;

        assert_eq!([x(0), x(100), x(200), x(700)], [0.0, 0.4, 0.6, 0.8]);
        assert_eq!(x(50), 0.2);
        assert_eq!([x(400), x(600)], [0.6, 0.6]);
        assert!((x(650) - 0.7).abs() < 1e-6);
    }
}
