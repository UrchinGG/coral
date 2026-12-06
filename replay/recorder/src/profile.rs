use serde_json::Value;

pub const MIN_NETWORK_LEVEL: f64 = 21.0;

const LEVEL_EXP_OFFSET: f64 = 30625.0;
const LEVEL_EXP_SCALE: f64 = 50.0;
const LEVEL_BASE: f64 = 2.5;
const MONTHLY_TOP_RANK: &str = "SUPERSTAR";
const NO_SPECIAL_RANK: &str = "NORMAL";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HypixelRank {
    None,
    Vip,
    VipPlus,
    Mvp,
    MvpPlus,
    MvpPlusPlus,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Profile {
    pub rank: HypixelRank,
    pub network_level: f64,
}

impl HypixelRank {
    pub fn as_str(self) -> &'static str {
        match self {
            HypixelRank::None => "none",
            HypixelRank::Vip => "vip",
            HypixelRank::VipPlus => "vip_plus",
            HypixelRank::Mvp => "mvp",
            HypixelRank::MvpPlus => "mvp_plus",
            HypixelRank::MvpPlusPlus => "mvp_plus_plus",
        }
    }
}

impl Profile {
    pub fn from_player(player: &Value) -> Profile {
        let text = |field: &str| player.get(field).and_then(Value::as_str);
        let special = text("rank").is_some_and(|rank| rank != NO_SPECIAL_RANK);
        let rank = if special || text("monthlyPackageRank") == Some(MONTHLY_TOP_RANK) {
            HypixelRank::MvpPlusPlus
        } else {
            match text("newPackageRank").or(text("packageRank")) {
                Some("MVP_PLUS") => HypixelRank::MvpPlus,
                Some("MVP") => HypixelRank::Mvp,
                Some("VIP_PLUS") => HypixelRank::VipPlus,
                Some("VIP") => HypixelRank::Vip,
                _ => HypixelRank::None,
            }
        };
        let experience = player
            .get("networkExp")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        Profile {
            rank,
            network_level: (2.0 * experience + LEVEL_EXP_OFFSET).sqrt() / LEVEL_EXP_SCALE
                - LEVEL_BASE,
        }
    }

    pub fn may_record(&self) -> bool {
        self.network_level >= MIN_NETWORK_LEVEL
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const EXP_FOR_LEVEL_21: f64 = 675_000.0;

    #[test]
    fn accounts_below_network_level_21_may_not_record() {
        let at = |experience: f64| Profile::from_player(&json!({ "networkExp": experience }));
        assert_eq!(at(0.0).network_level, 1.0);
        assert!(!at(0.0).may_record());
        assert!(!at(EXP_FOR_LEVEL_21 - 1.0).may_record());
        assert!(at(EXP_FOR_LEVEL_21).may_record());
        assert!(!Profile::from_player(&json!({})).may_record());
    }

    #[test]
    fn ranks_order_from_none_to_mvp_plus_plus() {
        let rank = |player: Value| Profile::from_player(&player).rank;
        assert_eq!(rank(json!({})), HypixelRank::None);
        assert_eq!(rank(json!({ "packageRank": "VIP" })), HypixelRank::Vip);
        assert_eq!(
            rank(json!({ "packageRank": "VIP", "newPackageRank": "MVP_PLUS" })),
            HypixelRank::MvpPlus
        );
        assert_eq!(
            rank(json!({ "newPackageRank": "MVP_PLUS", "monthlyPackageRank": "SUPERSTAR" })),
            HypixelRank::MvpPlusPlus
        );
        assert_eq!(
            rank(json!({ "rank": "NORMAL", "newPackageRank": "MVP" })),
            HypixelRank::Mvp
        );
        assert!(HypixelRank::Vip < HypixelRank::MvpPlus);
    }
}
