pub const HANDOVER_MS: u32 = 5_000;
pub const MIN_JOIN_MS: u32 = 4_000;
pub const GAP_MARGIN_MS: u32 = 6_000;

const STARTUP_MS: u32 = 8_000;
const MIN_STRETCH_MS: u32 = 20_000;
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

pub fn choose_split(stretches: &[Stretch], duration_ms: u32, free_bots: u32) -> Option<Split> {
    let remaining: Vec<u32> = stretches
        .iter()
        .map(|stretch| stretch.remaining_ms(duration_ms))
        .collect();
    let (index, longest_ms) = remaining
        .iter()
        .copied()
        .enumerate()
        .max_by_key(|(_, remaining_ms)| *remaining_ms)?;
    let piece_ms = (1..=free_bots)
        .rev()
        .map(|helpers| earliest_finish(&remaining, helpers))
        .filter(|finish_ms| longest_ms > *finish_ms)
        .map(|finish_ms| {
            let sharing = 1 + (longest_ms - finish_ms).div_ceil(finish_ms - STARTUP_MS);
            (longest_ms - STARTUP_MS) / sharing
        })
        .find(|piece_ms| *piece_ms >= MIN_STRETCH_MS)?;
    let end = stretches[index].to_ms.unwrap_or(duration_ms);
    Some(Split {
        stretch: index,
        at_ms: end - piece_ms,
        to_ms: stretches[index].to_ms,
    })
}

fn earliest_finish(remaining: &[u32], helpers: u32) -> u32 {
    let longest_ms = remaining.iter().copied().max().unwrap_or(0);
    let (mut too_soon, mut soon_enough) = (STARTUP_MS, longest_ms.max(STARTUP_MS + 1));
    while soon_enough - too_soon > 1 {
        let finish_ms = too_soon + (soon_enough - too_soon) / 2;
        if helpers_needed(remaining, finish_ms) <= helpers {
            soon_enough = finish_ms;
        } else {
            too_soon = finish_ms;
        }
    }
    soon_enough
}

fn helpers_needed(remaining: &[u32], finish_ms: u32) -> u32 {
    let per_helper_ms = finish_ms - STARTUP_MS;
    remaining
        .iter()
        .filter(|remaining_ms| **remaining_ms > finish_ms)
        .map(|remaining_ms| (remaining_ms - finish_ms).div_ceil(per_helper_ms))
        .sum()
}

pub fn uncovered(pieces: &[Covered], duration_ms: u32) -> Vec<Gap> {
    let mut gaps = Vec::new();
    let mut reached = 0u32;
    for piece in sorted(pieces) {
        if piece.start_ms > reached.saturating_sub(MIN_JOIN_MS) {
            gaps.push(Gap {
                from_ms: reached.saturating_sub(GAP_MARGIN_MS),
                to_ms: Some(piece.start_ms + GAP_MARGIN_MS),
            });
        }
        reached = reached.max(piece.end_ms);
    }
    if reached + CLOCK_STEP_MS < duration_ms {
        gaps.push(Gap {
            from_ms: reached.saturating_sub(GAP_MARGIN_MS),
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
        let split = choose_split(&[playing(0, None, 100_000)], TEN_MINUTES, 1).unwrap();
        assert_eq!(
            split,
            Split {
                stretch: 0,
                at_ms: 354_000,
                to_ms: None,
            }
        );

        let halves = [
            playing(0, Some(354_000), 130_000),
            playing(354_000, None, 360_000),
        ];
        let second = choose_split(&halves, TEN_MINUTES, 1).unwrap();
        assert_eq!((second.stretch, second.to_ms), (1, None));
    }

    #[test]
    fn a_stretch_that_has_not_started_counts_from_after_its_start_up() {
        let waiting = Stretch {
            from_ms: 0,
            to_ms: None,
            position_ms: None,
        };
        let split = choose_split(&[waiting], TEN_MINUTES, 1).unwrap();
        assert_eq!(split.at_ms, (8_000 + TEN_MINUTES + 8_000) / 2);
    }

    #[test]
    fn a_bot_only_joins_when_both_halves_record_twenty_seconds() {
        let with_left =
            |left_ms| choose_split(&[playing(0, None, TEN_MINUTES - left_ms)], TEN_MINUTES, 1);
        assert_eq!(with_left(47_000), None);
        let split = with_left(48_000).unwrap();
        assert_eq!(TEN_MINUTES - split.at_ms, MIN_STRETCH_MS);
        assert_eq!(choose_split(&[], TEN_MINUTES, 1), None);
    }

    #[test]
    fn free_bots_share_a_stretch_evenly() {
        let mut stretches = vec![playing(0, None, 0)];
        for free_bots in (1..=4).rev() {
            let split = choose_split(&stretches, TEN_MINUTES, free_bots).unwrap();
            stretches[split.stretch].to_ms = Some(split.at_ms);
            stretches.push(playing(split.at_ms, split.to_ms, split.at_ms));
        }
        let mut starts: Vec<u32> = stretches.iter().map(|stretch| stretch.from_ms).collect();
        starts.sort_unstable();
        assert_eq!(starts, [0, 126_400, 244_800, 363_200, 481_600]);
    }

    #[test]
    fn a_late_bot_shortens_whichever_stretch_would_finish_last() {
        let uneven = [
            playing(0, Some(120_000), 100_000),
            playing(240_000, None, 250_000),
        ];
        let split = choose_split(&uneven, 360_000, 1).unwrap();
        assert_eq!((split.stretch, split.to_ms), (1, None));
        assert_eq!(split.at_ms, 309_000);

        let level = [
            playing(0, Some(100_000), 0),
            playing(100_000, None, 100_000),
        ];
        assert_eq!(choose_split(&level, 200_000, 1), None);
    }

    #[test]
    fn free_bots_split_every_long_stretch_not_only_the_longest() {
        let stretches = [
            playing(0, Some(300_000), 0),
            playing(300_000, None, 300_000),
        ];
        let split = choose_split(&stretches, TEN_MINUTES, 2).unwrap();
        assert_eq!(split.at_ms, (split.to_ms.unwrap_or(TEN_MINUTES)) - 146_000);
    }

    #[test]
    fn free_bots_beyond_what_fits_stay_out() {
        let split = choose_split(&[playing(0, None, 0)], 60_000, 9).unwrap();
        assert_eq!(split.at_ms, 34_000);
    }

    #[test]
    fn any_number_of_bots_may_share_a_replay() {
        let mut stretches = vec![playing(0, None, 0)];
        for free_bots in (1..=12).rev() {
            let split = choose_split(&stretches, TEN_MINUTES, free_bots).unwrap();
            stretches[split.stretch].to_ms = Some(split.at_ms);
            stretches.push(playing(split.at_ms, split.to_ms, split.at_ms));
        }
        assert_eq!(stretches.len(), 13);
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
                    from_ms: 194_000,
                    to_ms: Some(205_000)
                },
                Gap {
                    from_ms: 394_000,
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
