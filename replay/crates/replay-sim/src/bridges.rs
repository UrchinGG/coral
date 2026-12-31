use glam::{IVec3, Vec2, Vec3};
use replay_model::BlockChanges;
use replay_world::WorldState;

use crate::{Players, SNEAKING, latest};

const PAUSE_MS: u32 = 2000;
const SWITCH_MS: f32 = 300.0;
const REACH: f32 = 4.5;
const FEET_ABOVE: [f32; 2] = [-0.6, 1.6];
const GAP_BELOW: i32 = 1;
const STEP: f32 = 4.5;
const MIN_BLOCKS: usize = 5;
const MIN_LENGTH: f32 = 4.0;
const LIQUIDS: std::ops::RangeInclusive<u16> = 8..=11;

/// Blocks a player placed under their feet over a gap, without a long pause between any two.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bridge {
    pub player: usize,
    pub start: u32,
    pub end: u32,
    pub blocks: usize,
    pub sneaks: usize,
}

struct Building {
    bridge: Bridge,
    first: IVec3,
    last: IVec3,
    length: f32,
}

impl Building {
    fn goes_on(&self, t: u32, block: IVec3) -> bool {
        t - self.bridge.end <= PAUSE_MS && across(self.last, block) <= STEP
    }

    fn finish(self) -> Option<Bridge> {
        (self.bridge.blocks >= MIN_BLOCKS && self.length >= MIN_LENGTH).then_some(self.bridge)
    }
}

/// Finds every bridge in a replay, in the order they were started. Leaves the world at its start.
pub fn bridges(players: &Players, changes: &BlockChanges, world: &mut WorldState) -> Vec<Bridge> {
    let mut building: Vec<Option<Building>> = players.tracks.iter().map(|_| None).collect();
    let mut found = Vec::new();
    for ((&t, &pos), &state) in changes.t.iter().zip(&changes.pos).zip(&changes.state) {
        let block = IVec3::from(pos);
        if state == 0 || t == 0 {
            continue;
        }
        world.seek(t - 1);
        let open = |below: i32| {
            let id = world.block((block - IVec3::Y * below).into()) >> 4;
            id == 0 || LIQUIDS.contains(&id)
        };
        if !(0..=GAP_BELOW).all(open) {
            continue;
        }
        let Some(player) = players.placed_underfoot(t as f32, block, state >> 4) else {
            continue;
        };
        let current = &mut building[player];
        if let Some(going) = current.as_mut().filter(|going| going.goes_on(t, block)) {
            going.bridge.end = t;
            going.bridge.blocks += 1;
            going.length = going.length.max(across(going.first, block));
            going.last = block;
        } else {
            let started = Building {
                bridge: Bridge {
                    player,
                    start: t,
                    end: t,
                    blocks: 1,
                    sneaks: 0,
                },
                first: block,
                last: block,
                length: 0.0,
            };
            found.extend(current.replace(started).and_then(Building::finish));
        }
    }
    found.extend(building.into_iter().flatten().filter_map(Building::finish));
    for bridge in &mut found {
        bridge.sneaks = players.sneaks(bridge.player, bridge.start, bridge.end);
    }
    found.sort_by_key(|bridge| bridge.start);
    world.seek(0);
    found
}

impl Players {
    /// How many separate times a player sneaked, one already held at the start included.
    fn sneaks(&self, index: usize, start: u32, end: u32) -> usize {
        let states = &self.tracks[index].states;
        let until = |t| states.partition_point(|&(at, _)| at <= t);
        states[until(start).saturating_sub(1)..until(end)]
            .chunk_by(|(_, a), (_, b)| (a.flags ^ b.flags) & SNEAKING == 0)
            .filter(|run| run[0].1.flags & SNEAKING != 0)
            .count()
    }

    fn placed_underfoot(&self, t: f32, block: IVec3, id: u16) -> Option<usize> {
        let top = block.as_vec3() + Vec3::new(0.5, 1.0, 0.5);
        (0..self.tracks.len())
            .filter(|&index| self.held(index, t, id) || self.held(index, t - SWITCH_MS, id))
            .filter_map(|index| {
                let offset = self.sample(index, t)?.position - top;
                let distance = Vec2::new(offset.x, offset.z).length();
                let [low, high] = FEET_ABOVE;
                (distance <= REACH && (low..=high).contains(&offset.y)).then_some((index, distance))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(index, _)| index)
    }

    fn held(&self, index: usize, t: f32, id: u16) -> bool {
        latest(&self.tracks[index].equipment, t)
            .and_then(|equipment| self.items.get(equipment.held? as usize))
            .is_some_and(|&item| i32::from(item) == i32::from(id))
    }
}

fn across(a: IVec3, b: IVec3) -> f32 {
    let offset = (b - a).as_vec3();
    Vec2::new(offset.x, offset.z).length()
}

#[cfg(test)]
mod tests {
    use replay_model::EntityState;

    use super::*;
    use crate::{INVISIBLE, Track};

    #[test]
    fn sneaks_are_counted_once_however_long_they_are_held() {
        let states = [
            (0, 0),
            (100, SNEAKING),
            (200, SNEAKING | INVISIBLE),
            (300, 0),
            (400, SNEAKING),
            (500, 0),
        ];
        let state = |(t, flags)| {
            let state = EntityState {
                flags,
                ..EntityState::default()
            };
            (t, state)
        };
        let players = Players {
            tracks: vec![Track {
                states: states.map(state).to_vec(),
                ..Track::default()
            }],
            items: Vec::new(),
        };

        assert_eq!(players.sneaks(0, 50, 450), 2);
        assert_eq!(players.sneaks(0, 150, 250), 1);
        assert_eq!(players.sneaks(0, 300, 399), 0);
        assert_eq!(players.sneaks(0, 600, 700), 0);
    }
}
