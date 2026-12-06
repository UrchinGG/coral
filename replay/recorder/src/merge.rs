use std::collections::{BTreeMap, HashMap, HashSet};

use replay_model::ActionBar;
use replay_protocol::{Clientbound, PlayerListAction, Reader, decode};

use crate::correction::{self, Correction};
use crate::recorder::TimedPacket;
use crate::wire::Writer;

const SEAM_BEFORE_END_MS: i64 = 500;
const SEARCH_MS: i64 = 1_500;
const SEARCH_STEP_MS: usize = 10;
const MIN_SAMPLES: usize = 20;
const CLOCK_STEP_MS: u32 = 2_000;
const ACTION_BAR: i8 = 2;
const FIXED_POINT: f64 = 32.0;
const PACKET_ID_BYTES: usize = 1;
const UUID_BYTES: usize = 16;
const KIND_BYTES: usize = 1;
const POSITION_BYTES: usize = 12;

mod id {
    pub const DESTROY_ENTITIES: i32 = 0x13;
    pub const PLAYER_LIST_ITEM: i32 = 0x38;
    pub const SPAWN_PAINTING: i32 = 0x10;
    pub const SPAWN_EXPERIENCE_ORB: i32 = 0x11;
    pub const ENTITY_EFFECT: i32 = 0x1D;
    pub const REMOVE_ENTITY_EFFECT: i32 = 0x1E;
    pub const ENTITY_PROPERTIES: i32 = 0x20;
    pub const UPDATE_SIGN: i32 = 0x33;
    pub const UPDATE_BLOCK_ENTITY: i32 = 0x35;
    pub const REMOVE_PLAYER: i32 = 4;
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum MergeError {
    #[error("there is nothing to merge")]
    Empty,
    #[error("the pieces share no replay time to line up")]
    NoSharedClock,
    #[error("the pieces do not overlap enough to join")]
    ShortOverlap,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Seam {
    pub at_ms: u32,
    pub offset_ms: i64,
    pub position_error: Option<f64>,
    pub samples: usize,
}

pub struct Merged {
    pub packets: Vec<TimedPacket>,
    pub seams: Vec<Seam>,
}

enum Meaning {
    Enter {
        viewer: Option<i32>,
    },
    Clock(u32),
    TabList(Vec<(u128, TabChange)>),
    Spawn {
        entity: i32,
        player: Option<u128>,
        placed: Option<Placed>,
    },
    Destroy(Vec<i32>),
    Move {
        entity: i32,
        delta: [f64; 3],
        facing: Option<[i8; 2]>,
    },
    Teleport {
        entity: i32,
        pos: [f64; 3],
        facing: [i8; 2],
    },
    Look {
        entity: i32,
        facing: [i8; 2],
    },
    HeadLook {
        entity: i32,
    },
    Velocity {
        entity: i32,
    },
    EntityState {
        entity: i32,
    },
    Block,
    Other,
}

#[derive(Clone, Copy)]
struct Placed {
    pos: [f64; 3],
    facing: [i8; 2],
    pos_at: usize,
    yaw_at: usize,
    pitch_at: usize,
}

enum TabChange {
    Add(String),
    Remove,
    Update,
}

struct Entry {
    time_ms: i64,
    data: Vec<u8>,
    meaning: Meaning,
}

struct Described {
    entries: Vec<Entry>,
    clock: Vec<(i64, u32)>,
    landed_ms: i64,
    corrected_ms: i64,
    end_ms: i64,
}

#[derive(Default)]
struct Entity {
    spawn: Vec<u8>,
    placed: Option<Placed>,
    head_look: Option<Vec<u8>>,
    velocity: Option<Vec<u8>>,
    state: Vec<Vec<u8>>,
}

type Track = Vec<(i64, [f64; 3])>;

pub fn merge(pieces: Vec<Vec<TimedPacket>>) -> Result<Merged, MergeError> {
    let mut pieces = pieces.into_iter();
    let mut packets = pieces.next().ok_or(MergeError::Empty)?;
    let mut seams = Vec::new();
    for piece in pieces {
        let (joined, seam) = join(&Described::new(packets), &Described::new(piece))?;
        packets = joined;
        seams.push(seam);
    }
    Ok(Merged { packets, seams })
}

fn join(current: &Described, next: &Described) -> Result<(Vec<TimedPacket>, Seam), MergeError> {
    let rough = rough_offset(current, next).ok_or(MergeError::NoSharedClock)?;
    let latest_seam = current.end_ms - rough - SEAM_BEFORE_END_MS;
    let seam_next = latest_seam.min(next.end_ms);
    if seam_next < next.landed_ms {
        return Err(MergeError::ShortOverlap);
    }
    let overlap = next.corrected_ms..=current.end_ms - rough;
    let (offset, position_error, samples) = refine_offset(current, next, rough, overlap);
    let seam_current = seam_next + offset;

    let before = || {
        current
            .entries
            .iter()
            .filter(|entry| entry.time_ms < seam_current)
    };
    let mut packets: Vec<TimedPacket> = before()
        .map(|entry| timed(entry.time_ms, &entry.data))
        .collect();
    let (entities, tab_list) = state_at(before());
    if !entities.is_empty() {
        packets.push(timed(seam_current, &destroy_entities(&entities)));
    }
    if !tab_list.is_empty() {
        packets.push(timed(seam_current, &remove_players(&tab_list)));
    }
    let entered = next
        .entries
        .iter()
        .rposition(|entry| {
            entry.time_ms <= next.landed_ms && matches!(entry.meaning, Meaning::Enter { .. })
        })
        .map_or(0, |index| index + 1);
    let up_to_seam = next.entries[entered..]
        .iter()
        .filter(|entry| entry.time_ms <= seam_next);
    packets.extend(
        collapse_state(up_to_seam)
            .iter()
            .map(|data| timed(seam_current, data)),
    );
    let after = next
        .entries
        .iter()
        .filter(|entry| entry.time_ms > seam_next);
    packets.extend(after.map(|entry| timed(entry.time_ms + offset, &entry.data)));
    let seam = Seam {
        at_ms: seam_current.max(0) as u32,
        offset_ms: offset,
        position_error,
        samples,
    };
    Ok((packets, seam))
}

impl Described {
    fn new(packets: Vec<TimedPacket>) -> Described {
        let entries: Vec<Entry> = packets
            .into_iter()
            .map(|packet| Entry {
                time_ms: i64::from(packet.time_ms),
                meaning: meaning(&packet.data),
                data: packet.data,
            })
            .collect();
        let clock: Vec<(i64, u32)> = entries
            .iter()
            .filter_map(|entry| match entry.meaning {
                Meaning::Clock(clock_ms) => Some((entry.time_ms, clock_ms)),
                _ => None,
            })
            .collect();
        let steady =
            |pair: &[(i64, u32)]| (pair[0].1..=pair[0].1 + CLOCK_STEP_MS).contains(&pair[1].1);
        let landed = clock
            .windows(2)
            .rposition(|pair| !steady(pair))
            .map_or(0, |index| index + 1);
        let landed_ms = clock.get(landed).map_or(0, |(time_ms, _)| *time_ms);
        let mut correction = Correction::default();
        let burst = entries
            .iter()
            .filter(|entry| entry.time_ms >= landed_ms)
            .filter(|entry| matches!(entry.meaning, Meaning::Teleport { .. }))
            .find(|entry| correction.teleport((entry.time_ms - landed_ms) as u64));
        let unanswered = landed_ms + correction::TIMEOUT_MS as i64;
        Described {
            landed_ms,
            corrected_ms: burst.map_or(unanswered, |entry| entry.time_ms.min(unanswered)),
            end_ms: entries.last().map_or(0, |entry| entry.time_ms),
            clock,
            entries,
        }
    }

    fn first_seen(&self, from_ms: i64) -> BTreeMap<u32, i64> {
        let mut seen = BTreeMap::new();
        for (time_ms, clock_ms) in self.clock.iter().filter(|(time_ms, _)| *time_ms >= from_ms) {
            seen.entry(*clock_ms).or_insert(*time_ms);
        }
        seen
    }
}

fn meaning(data: &[u8]) -> Meaning {
    let mut body = Reader::new(data);
    let Some(packet) = body.varint() else {
        return Meaning::Other;
    };
    let rest = body.rest();
    let leading_entity = || Reader::new(rest).varint();
    match packet {
        id::SPAWN_PAINTING | id::SPAWN_EXPERIENCE_ORB => {
            return leading_entity().map_or(Meaning::Other, |entity| Meaning::Spawn {
                entity,
                player: None,
                placed: None,
            });
        }
        id::ENTITY_EFFECT | id::REMOVE_ENTITY_EFFECT | id::ENTITY_PROPERTIES => {
            return leading_entity()
                .map_or(Meaning::Other, |entity| Meaning::EntityState { entity });
        }
        id::UPDATE_SIGN | id::UPDATE_BLOCK_ENTITY => return Meaning::Block,
        _ => {}
    }
    match decode(packet, rest) {
        Some(Clientbound::JoinGame { entity, .. }) => Meaning::Enter {
            viewer: Some(entity),
        },
        Some(Clientbound::Respawn { .. }) => Meaning::Enter { viewer: None },
        Some(Clientbound::Chat { json, position }) if position == ACTION_BAR => {
            ActionBar::parse(&json).map_or(Meaning::Other, |bar| Meaning::Clock(bar.current))
        }
        Some(Clientbound::PlayerListItem(changes)) => Meaning::TabList(
            changes
                .into_iter()
                .map(|(uuid, action)| (uuid, TabChange::from(action)))
                .collect(),
        ),
        Some(Clientbound::SpawnPlayer {
            entity,
            uuid,
            pos,
            yaw,
            pitch,
            ..
        }) => Meaning::Spawn {
            entity,
            player: Some(uuid),
            placed: Some(Placed::after(entity, UUID_BYTES, pos, [yaw, pitch], false)),
        },
        Some(Clientbound::SpawnMob {
            entity,
            pos,
            yaw,
            pitch,
            ..
        }) => Meaning::Spawn {
            entity,
            player: None,
            placed: Some(Placed::after(entity, KIND_BYTES, pos, [yaw, pitch], false)),
        },
        Some(Clientbound::SpawnObject {
            entity,
            pos,
            yaw,
            pitch,
            ..
        }) => Meaning::Spawn {
            entity,
            player: None,
            placed: Some(Placed::after(entity, KIND_BYTES, pos, [yaw, pitch], true)),
        },
        Some(Clientbound::DestroyEntities(entities)) => Meaning::Destroy(entities),
        Some(Clientbound::EntityRelativeMove { entity, delta, .. }) => Meaning::Move {
            entity,
            delta,
            facing: None,
        },
        Some(Clientbound::EntityLookAndRelativeMove {
            entity,
            delta,
            yaw,
            pitch,
            ..
        }) => Meaning::Move {
            entity,
            delta,
            facing: Some([yaw, pitch]),
        },
        Some(Clientbound::EntityLook {
            entity, yaw, pitch, ..
        }) => Meaning::Look {
            entity,
            facing: [yaw, pitch],
        },
        Some(Clientbound::EntityTeleport {
            entity,
            pos,
            yaw,
            pitch,
            ..
        }) => Meaning::Teleport {
            entity,
            pos,
            facing: [yaw, pitch],
        },
        Some(Clientbound::EntityHeadLook { entity, .. }) => Meaning::HeadLook { entity },
        Some(Clientbound::EntityVelocity { entity, .. }) => Meaning::Velocity { entity },
        Some(
            Clientbound::EntityMetadata { entity, .. }
            | Clientbound::EntityEquipment { entity, .. }
            | Clientbound::AttachEntity { entity, .. },
        ) => Meaning::EntityState { entity },
        Some(Clientbound::BlockChange { .. } | Clientbound::MultiBlockChange(_)) => Meaning::Block,
        _ => Meaning::Other,
    }
}

impl Placed {
    fn after(
        entity: i32,
        skipped: usize,
        pos: [f64; 3],
        facing: [i8; 2],
        pitch_first: bool,
    ) -> Placed {
        let entity_bytes = Writer::default().varint(entity).finish().len();
        let pos_at = PACKET_ID_BYTES + entity_bytes + skipped;
        let facing_at = pos_at + POSITION_BYTES;
        Placed {
            pos,
            facing,
            pos_at,
            yaw_at: facing_at + usize::from(pitch_first),
            pitch_at: facing_at + usize::from(!pitch_first),
        }
    }

    fn written_into(&self, mut spawn: Vec<u8>) -> Vec<u8> {
        let fixed = self
            .pos
            .map(|value| ((value * FIXED_POINT).round() as i32).to_be_bytes());
        if let Some(bytes) = spawn.get_mut(self.pos_at..self.pos_at + POSITION_BYTES) {
            bytes.copy_from_slice(fixed.as_flattened());
        }
        for (at, angle) in [
            (self.yaw_at, self.facing[0]),
            (self.pitch_at, self.facing[1]),
        ] {
            if let Some(byte) = spawn.get_mut(at) {
                *byte = angle as u8;
            }
        }
        spawn
    }
}

impl From<PlayerListAction> for TabChange {
    fn from(action: PlayerListAction) -> TabChange {
        match action {
            PlayerListAction::Add { name, .. } => TabChange::Add(name),
            PlayerListAction::Remove => TabChange::Remove,
            _ => TabChange::Update,
        }
    }
}

fn rough_offset(current: &Described, next: &Described) -> Option<i64> {
    let ours = current.first_seen(0);
    let mut offsets: Vec<i64> = next
        .first_seen(next.landed_ms)
        .iter()
        .filter_map(|(clock_ms, time_ms)| Some(ours.get(clock_ms)? - time_ms))
        .collect();
    offsets.sort_unstable();
    offsets.get(offsets.len() / 2).copied()
}

fn refine_offset(
    current: &Described,
    next: &Described,
    rough: i64,
    overlap: std::ops::RangeInclusive<i64>,
) -> (i64, Option<f64>, usize) {
    let ours = player_tracks(&current.entries);
    let theirs = player_tracks(&next.entries);
    let samples: Vec<(&Track, i64, [f64; 3])> = theirs
        .iter()
        .filter_map(|(name, track)| Some((ours.get(name)?, track)))
        .flat_map(|(other, track)| {
            let inside = track
                .iter()
                .filter(|(time_ms, _)| overlap.contains(time_ms));
            inside.map(move |(time_ms, pos)| (other, *time_ms, *pos))
        })
        .collect();
    if samples.len() < MIN_SAMPLES {
        return (rough, None, samples.len());
    }
    let mean_distance = |offset: i64| {
        let total: f64 = samples
            .iter()
            .map(|(other, time_ms, pos)| distance(position_at(other, time_ms + offset), *pos))
            .sum();
        total / samples.len() as f64
    };
    let nearest_rough = |offset: &i64| (offset - rough).abs();
    let best = (rough - SEARCH_MS..=rough + SEARCH_MS)
        .step_by(SEARCH_STEP_MS)
        .map(|offset| (offset, mean_distance(offset)))
        .min_by(|left, right| {
            let by_error = left.1.total_cmp(&right.1);
            by_error.then(nearest_rough(&left.0).cmp(&nearest_rough(&right.0)))
        });
    match best {
        Some((offset, error)) if nearest_rough(&offset) < SEARCH_MS => {
            (offset, Some(error), samples.len())
        }
        _ => (rough, None, samples.len()),
    }
}

fn player_tracks(entries: &[Entry]) -> HashMap<String, Track> {
    let mut names: HashMap<u128, String> = HashMap::new();
    let mut players: HashMap<i32, (String, [f64; 3])> = HashMap::new();
    let mut tracks: HashMap<String, Track> = HashMap::new();
    for entry in entries {
        let moved = match &entry.meaning {
            Meaning::TabList(changes) => {
                for (uuid, change) in changes {
                    if let TabChange::Add(name) = change {
                        names.insert(*uuid, name.clone());
                    }
                }
                continue;
            }
            Meaning::Enter { .. } => {
                players.clear();
                continue;
            }
            Meaning::Destroy(entities) => {
                entities.iter().for_each(|entity| {
                    players.remove(entity);
                });
                continue;
            }
            Meaning::Spawn {
                entity,
                player: Some(uuid),
                placed: Some(placed),
            } => {
                let Some(name) = names.get(uuid) else {
                    continue;
                };
                players.insert(*entity, (name.clone(), placed.pos));
                *entity
            }
            Meaning::Teleport { entity, pos, .. } => {
                if let Some(player) = players.get_mut(entity) {
                    player.1 = *pos;
                }
                *entity
            }
            Meaning::Move { entity, delta, .. } => {
                if let Some(player) = players.get_mut(entity) {
                    player.1 = add(player.1, *delta);
                }
                *entity
            }
            _ => continue,
        };
        if let Some((name, pos)) = players.get(&moved) {
            tracks
                .entry(name.clone())
                .or_default()
                .push((entry.time_ms, *pos));
        }
    }
    tracks
}

fn position_at(track: &Track, time_ms: i64) -> [f64; 3] {
    let after = track.partition_point(|(at_ms, _)| *at_ms <= time_ms);
    track[after.saturating_sub(1)].1
}

fn collapse_state<'a>(entries: impl Iterator<Item = &'a Entry>) -> Vec<Vec<u8>> {
    let mut tab_list = Vec::new();
    let mut blocks = Vec::new();
    let mut order = Vec::new();
    let mut entities: HashMap<i32, Entity> = HashMap::new();
    for entry in entries {
        let data = || entry.data.clone();
        match &entry.meaning {
            Meaning::TabList(_) => tab_list.push(data()),
            Meaning::Block => blocks.push(data()),
            Meaning::Destroy(destroyed) => destroyed.iter().for_each(|entity| {
                entities.remove(entity);
            }),
            Meaning::Spawn { entity, placed, .. } => {
                order.push(*entity);
                let spawned = Entity {
                    spawn: data(),
                    placed: *placed,
                    ..Entity::default()
                };
                entities.insert(*entity, spawned);
            }
            Meaning::Move {
                entity,
                delta,
                facing,
            } => {
                if let Some(placed) = placed_mut(&mut entities, entity) {
                    placed.pos = add(placed.pos, *delta);
                    placed.facing = facing.unwrap_or(placed.facing);
                }
            }
            Meaning::Teleport {
                entity,
                pos,
                facing,
            } => {
                if let Some(placed) = placed_mut(&mut entities, entity) {
                    (placed.pos, placed.facing) = (*pos, *facing);
                }
            }
            Meaning::Look { entity, facing } => {
                if let Some(placed) = placed_mut(&mut entities, entity) {
                    placed.facing = *facing;
                }
            }
            Meaning::HeadLook { entity } => {
                if let Some(entity) = entities.get_mut(entity) {
                    entity.head_look = Some(data());
                }
            }
            Meaning::Velocity { entity } => {
                if let Some(entity) = entities.get_mut(entity) {
                    entity.velocity = Some(data());
                }
            }
            Meaning::EntityState { entity } => {
                if let Some(entity) = entities.get_mut(entity) {
                    entity.state.push(data());
                }
            }
            Meaning::Enter { .. } | Meaning::Clock(_) | Meaning::Other => {}
        }
    }
    let mut packets = tab_list;
    for id in order {
        let Some(entity) = entities.remove(&id) else {
            continue;
        };
        packets.push(match entity.placed {
            Some(placed) => placed.written_into(entity.spawn),
            None => entity.spawn,
        });
        packets.extend(entity.head_look);
        packets.extend(entity.velocity);
        packets.extend(entity.state);
    }
    packets.extend(blocks);
    packets
}

fn state_at<'a>(entries: impl Iterator<Item = &'a Entry>) -> (Vec<i32>, Vec<u128>) {
    let mut viewer = None;
    let mut entities = HashSet::new();
    let mut tab_list = HashSet::new();
    for entry in entries {
        match &entry.meaning {
            Meaning::Enter { viewer: entered } => {
                viewer = entered.or(viewer);
                entities.clear();
            }
            Meaning::Spawn { entity, .. } if Some(*entity) != viewer => {
                entities.insert(*entity);
            }
            Meaning::Destroy(destroyed) => destroyed.iter().for_each(|entity| {
                entities.remove(entity);
            }),
            Meaning::TabList(changes) => {
                for (uuid, change) in changes {
                    match change {
                        TabChange::Add(_) => tab_list.insert(*uuid),
                        TabChange::Remove => tab_list.remove(uuid),
                        TabChange::Update => false,
                    };
                }
            }
            _ => {}
        }
    }
    let mut entities: Vec<i32> = entities.into_iter().collect();
    let mut tab_list: Vec<u128> = tab_list.into_iter().collect();
    entities.sort_unstable();
    tab_list.sort_unstable();
    (entities, tab_list)
}

fn destroy_entities(entities: &[i32]) -> Vec<u8> {
    let count = Writer::packet(id::DESTROY_ENTITIES).varint(entities.len() as i32);
    entities
        .iter()
        .fold(count, |packet, entity| packet.varint(*entity))
        .finish()
}

fn remove_players(players: &[u128]) -> Vec<u8> {
    let header = Writer::packet(id::PLAYER_LIST_ITEM)
        .varint(id::REMOVE_PLAYER)
        .varint(players.len() as i32);
    players
        .iter()
        .fold(header, |packet, uuid| packet.bytes(&uuid.to_be_bytes()))
        .finish()
}

fn placed_mut<'a>(entities: &'a mut HashMap<i32, Entity>, entity: &i32) -> Option<&'a mut Placed> {
    entities.get_mut(entity)?.placed.as_mut()
}

fn timed(time_ms: i64, data: &[u8]) -> TimedPacket {
    TimedPacket {
        time_ms: time_ms.max(0) as u32,
        data: data.to_vec(),
    }
}

fn add(pos: [f64; 3], delta: [f64; 3]) -> [f64; 3] {
    [pos[0] + delta[0], pos[1] + delta[1], pos[2] + delta[2]]
}

fn distance(left: [f64; 3], right: [f64; 3]) -> f64 {
    let squared: f64 = (0..3).map(|axis| (left[axis] - right[axis]).powi(2)).sum();
    squared.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYER: u128 = 7;
    const STEP_MS: u32 = 125;
    const STEP_FIXED: i8 = 4;
    const FIRST_ENTITY: i32 = 5;
    const SECOND_ENTITY: i32 = 9;
    const FIRST_LEAD_MS: u32 = 1_000;
    const SECOND_START_MS: u32 = 15_000;
    const SECOND_LEAD_MS: u32 = 3_000;

    fn packet(time_ms: u32, writer: Writer) -> TimedPacket {
        TimedPacket {
            time_ms,
            data: writer.finish(),
        }
    }

    fn piece(entity: i32, clock: std::ops::Range<u32>, lead_ms: u32) -> Vec<TimedPacket> {
        let at = |clock_ms: u32| clock_ms - clock.start + lead_ms;
        let tab_add = Writer::packet(id::PLAYER_LIST_ITEM)
            .varint(0)
            .varint(1)
            .bytes(&PLAYER.to_be_bytes())
            .string("Steve")
            .varint(0)
            .varint(0)
            .varint(0)
            .bool(false);
        let x = (clock.start / STEP_MS) as i32 * i32::from(STEP_FIXED);
        let spawn = Writer::packet(0x0C)
            .varint(entity)
            .bytes(&PLAYER.to_be_bytes())
            .bytes(&x.to_be_bytes())
            .bytes(&[0; 8])
            .bytes(&[0, 0, 0, 0, 0x7F]);
        let join = Writer::packet(0x01)
            .bytes(&1i32.to_be_bytes())
            .bytes(&[0, 0, 0, 20])
            .string("flat")
            .bool(false);
        let mut packets = vec![
            packet(0, join),
            packet(0, tab_add),
            packet(at(clock.start), spawn),
        ];
        for clock_ms in clock.clone().step_by(STEP_MS as usize).skip(1) {
            if clock_ms % 1_000 == 0 {
                let (minutes, seconds) = (clock_ms / 60_000, clock_ms / 1_000 % 60);
                let bar = format!(r#"{{"text":"Playing {minutes:02}:{seconds:02} / 01:00 1.0x"}}"#);
                packets.push(packet(
                    at(clock_ms),
                    Writer::packet(0x02).string(&bar).i8(2),
                ));
            }
            let step = Writer::packet(0x15)
                .varint(entity)
                .i8(STEP_FIXED)
                .i8(0)
                .i8(0)
                .bool(true);
            packets.push(packet(at(clock_ms), step));
        }
        packets
    }

    #[test]
    fn two_sessions_join_on_the_clock_and_the_players_positions() {
        let first = piece(FIRST_ENTITY, 0..30_000, FIRST_LEAD_MS);
        let second = piece(SECOND_ENTITY, SECOND_START_MS..40_000, SECOND_LEAD_MS);
        let second_end = second.last().unwrap().time_ms;
        let merged = merge(vec![first, second]).unwrap();

        let offset = i64::from(SECOND_START_MS + FIRST_LEAD_MS - SECOND_LEAD_MS);
        let [seam] = &merged.seams[..] else {
            panic!("expected one seam");
        };
        assert_eq!(seam.offset_ms, offset);
        assert!(seam.position_error.unwrap() < 0.01);
        assert_eq!(
            i64::from(merged.packets.last().unwrap().time_ms),
            i64::from(second_end) + offset
        );

        let at_seam: Vec<&TimedPacket> = merged
            .packets
            .iter()
            .filter(|packet| packet.time_ms == seam.at_ms)
            .collect();
        assert_eq!(at_seam[0].data, destroy_entities(&[FIRST_ENTITY]));
        assert_eq!(at_seam[1].data, remove_players(&[PLAYER]));
        let respawned_at = at_seam
            .iter()
            .find_map(|packet| match meaning(&packet.data) {
                Meaning::Spawn {
                    entity: SECOND_ENTITY,
                    placed,
                    ..
                } => placed,
                _ => None,
            })
            .unwrap();
        let seam_clock_ms = seam.at_ms - FIRST_LEAD_MS;
        let walked = f64::from(seam_clock_ms / STEP_MS) * f64::from(STEP_FIXED) / FIXED_POINT;
        assert_eq!(respawned_at.pos, [walked, 0.0, 0.0]);
        let steps_after = |entity: i32| {
            let after = merged
                .packets
                .iter()
                .filter(|packet| packet.time_ms > seam.at_ms);
            after
                .filter(|packet| matches!(meaning(&packet.data), Meaning::Move { entity: moved, .. } if moved == entity))
                .count()
        };
        assert_eq!(steps_after(FIRST_ENTITY), 0);
        assert!(steps_after(SECOND_ENTITY) > 50);
    }

    #[test]
    fn pieces_without_a_shared_clock_do_not_merge() {
        let first = piece(FIRST_ENTITY, 0..10_000, FIRST_LEAD_MS);
        let second = piece(SECOND_ENTITY, 20_000..30_000, SECOND_LEAD_MS);
        assert_eq!(
            merge(vec![first, second]).err(),
            Some(MergeError::NoSharedClock)
        );
        assert_eq!(merge(Vec::new()).err(), Some(MergeError::Empty));
    }
}
