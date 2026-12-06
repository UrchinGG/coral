use crate::client::clientbound::TRANSACTION;
use crate::recorder::TimedPacket;

const STALL_MS: u32 = 400;
const BACKLOG_MS: u32 = 500;
const TICK_MS: u32 = 50;

pub fn spread_stalls(packets: &mut [TimedPacket]) {
    let mut index = 1;
    while index < packets.len() {
        let before_ms = packets[index - 1].time_ms;
        let stalled = packets[index].time_ms - before_ms >= STALL_MS;
        let backlog = stalled.then(|| backlog(&packets[index..], before_ms));
        let Some(Some((length, ticks))) = backlog else {
            index += 1;
            continue;
        };
        let caught_up_ms = packets[index + length - 1].time_ms;
        let mut tick = 1;
        for packet in &mut packets[index..index + length] {
            packet.time_ms = before_ms + (caught_up_ms - before_ms) * tick / ticks;
            if ends_tick(packet) {
                tick = (tick + 1).min(ticks);
            }
        }
        index += length;
    }
}

fn backlog(arriving: &[TimedPacket], before_ms: u32) -> Option<(usize, u32)> {
    let give_up_ms = arriving.first()?.time_ms + BACKLOG_MS;
    let mut ticks = 0;
    for (index, packet) in arriving.iter().enumerate() {
        if packet.time_ms >= give_up_ms {
            return None;
        }
        ticks += u32::from(ends_tick(packet));
        if (ticks + 1) * TICK_MS >= packet.time_ms - before_ms {
            return Some((index + 1, ticks));
        }
    }
    None
}

fn ends_tick(packet: &TimedPacket) -> bool {
    packet.data.first().copied().map(i32::from) == Some(TRANSACTION)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(time_ms: u32, id: u8) -> TimedPacket {
        TimedPacket {
            time_ms,
            data: vec![id],
        }
    }

    fn times(packets: &[TimedPacket]) -> Vec<u32> {
        packets.iter().map(|packet| packet.time_ms).collect()
    }

    #[test]
    fn ticks_that_arrive_late_after_a_stall_are_spread_over_it() {
        let moved = 0x15;
        let tick = TRANSACTION as u8;
        let mut packets = vec![packet(1_000, moved)];
        packets.extend((0..7).flat_map(|_| [packet(1_400, moved), packet(1_400, tick)]));
        packets.push(packet(1_450, moved));
        spread_stalls(&mut packets);
        let spread: Vec<u32> = (1..=7).flat_map(|tick| [tick; 2]).collect();
        let expected = spread.iter().map(|tick| 1_000 + 400 * tick / 7);
        assert_eq!(times(&packets[1..15]), expected.collect::<Vec<_>>());
        assert_eq!(packets[15].time_ms, 1_450);
    }

    #[test]
    fn a_quiet_spell_without_a_backlog_is_left_alone() {
        let mut packets = vec![
            packet(1_000, 0x15),
            packet(3_000, 0x15),
            packet(3_050, 0x32),
        ];
        spread_stalls(&mut packets);
        assert_eq!(times(&packets), [1_000, 3_000, 3_050]);
    }
}
