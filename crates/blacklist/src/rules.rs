use serde::Serialize;

const COLOR_RED: u32 = 0xFF0000;
const COLOR_ORANGE: u32 = 0xFFA500;
const COLOR_PURPLE: u32 = 0xAF00AF;
const COLOR_GRAY: u32 = 0xC0C0C0;
const MAX_TIMESTAMPS: usize = 10;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct TagDefinition {
    pub name: &'static str,
    pub display_name: &'static str,
    pub icon: &'static str,
    pub emote: &'static str,
    pub color: u32,
    pub score: f64,
    pub priority: u8,
}

pub static SNIPER: TagDefinition = TagDefinition {
    name: "sniper",
    display_name: "Sniper",
    icon: "mdi-alert-octagram",
    emote: "<:sniper:1332971069694279690>",
    color: COLOR_RED,
    score: 10.0,
    priority: 1,
};

pub static BLATANT_CHEATER: TagDefinition = TagDefinition {
    name: "blatant_cheater",
    display_name: "Blatant Cheater",
    icon: "mdi-alert-octagram",
    emote: "<:blatantcheater:1332971082507882576>",
    color: COLOR_ORANGE,
    score: 5.0,
    priority: 1,
};

pub static CLOSET_CHEATER: TagDefinition = TagDefinition {
    name: "closet_cheater",
    display_name: "Closet Cheater",
    icon: "mdi-alert-octagram-outline",
    emote: "<:closetcheater:1332971236275257404>",
    color: COLOR_ORANGE,
    score: 1.5,
    priority: 1,
};

pub static REPLAYS_NEEDED: TagDefinition = TagDefinition {
    name: "replays_needed",
    display_name: "Replays Needed",
    icon: "mdi-archive-alert-outline",
    emote: "<:replaysneeded:1529042313773322320>",
    color: COLOR_GRAY,
    score: 0.0,
    priority: 2,
};

pub static CAUTION: TagDefinition = TagDefinition {
    name: "caution",
    display_name: "Caution",
    icon: "mdi-alert-rhombus-outline",
    emote: "<:caution:1332971137851850833>",
    color: COLOR_ORANGE,
    score: 0.0,
    priority: 3,
};

pub static CONFIRMED_CHEATER: TagDefinition = TagDefinition {
    name: "confirmed_cheater",
    display_name: "Confirmed Cheater",
    icon: "mdi-alert-octagram-outline",
    emote: "<:confirmedcheater:1332971043324821606>",
    color: COLOR_PURPLE,
    score: 5.0,
    priority: 1,
};

static ALL_TAGS: &[&TagDefinition] = &[
    &SNIPER,
    &BLATANT_CHEATER,
    &CLOSET_CHEATER,
    &REPLAYS_NEEDED,
    &CAUTION,
    &CONFIRMED_CHEATER,
];

static USER_ADDABLE_TAGS: &[&TagDefinition] = &[
    &SNIPER,
    &BLATANT_CHEATER,
    &CLOSET_CHEATER,
    &REPLAYS_NEEDED,
    &CAUTION,
];

pub const EMOTE_TAG: &str = "<:tag:1332971211029876826>";
pub const EMOTE_ADDTAG: &str = "<:addtag:1332971194097598464>";
pub const EMOTE_EDITTAG: &str = "<:edittag:1332971160400560128>";
pub const EMOTE_REMOVETAG: &str = "<:removetag:1529042361806491689>";
pub const EMOTE_EVIDENCE: &str = "<:evidencefound:1529042287315783760>";
pub const EMOTE_NO_EVIDENCE: &str = "<:noevidence:1529042312582266941>";

pub fn lookup(name: &str) -> Option<&'static TagDefinition> {
    ALL_TAGS.iter().find(|t| t.name == name).copied()
}

pub fn all() -> &'static [&'static TagDefinition] {
    ALL_TAGS
}

pub fn user_addable() -> &'static [&'static TagDefinition] {
    USER_ADDABLE_TAGS
}

pub fn is_user_addable(name: &str) -> bool {
    USER_ADDABLE_TAGS.iter().any(|t| t.name == name)
}

pub fn priority_lane(tag_type: &str) -> Vec<String> {
    let priority = lookup(tag_type).map(|d| d.priority).unwrap_or(0);
    ALL_TAGS
        .iter()
        .filter(|d| d.priority == priority)
        .map(|d| d.name.to_string())
        .collect()
}

pub fn priority_lane_excluding(tag_type: &str, excluded: &str) -> Vec<String> {
    priority_lane(tag_type)
        .into_iter()
        .filter(|n| n != excluded)
        .collect()
}

#[derive(Debug, Clone)]
pub struct Replay {
    pub id: String,
    pub timestamp: Option<String>,
}

impl Replay {
    pub fn format_command(&self) -> String {
        match &self.timestamp {
            Some(ts) => format!("/replay {} {}", self.id, ts),
            None => format!("/replay {}", self.id),
        }
    }
}

pub fn parse_replay(input: &str) -> Option<Replay> {
    let words: Vec<&str> = input.trim().split_whitespace().collect();
    let id = words.iter().find(|w| is_dashed_uuid(w))?.to_string();
    let timestamp = words
        .iter()
        .find(|w| w.starts_with('#') && w.len() > 1)
        .map(|s| s.to_string());
    Some(Replay { id, timestamp })
}

pub fn parse_timestamps(input: &str) -> Option<Vec<u32>> {
    let mut seconds = input
        .split([',', ' '])
        .filter(|moment| !moment.is_empty())
        .map(parse_timestamp)
        .collect::<Option<Vec<u32>>>()?;
    seconds.sort_unstable();
    seconds.dedup();
    (seconds.len() <= MAX_TIMESTAMPS).then_some(seconds)
}

pub fn format_timestamps(seconds: &[u32]) -> String {
    let moments: Vec<String> = seconds
        .iter()
        .map(|moment| format!("{}:{:02}", moment / 60, moment % 60))
        .collect();
    moments.join(", ")
}

fn parse_timestamp(moment: &str) -> Option<u32> {
    let (minutes, seconds) = moment.split_once(':')?;
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(minutes) || minutes.len() > 3 || !digits(seconds) || seconds.len() != 2 {
        return None;
    }
    let seconds: u32 = seconds.parse().ok().filter(|seconds| *seconds < 60)?;
    Some(minutes.parse::<u32>().ok()? * 60 + seconds)
}

fn is_dashed_uuid(s: &str) -> bool {
    s.len() == 36 && {
        let parts: Vec<&str> = s.split('-').collect();
        parts.len() == 5
            && parts
                .iter()
                .zip([8, 4, 4, 4, 12])
                .all(|(part, len)| part.len() == len && part.chars().all(|c| c.is_ascii_hexdigit()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_all_tag_types() {
        for tag in ALL_TAGS {
            assert!(lookup(tag.name).is_some(), "lookup failed for {}", tag.name);
        }
    }

    #[test]
    fn timestamps_are_minutes_and_seconds_in_order() {
        assert_eq!(parse_timestamps("2:26, 00:32  2:26"), Some(vec![32, 146]));
        assert_eq!(parse_timestamps(""), Some(vec![]));
        assert_eq!(format_timestamps(&[32, 146, 3605]), "0:32, 2:26, 60:05");
        for unreadable in ["1:5", "1:60", "#9d303f9d", "7:48-7:58", "90", "1:2:03"] {
            assert_eq!(parse_timestamps(unreadable), None, "{unreadable}");
        }
        let many = vec!["0:01"; MAX_TIMESTAMPS + 1].join(",");
        assert_eq!(parse_timestamps(&many), Some(vec![1]));
    }

    #[test]
    fn lookup_unknown_returns_none() {
        assert!(lookup("nonexistent").is_none());
    }

    #[test]
    fn all_tags_have_unique_names() {
        let names: Vec<&str> = ALL_TAGS.iter().map(|t| t.name).collect();
        for (i, name) in names.iter().enumerate() {
            assert!(!names[i + 1..].contains(name), "duplicate tag name: {name}");
        }
    }
}
