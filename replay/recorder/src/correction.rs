pub const TIMEOUT_MS: u64 = 8_000;

const QUIET_MS: u64 = 1_000;
pub const WINDOW_MS: u64 = 500;
pub const TELEPORTS: u32 = 30;

#[derive(Default)]
pub struct Correction {
    window_began_ms: u64,
    teleports: u32,
}

impl Correction {
    pub fn teleport(&mut self, since_landing_ms: u64) -> bool {
        if since_landing_ms < QUIET_MS {
            return false;
        }
        if since_landing_ms > self.window_began_ms + WINDOW_MS {
            (self.window_began_ms, self.teleports) = (since_landing_ms, 0);
        }
        self.teleports += 1;
        self.teleports >= TELEPORTS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thirty_teleports_in_half_a_second_after_the_first_second_are_the_burst() {
        let mut correction = Correction::default();
        assert!((0..TELEPORTS).all(|_| !correction.teleport(QUIET_MS - 1)));
        assert!((1..TELEPORTS).all(|_| !correction.teleport(3_000)));
        assert!((1..TELEPORTS).all(|_| !correction.teleport(3_000 + WINDOW_MS + 1)));
        assert!(correction.teleport(3_000 + 2 * WINDOW_MS));
    }
}
