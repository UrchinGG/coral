pub const MAX_BOTS_PER_REPLAY: usize = 4;
pub const OVERLAP_MS: u32 = 10_000;
pub const MIN_JOIN_MS: u32 = 3_000;

const STARTUP_MS: u32 = 8_000;
const MIN_SPLIT_MS: u32 = 60_000;
const CLOCK_STEP_MS: u32 = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stretch {
    pub from_ms: u32,
    pub to_ms: Option<u32>,
    pub position_ms: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Split {
    pub stretch: usize,
    pub at_ms: u32,
    pub from_ms: u32,
    pub to_ms: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Covered {
    pub start_ms: u32,
    pub end_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    pub from_ms: u32,
    pub to_ms: Option<u32>,
}

impl Stretch {
    fn position(&self) -> u32 {
        self.position_ms.unwrap_or(self.from_ms + STARTUP_MS)
    }

    pub fn remaining_ms(&self, duration_ms: u32) -> u32 {
        self.to_ms
            .unwrap_or(duration_ms)
            .saturating_sub(self.position())
    }
}

pub fn choose_split(stretches: &[Stretch], duration_ms: u32) -> Option<Split> {
    if stretches.len() >= MAX_BOTS_PER_REPLAY {
        return None;
    }
    let (index, longest) = stretches
        .iter()
        .enumerate()
        .filter(|(_, stretch)| stretch.remaining_ms(duration_ms) >= MIN_SPLIT_MS)
        .max_by_key(|(_, stretch)| stretch.remaining_ms(duration_ms))?;
    let end = longest.to_ms.unwrap_or(duration_ms);
    let at_ms = (longest.position() + end + STARTUP_MS) / 2;
    let from_ms = at_ms.checked_sub(OVERLAP_MS)?;
    if from_ms <= longest.position() || at_ms + OVERLAP_MS >= end {
        return None;
    }
    Some(Split {
        stretch: index,
        at_ms,
        from_ms,
        to_ms: longest.to_ms,
    })
}

pub fn uncovered(pieces: &[Covered], duration_ms: u32) -> Vec<Gap> {
    let mut gaps = Vec::new();
    let mut reached = 0u32;
    for piece in sorted(pieces) {
        if piece.start_ms > reached.saturating_sub(MIN_JOIN_MS) {
            gaps.push(Gap {
                from_ms: reached.saturating_sub(MIN_JOIN_MS),
                to_ms: Some(piece.start_ms + MIN_JOIN_MS),
            });
        }
        reached = reached.max(piece.end_ms);
    }
    if reached + CLOCK_STEP_MS < duration_ms {
        gaps.push(Gap {
            from_ms: reached.saturating_sub(MIN_JOIN_MS),
            to_ms: None,
        });
    }
    gaps
}

pub fn chain(pieces: &[Covered]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..pieces.len()).collect();
    order.sort_by_key(|index| (pieces[*index].start_ms, u32::MAX - pieces[*index].end_ms));
    let mut chain: Vec<usize> = Vec::new();
    for index in order {
        let adds = chain
            .last()
            .is_none_or(|last| pieces[index].end_ms > pieces[*last].end_ms);
        if adds {
            chain.push(index);
        }
    }
    chain
}

fn sorted(pieces: &[Covered]) -> Vec<Covered> {
    let mut sorted = pieces.to_vec();
    sorted.sort_by_key(|piece| piece.start_ms);
    sorted
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEN_MINUTES: u32 = 600_000;

    fn playing(from_ms: u32, to_ms: Option<u32>, position_ms: u32) -> Stretch {
        Stretch {
            from_ms,
            to_ms,
            position_ms: Some(position_ms),
        }
    }

    #[test]
    fn a_free_bot_takes_the_back_half_of_the_longest_stretch() {
        let split = choose_split(&[playing(0, None, 100_000)], TEN_MINUTES).unwrap();
        assert_eq!(
            split,
            Split {
                stretch: 0,
                at_ms: 354_000,
                from_ms: 344_000,
                to_ms: None,
            }
        );

        let halves = [
            playing(0, Some(354_000), 110_000),
            playing(344_000, None, 350_000),
        ];
        let second = choose_split(&halves, TEN_MINUTES).unwrap();
        assert_eq!((second.stretch, second.to_ms), (1, None));
    }

    #[test]
    fn a_stretch_that_has_not_started_counts_from_after_its_start_up() {
        let waiting = Stretch {
            from_ms: 0,
            to_ms: None,
            position_ms: None,
        };
        let split = choose_split(&[waiting], TEN_MINUTES).unwrap();
        assert_eq!(split.at_ms, (8_000 + TEN_MINUTES + 8_000) / 2);
    }

    #[test]
    fn short_remainders_and_full_replays_are_not_split() {
        assert_eq!(
            choose_split(&[playing(0, None, 550_000)], TEN_MINUTES),
            None
        );
        let four = [playing(0, None, 0); MAX_BOTS_PER_REPLAY];
        assert_eq!(choose_split(&four, TEN_MINUTES), None);
    }

    #[test]
    fn pieces_must_overlap_to_cover_the_replay() {
        let piece = |start_ms, end_ms| Covered { start_ms, end_ms };
        let joined = [piece(0, 310_000), piece(300_000, 599_500)];
        assert_eq!(uncovered(&joined, TEN_MINUTES), []);

        let apart = [piece(0, 200_000), piece(199_000, 400_000)];
        assert_eq!(
            uncovered(&apart, TEN_MINUTES),
            [
                Gap {
                    from_ms: 197_000,
                    to_ms: Some(202_000)
                },
                Gap {
                    from_ms: 397_000,
                    to_ms: None
                },
            ]
        );
    }

    #[test]
    fn the_chain_drops_pieces_inside_another() {
        let piece = |start_ms, end_ms| Covered { start_ms, end_ms };
        let pieces = [
            piece(300_000, 600_000),
            piece(0, 310_000),
            piece(100_000, 200_000),
        ];
        assert_eq!(chain(&pieces), [1, 0]);
    }
}
