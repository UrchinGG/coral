use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use database::{MomentKind, ReplayMoment, ReplayPlayer, ReplaySummary};
use replay_file::Recording;
use replay_model::{Event, EventKind, Player, is_emoji};
use sha1::{Digest, Sha1};
use uuid::Builder;

const NPC_NAME_CHARS: usize = 10;
const ACCOUNT_UUID_VERSION: u128 = 4;
const UUID_VERSION_SHIFT: u32 = 76;
const UUID_VERSION_MASK: u128 = 0xf;
const BED_DESTRUCTION: &str = "BED DESTRUCTION > ";
const FINAL_KILL: &str = "FINAL KILL";
const DEATH_WORDS: [&str; 4] = ["was", "fell", "slipped", "be"];
const LATEST_VICTIM_START: usize = 2;
const UNDYED: &str = "White";
const TEAMS: [(u32, &str); 8] = [
    (0xFF5555, "Red"),
    (0x5555FF, "Blue"),
    (0x55FF55, "Green"),
    (0xFFFF55, "Yellow"),
    (0x55FFFF, "Aqua"),
    (0xFFFFFF, UNDYED),
    (0xFF55FF, "Pink"),
    (0x555555, "Gray"),
];

/// The skins Hypixel puts on nicked players, which the viewer reads from the same file.
static STOCK_NICK_SKINS: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let hashes: Vec<String> = serde_json::from_str(include_str!(
        "../../../web/sites/urchin/public/replay-assets/nick-skins.json"
    ))
    .expect("the stock nick skins are a list of hashes");
    hashes
        .iter()
        .map(|hash| hash.trim_start_matches('0').to_owned())
        .collect()
});

/// A death or a broken bed announced in chat, with players by their index.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Announced {
    Bed { team: String, by: Option<usize> },
    Final { victim: usize, by: Option<usize> },
    Kill { by: usize },
}

pub fn summarize(recording: &Recording) -> ReplaySummary {
    let replay = replay_model::build(recording);
    let teams = teams(&replay.players);
    let mut players: Vec<ReplayPlayer> = identities(&replay.players)
        .into_iter()
        .zip(&replay.players)
        .zip(teams)
        .map(|((identity, player), team)| ReplayPlayer {
            username: Some(player.username.clone()),
            team: team.map(str::to_owned),
            ..identity
        })
        .collect();
    let moments = tally(&replay.events, &replay.players, &mut players);
    let info = replay.info;
    ReplaySummary {
        game: info.game,
        mode: info.mode,
        map: info.map,
        played_at: info
            .date
            .zip(info.time)
            .and_then(|(date, time)| hypixel_time(&date, &time)),
        players,
        moments,
    }
}

/// Who each player is. A player's UUID comes from their skin, so everyone behind a stock nick skin
/// shares the UUID of its owner; those get a stand-in instead, as does anyone whose UUID is taken.
fn identities(players: &[Player]) -> Vec<ReplayPlayer> {
    let mut taken: HashSet<u128> = players
        .iter()
        .filter(|player| wears_own_skin(player))
        .map(|player| player.uuid)
        .collect();
    players
        .iter()
        .map(|player| {
            let own = wears_own_skin(player);
            let known = is_account(player.uuid)
                && !has_stock_skin(player)
                && (own || (!is_npc_name(&player.username) && taken.insert(player.uuid)));
            match known {
                true => ReplayPlayer {
                    uuid: format!("{:032x}", player.uuid),
                    real_name: player.skin_owner.clone().filter(|_| !own),
                    ..ReplayPlayer::default()
                },
                false => ReplayPlayer {
                    uuid: stand_in(&player.username),
                    unidentified: true,
                    ..ReplayPlayer::default()
                },
            }
        })
        .collect()
}

fn wears_own_skin(player: &Player) -> bool {
    !has_stock_skin(player)
        && player
            .skin_owner
            .as_ref()
            .is_none_or(|owner| owner.eq_ignore_ascii_case(&player.username))
}

fn has_stock_skin(player: &Player) -> bool {
    player
        .skin_hash
        .as_ref()
        .is_some_and(|hash| STOCK_NICK_SKINS.contains(hash.trim_start_matches('0')))
}

fn is_npc_name(name: &str) -> bool {
    name.len() == NPC_NAME_CHARS
        && name.contains(|letter: char| letter.is_ascii_digit())
        && name
            .chars()
            .all(|letter| matches!(letter, 'a'..='z' | '0'..='9'))
}

fn is_account(uuid: u128) -> bool {
    (uuid >> UUID_VERSION_SHIFT) & UUID_VERSION_MASK == ACCOUNT_UUID_VERSION
}

fn stand_in(name: &str) -> String {
    let digest = Sha1::digest(format!("nick:{}", name.to_ascii_lowercase()));
    let bytes = std::array::from_fn(|index| digest[index]);
    Builder::from_sha1_bytes(bytes)
        .into_uuid()
        .simple()
        .to_string()
}

/// A game without teams leaves everyone the undyed default, which is no team at all.
fn teams(players: &[Player]) -> Vec<Option<&'static str>> {
    let named: Vec<Option<&str>> = players
        .iter()
        .map(|player| {
            TEAMS
                .iter()
                .find(|(color, _)| *color == player.team_color)
                .map(|(_, name)| *name)
        })
        .collect();
    let teamless = named.iter().all(|team| *team == Some(UNDYED));
    match teamless {
        true => vec![None; players.len()],
        false => named,
    }
}

fn hypixel_time(date: &str, time: &str) -> Option<NaiveDateTime> {
    let day = NaiveDate::parse_from_str(date, "%m/%d/%Y").ok()?;
    let clock = NaiveTime::parse_from_str(time.split_whitespace().next()?, "%H:%M").ok()?;
    Some(day.and_time(clock))
}

/// Counts each player's kills, final kills and beds, and returns the beds and final kills in order.
fn tally(events: &[Event], roster: &[Player], players: &mut [ReplayPlayer]) -> Vec<ReplayMoment> {
    let names: Vec<String> = roster
        .iter()
        .map(|player| player.username.to_ascii_lowercase())
        .collect();
    let by_name: HashMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index))
        .collect();
    let mut moments = Vec::new();
    for event in events {
        let EventKind::Chat { text, .. } = &event.kind else {
            continue;
        };
        let Some(announced) = read(text, &names, &by_name) else {
            continue;
        };
        let name = |index: usize| roster[index].username.clone();
        let (by, kind) = match announced {
            Announced::Kill { by } => {
                players[by].kills += 1;
                continue;
            }
            Announced::Bed { team, by } => {
                if let Some(by) = by {
                    players[by].beds += 1;
                }
                (by, MomentKind::Bed { team })
            }
            Announced::Final { victim, by } => {
                if let Some(by) = by {
                    players[by].kills += 1;
                    players[by].finals += 1;
                }
                let victim = name(victim);
                (by, MomentKind::Final { victim })
            }
        };
        moments.push(ReplayMoment {
            at_ms: event.t,
            by: by.map(name),
            kind,
        });
    }
    moments
}

/// Reads a chat line the way the viewer's `events.ts` does, so both show the same events.
fn read(text: &str, names: &[String], by_name: &HashMap<&str, usize>) -> Option<Announced> {
    let shown: String = text.chars().filter(|shown| !is_emoji(*shown)).collect();
    let line = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    let mentions = mentions(&line, names);
    let last_but = |victim: Option<usize>| {
        mentions
            .iter()
            .rev()
            .map(|(_, player)| *player)
            .find(|player| Some(*player) != victim)
    };
    if let Some(rest) = line.strip_prefix(BED_DESTRUCTION)
        && let Some((team, rest)) = rest.split_once(' ')
        && rest.split(' ').next() == Some("Bed")
    {
        let by = last_but(None);
        let team = team.to_owned();
        return Some(Announced::Bed { team, by });
    }
    if line.trim_end_matches('!').ends_with(FINAL_KILL) {
        let victim = without_rank(&line).split(' ').next()?;
        let victim = *by_name.get(victim.to_ascii_lowercase().as_str())?;
        let by = last_but(Some(victim));
        return Some(Announced::Final { victim, by });
    }
    let (start, victim) = *mentions.first()?;
    let by = last_but(Some(victim))?;
    (start <= LATEST_VICTIM_START && tells_of_death(&line)).then_some(Announced::Kill { by })
}

fn without_rank(line: &str) -> &str {
    line.strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
        .map_or(line, |(_, rest)| rest)
}

fn tells_of_death(line: &str) -> bool {
    line.split(|letter: char| !is_name_letter(letter))
        .any(|word| {
            DEATH_WORDS
                .iter()
                .any(|death| word.eq_ignore_ascii_case(death))
        })
}

/// Where each player is named as a whole word, in the order of the line.
fn mentions(line: &str, names: &[String]) -> Vec<(usize, usize)> {
    let line = line.to_ascii_lowercase();
    let mut found: Vec<(usize, usize)> = names
        .iter()
        .enumerate()
        .filter(|(_, name)| !name.is_empty())
        .flat_map(|(player, name)| {
            let whole = |start: &usize| {
                !line[..*start].ends_with(is_name_letter)
                    && !line[start + name.len()..].starts_with(is_name_letter)
            };
            line.match_indices(name.as_str())
                .map(|(start, _)| start)
                .filter(whole)
                .map(|start| (start, player))
                .collect::<Vec<_>>()
        })
        .collect();
    found.sort_unstable();
    found
}

fn is_name_letter(letter: char) -> bool {
    letter.is_ascii_alphanumeric() || letter == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYERS: [&str; 3] = ["SadFish", "timothytim12353", "Fish"];
    const SAD_FISH: usize = 0;
    const TIMOTHY: usize = 1;

    fn read_line(line: &str) -> Option<Announced> {
        let names = PLAYERS.map(str::to_ascii_lowercase);
        let by_name = names
            .iter()
            .enumerate()
            .map(|(index, name)| (name.as_str(), index))
            .collect();
        read(line, &names, &by_name)
    }

    #[test]
    fn a_broken_bed_belongs_to_the_player_named_last() {
        let bed = |team: &str, by| {
            let team = team.to_owned();
            Some(Announced::Bed { team, by })
        };
        assert_eq!(
            read_line("BED DESTRUCTION > Blue Bed was contaminated by SadFish!"),
            bed("Blue", Some(SAD_FISH))
        );
        assert_eq!(
            read_line(" BED DESTRUCTION >  Red Bed was bed #9,083 destroyed by someone!"),
            bed("Red", None)
        );
    }

    #[test]
    fn a_final_kill_names_the_victim_first() {
        let by = |by| {
            Some(Announced::Final {
                victim: TIMOTHY,
                by,
            })
        };
        assert_eq!(
            read_line("timothytim12353 was too shy to meet SadFish. FINAL KILL!"),
            by(Some(SAD_FISH))
        );
        assert_eq!(
            read_line("timothytim12353 was SadFish's final #14,989. FINAL KILL!"),
            by(Some(SAD_FISH))
        );
        assert_eq!(
            read_line("[MVP+] timothytim12353 fell into the void. FINAL KILL!"),
            by(None)
        );
        assert_eq!(read_line("Stranger fell into the void. FINAL KILL!"), None);
    }

    #[test]
    fn a_kill_needs_a_death_and_a_killer() {
        assert_eq!(
            read_line("timothytim12353 was knocked into the void by SadFish."),
            Some(Announced::Kill { by: SAD_FISH })
        );
        assert_eq!(read_line("timothytim12353 fell into the void."), None);
        assert_eq!(read_line("SadFish greets timothytim12353"), None);
        assert_eq!(read_line("Guild > Rindolph left."), None);
    }

    #[test]
    fn a_final_kill_counts_as_a_kill_too() {
        let roster = PLAYERS.map(|name| Player {
            username: name.to_owned(),
            ..Player::default()
        });
        let events = [
            "Fish was killed by SadFish.",
            "timothytim12353 was killed by SadFish. FINAL KILL!",
        ]
        .map(|text| Event {
            t: 0,
            kind: EventKind::Chat {
                text: text.to_owned(),
                segments: Vec::new(),
            },
        });
        let mut players = vec![ReplayPlayer::default(); PLAYERS.len()];

        assert_eq!(tally(&events, &roster, &mut players).len(), 1);
        let scorer = &players[SAD_FISH];
        assert_eq!((scorer.kills, scorer.finals), (2, 1));
    }

    #[test]
    fn a_nick_is_never_taken_for_the_owner_of_its_skin() {
        const STOCK_OWNER: u128 = 0x93c7f2e11863497588a6eb4c50b4adfb;
        const NOTCH: u128 = 0x069a79f444e94726a5befca90e38aaf5;
        let stock = STOCK_NICK_SKINS.iter().next().unwrap();
        let player = |username: &str, uuid, owner: &str, skin: &str| Player {
            username: username.to_owned(),
            uuid,
            skin_owner: Some(owner.to_owned()),
            skin_hash: Some(skin.to_owned()),
            ..Player::default()
        };
        let [first, second, seen_through, notch, copy] = identities(&[
            player("SadFish", STOCK_OWNER, "Tactful", &format!("0{stock}")),
            player("goldencrimson", STOCK_OWNER, "Tactful", stock),
            player("only_ali", 0x4000_8000_0000_0000_0001, "ColbyBeeee", "ab"),
            player("Notch", NOTCH, "Notch", "cd"),
            player("Fan", NOTCH, "Notch", "cd"),
        ])
        .try_into()
        .unwrap();

        assert!(first.unidentified && second.unidentified && copy.unidentified);
        assert_ne!(first.uuid, second.uuid);
        assert_eq!(first.real_name, None);
        assert!(!is_account(u128::from_str_radix(&first.uuid, 16).unwrap()));
        assert!(!seen_through.unidentified);
        assert_eq!(seen_through.real_name.as_deref(), Some("ColbyBeeee"));
        assert_eq!(notch.uuid, format!("{NOTCH:032x}"));
        assert_eq!((notch.unidentified, notch.real_name), (false, None));
    }

    #[test]
    fn hypixel_dates_are_read_from_the_sidebar() {
        let read = |date, time| hypixel_time(date, time).map(|at| at.to_string());
        assert_eq!(
            read("05/23/2026", "00:56 (EST)").as_deref(),
            Some("2026-05-23 00:56:00")
        );
        assert_eq!(read("23.05.2026", "00:56"), None);
        assert_eq!(read("05/23/2026", ""), None);
    }

    #[test]
    fn a_game_without_team_colors_has_no_teams() {
        let player = |team_color| Player {
            team_color,
            ..Player::default()
        };
        assert_eq!(teams(&[player(0xFFFFFF), player(0xFFFFFF)]), [None, None]);
        assert_eq!(
            teams(&[player(0xFFFFFF), player(0xFF5555), player(0x123456)]),
            [Some("White"), Some("Red"), None]
        );
    }
}
