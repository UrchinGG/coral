use std::io;
use std::time::Duration;

use replay_protocol::{Reader, plain_text};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::{Interval, MissedTickBehavior, interval, timeout};

use crate::Error;
use crate::wire::{PacketReader, PacketWriter, Writer};

const TICK: Duration = Duration::from_millis(50);
const SPAWN_TIMEOUT: Duration = Duration::from_secs(60);
const POSITION_REFRESH_TICKS: u32 = 20;
const REPORT_DISTANCE_SQUARED: f64 = 9.0e-4;
const NUDGE_TICKS: u8 = 18;
const NUDGE_KEYS: [[f32; 2]; 4] = [[1.0, 0.0], [-1.0, 0.0], [0.0, 1.0], [0.0, -1.0]];
const NO_KEYS: [f32; 2] = [0.0, 0.0];
const KEY_INPUT: f32 = 0.98;
const AIR_FRICTION: f32 = 0.91;
const RESTING_SPEED: f64 = 0.005;
const DEFAULT_FLY_SPEED: f32 = 0.05;
const HORIZONTAL_AXES: [usize; 2] = [0, 2];
const HOTBAR_SLOTS: usize = 9;
const HOTBAR_FIRST_SLOT: usize = 36;
const PLAYER_WINDOW: i8 = 0;
const EMPTY_SLOT: [u8; 2] = [0xFF, 0xFF];
const NO_BLOCK: i64 = -1;
const NO_FACE: i8 = -1;
const ABILITY_FLYING: u8 = 0x02;
const RELATIVE_AXES: [u8; 3] = [0x01, 0x02, 0x04];
const RELATIVE_YAW: u8 = 0x08;
const RELATIVE_PITCH: u8 = 0x10;
const LOCALE: &str = "en_US";
const VIEW_DISTANCE: i8 = 12;
const CHAT_ENABLED: i8 = 0;
const ALL_SKIN_PARTS: u8 = 0x7F;
const BRAND_CHANNEL: &str = "MC|Brand";
const BRAND: &str = "vanilla";

pub(crate) mod clientbound {
    pub const KEEP_ALIVE: i32 = 0x00;
    pub const JOIN_GAME: i32 = 0x01;
    pub const POSITION: i32 = 0x08;
    pub const HELD_ITEM: i32 = 0x09;
    pub const SET_SLOT: i32 = 0x2F;
    pub const WINDOW_ITEMS: i32 = 0x30;
    pub const TRANSACTION: i32 = 0x32;
    pub const ABILITIES: i32 = 0x39;
    pub const DISCONNECT: i32 = 0x40;
}

mod serverbound {
    pub const KEEP_ALIVE: i32 = 0x00;
    pub const CHAT: i32 = 0x01;
    pub const FLYING: i32 = 0x03;
    pub const POSITION: i32 = 0x04;
    pub const POSITION_LOOK: i32 = 0x06;
    pub const BLOCK_PLACE: i32 = 0x08;
    pub const HELD_ITEM: i32 = 0x09;
    pub const TRANSACTION: i32 = 0x0F;
    pub const SETTINGS: i32 = 0x15;
    pub const CUSTOM_PAYLOAD: i32 = 0x17;
}

pub struct Client {
    incoming: UnboundedReceiver<io::Result<Vec<u8>>>,
    outgoing: UnboundedSender<Vec<u8>>,
    ticker: Interval,
    ticks_since_report: u32,
    reported: [f64; 3],
    greeted: bool,
    flying: bool,
    fly_speed: f32,
    body: Option<Body>,
    hotbar: Hotbar,
    nudge: Option<Nudge>,
}

struct Body {
    position: [f64; 3],
    velocity: [f64; 2],
    yaw: f32,
    pitch: f32,
}

#[derive(Default)]
struct Hotbar {
    selected: usize,
    slots: [Option<Vec<u8>>; HOTBAR_SLOTS],
}

struct Nudge {
    keys: [f32; 2],
    ticks_left: u8,
}

impl Client {
    pub fn start(mut reader: PacketReader, mut writer: PacketWriter) -> Client {
        let (incoming_sender, incoming) = unbounded_channel();
        let (outgoing, mut outgoing_receiver) = unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            loop {
                let packet = reader.read().await;
                let failed = packet.is_err();
                if incoming_sender.send(packet).is_err() || failed {
                    return;
                }
            }
        });
        tokio::spawn(async move {
            while let Some(packet) = outgoing_receiver.recv().await {
                if writer.write(&packet).await.is_err() {
                    return;
                }
            }
        });
        let mut ticker = interval(TICK);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Client {
            incoming,
            outgoing,
            ticker,
            ticks_since_report: 0,
            reported: [0.0; 3],
            greeted: false,
            flying: false,
            fly_speed: DEFAULT_FLY_SPEED,
            body: None,
            hotbar: Hotbar::default(),
            nudge: None,
        }
    }

    pub async fn next_packet(&mut self) -> Result<Vec<u8>, Error> {
        loop {
            tokio::select! {
                packet = self.incoming.recv() => {
                    let packet = packet.ok_or(Error::ConnectionEnded)??;
                    self.observe(&packet)?;
                    return Ok(packet);
                }
                _ = self.ticker.tick() => self.tick(),
            }
        }
    }

    pub async fn wait_for_spawn(&mut self) -> Result<(), Error> {
        let spawned = async {
            while self.body.is_none() {
                self.next_packet().await?;
            }
            Ok(())
        };
        timeout(SPAWN_TIMEOUT, spawned)
            .await
            .map_err(|_| Error::Timeout("waiting to spawn"))?
    }

    pub fn chat(&self, message: &str) {
        self.send(Writer::packet(serverbound::CHAT).string(message));
    }

    pub fn select_hotbar(&mut self, slot: u8) {
        self.hotbar.selected = usize::from(slot) % HOTBAR_SLOTS;
        self.send(Writer::packet(serverbound::HELD_ITEM).i16(i16::from(slot)));
    }

    pub fn use_item(&self) {
        let packet = Writer::packet(serverbound::BLOCK_PLACE)
            .i64(NO_BLOCK)
            .i8(NO_FACE)
            .bytes(self.hotbar.held())
            .i8(0)
            .i8(0)
            .i8(0);
        self.send(packet);
    }

    pub fn nudge(&mut self) {
        if self.flying && self.nudge.is_none() {
            let keys = NUDGE_KEYS[rand::random_range(0..NUDGE_KEYS.len())];
            self.nudge = Some(Nudge {
                keys,
                ticks_left: NUDGE_TICKS,
            });
        }
    }

    fn send(&self, packet: Writer) {
        let _ = self.outgoing.send(packet.finish());
    }

    fn observe(&mut self, packet: &[u8]) -> Result<(), Error> {
        let mut body = Reader::new(packet);
        match body.varint() {
            Some(clientbound::DISCONNECT) => {
                let reason = body.string().ok_or(Error::Malformed("kick"))?;
                Err(Error::Kicked(plain_text(&reason)))
            }
            Some(id) => self.react(id, body).ok_or(Error::Malformed("packet")),
            None => Err(Error::Malformed("packet")),
        }
    }

    fn react(&mut self, id: i32, mut body: Reader) -> Option<()> {
        match id {
            clientbound::KEEP_ALIVE => {
                self.send(Writer::packet(serverbound::KEEP_ALIVE).varint(body.varint()?));
            }
            clientbound::JOIN_GAME if !self.greeted => self.greet(),
            clientbound::POSITION => self.accept_teleport(body)?,
            clientbound::HELD_ITEM => {
                self.hotbar.selected = usize::from(body.u8()?) % HOTBAR_SLOTS;
            }
            clientbound::SET_SLOT => self.hotbar.set_slot(body)?,
            clientbound::WINDOW_ITEMS => self.hotbar.set_window(body)?,
            clientbound::TRANSACTION => self.confirm_transaction(body)?,
            clientbound::ABILITIES => {
                self.flying = body.u8()? & ABILITY_FLYING != 0;
                self.fly_speed = body.f32()?;
            }
            _ => {}
        }
        Some(())
    }

    fn greet(&mut self) {
        self.greeted = true;
        let settings = Writer::packet(serverbound::SETTINGS)
            .string(LOCALE)
            .i8(VIEW_DISTANCE)
            .i8(CHAT_ENABLED)
            .bool(true)
            .u8(ALL_SKIN_PARTS);
        self.send(settings);
        let brand = Writer::packet(serverbound::CUSTOM_PAYLOAD)
            .string(BRAND_CHANNEL)
            .string(BRAND);
        self.send(brand);
    }

    fn accept_teleport(&mut self, mut packet: Reader) -> Option<()> {
        let target = packet.triple(Reader::f64)?;
        let (yaw, pitch, flags) = (packet.f32()?, packet.f32()?, packet.u8()?);
        let current = self.body.take().unwrap_or(Body {
            position: [0.0; 3],
            velocity: [0.0; 2],
            yaw: 0.0,
            pitch: 0.0,
        });
        let relative = |flag: u8, base: f64| if flags & flag != 0 { base } else { 0.0 };
        let body = Body {
            velocity: [0.0; 2],
            position: std::array::from_fn(|axis| {
                target[axis] + relative(RELATIVE_AXES[axis], current.position[axis])
            }),
            yaw: yaw + relative(RELATIVE_YAW, f64::from(current.yaw)) as f32,
            pitch: pitch + relative(RELATIVE_PITCH, f64::from(current.pitch)) as f32,
        };
        let [x, y, z] = body.position;
        let confirmation = Writer::packet(serverbound::POSITION_LOOK)
            .f64(x)
            .f64(y)
            .f64(z)
            .f32(body.yaw)
            .f32(body.pitch)
            .bool(false);
        self.send(confirmation);
        self.body = Some(body);
        self.nudge = None;
        Some(())
    }

    fn confirm_transaction(&mut self, mut packet: Reader) -> Option<()> {
        let (window, action, accepted) = (packet.i8()?, packet.i16()?, packet.bool()?);
        if !accepted {
            let confirmation = Writer::packet(serverbound::TRANSACTION)
                .i8(window)
                .i16(action)
                .bool(true);
            self.send(confirmation);
        }
        Some(())
    }

    fn tick(&mut self) {
        let Some(body) = &mut self.body else {
            return;
        };
        let keys = self.nudge.as_mut().map_or(NO_KEYS, Nudge::press);
        self.nudge.take_if(|nudge| nudge.ticks_left == 0);
        if self.flying {
            body.fly(keys, self.fly_speed);
        }
        let moved = distance_squared(body.position, self.reported) > REPORT_DISTANCE_SQUARED
            || self.ticks_since_report >= POSITION_REFRESH_TICKS;
        self.ticks_since_report += 1;
        let packet = if moved {
            self.reported = body.position;
            self.ticks_since_report = 0;
            let [x, y, z] = body.position;
            Writer::packet(serverbound::POSITION).f64(x).f64(y).f64(z)
        } else {
            Writer::packet(serverbound::FLYING)
        };
        self.send(packet.bool(!self.flying));
    }
}

impl Body {
    fn fly(&mut self, [strafe, forward]: [f32; 2], fly_speed: f32) {
        let (strafe, forward) = (
            strafe * KEY_INPUT * fly_speed,
            forward * KEY_INPUT * fly_speed,
        );
        let (sin, cos) = self.yaw.to_radians().sin_cos();
        let push = [strafe * cos - forward * sin, forward * cos + strafe * sin];
        for ((axis, speed), push) in HORIZONTAL_AXES
            .into_iter()
            .zip(&mut self.velocity)
            .zip(push)
        {
            if speed.abs() < RESTING_SPEED {
                *speed = 0.0;
            }
            *speed += f64::from(push);
            self.position[axis] += *speed;
            *speed *= f64::from(AIR_FRICTION);
        }
    }
}

impl Hotbar {
    fn held(&self) -> &[u8] {
        self.slots[self.selected].as_deref().unwrap_or(&EMPTY_SLOT)
    }

    fn set_slot(&mut self, mut packet: Reader) -> Option<()> {
        let (window, slot) = (packet.i8()?, packet.i16()?);
        let (item, _) = split_slot(packet.rest())?;
        if window == PLAYER_WINDOW {
            self.store(usize::try_from(slot).ok()?, item);
        }
        Some(())
    }

    fn set_window(&mut self, mut packet: Reader) -> Option<()> {
        let (window, count) = (packet.i8()?, packet.i16()?);
        let mut rest = packet.rest();
        for slot in 0..usize::try_from(count).ok()? {
            let (item, tail) = split_slot(rest)?;
            if window == PLAYER_WINDOW {
                self.store(slot, item);
            }
            rest = tail;
        }
        Some(())
    }

    fn store(&mut self, slot: usize, item: &[u8]) {
        if let Some(stored) = slot
            .checked_sub(HOTBAR_FIRST_SLOT)
            .and_then(|index| self.slots.get_mut(index))
        {
            *stored = Some(item.to_vec());
        }
    }
}

impl Nudge {
    fn press(&mut self) -> [f32; 2] {
        self.ticks_left -= 1;
        self.keys
    }
}

fn distance_squared(from: [f64; 3], to: [f64; 3]) -> f64 {
    from.iter().zip(to).map(|(a, b)| (a - b).powi(2)).sum()
}

fn split_slot(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut reader = Reader::new(bytes);
    reader.slot()?;
    let consumed = bytes.len() - reader.rest().len();
    Some(bytes.split_at(consumed))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OBSERVED_SETBACK_STEPS: [f64; 4] = [0.166, 0.150, 0.137, 0.125];
    const OBSERVATION_ROUNDING: f64 = 0.002;

    fn resting() -> Body {
        Body {
            position: [0.0; 3],
            velocity: [0.0; 2],
            yaw: 0.0,
            pitch: 0.0,
        }
    }

    #[test]
    fn a_held_key_accelerates_along_the_facing_direction() {
        let mut body = resting();
        body.fly([0.0, 1.0], DEFAULT_FLY_SPEED);
        assert!((body.position[2] - 0.049).abs() < 1e-6);
        assert_eq!(body.position[0], 0.0);
    }

    #[test]
    fn coasting_decays_like_the_corrections_hypixel_sent_and_comes_to_rest() {
        let mut body = resting();
        body.velocity[1] = OBSERVED_SETBACK_STEPS[0];
        for expected in OBSERVED_SETBACK_STEPS {
            let before = body.position[2];
            body.fly(NO_KEYS, DEFAULT_FLY_SPEED);
            assert!((body.position[2] - before - expected).abs() < OBSERVATION_ROUNDING);
        }
        for _ in 0..100 {
            body.fly(NO_KEYS, DEFAULT_FLY_SPEED);
        }
        assert_eq!(body.velocity, [0.0, 0.0]);
    }
}
