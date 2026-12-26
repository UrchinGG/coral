//! The forms behind Edit and New Tag in `/tag manage`.

use blacklist::TagDefinition;
use database::PlayerEvent;
use serenity::all::*;

use crate::interact;

pub const REPLAYS_NEEDED: &str = "replays_needed";
const CONFIRMED_CHEATER: &str = "confirmed_cheater";
const REASON_MAX_CHARS: u16 = 120;
const DEFAULT_DAYS: &str = "14";

const TYPE_FIELD: &str = "type";
const REASON_FIELD: &str = "reason";
const DAYS_FIELD: &str = "days";
const USERNAME_FIELD: &str = "username";
const SHOWN: &str = "shown";
const HIDDEN: &str = "hidden";

const NO_REASON_NEEDED: &str = "Not needed for Replays Needed";
const MISSING_REASON: &str = "Enter a reason for this tag type";
const UNREADABLE_DAYS: &str = "Enter the days as a whole number from 0 to 999";
const UNAVAILABLE_TYPE: &str = "That tag type can't be chosen here";

#[derive(Debug, PartialEq, Eq)]
pub struct TagEdit {
    pub tag_type: String,
    pub reason: String,
    pub hide: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NewTag {
    pub tag_type: String,
    pub reason: String,
    /// Days until it expires, or `None` for a permanent tag.
    pub days: Option<i64>,
    pub hide: bool,
}

#[derive(Debug, Default)]
pub struct Answers {
    tag_type: String,
    reason: String,
    days: String,
    hide: Option<bool>,
}

impl Answers {
    pub fn read(components: &[Component]) -> Self {
        let value = |field| {
            interact::extract_modal_value(components, field)
                .trim()
                .to_string()
        };
        Self {
            tag_type: interact::extract_modal_choice(components, TYPE_FIELD).unwrap_or_default(),
            reason: value(REASON_FIELD),
            days: value(DAYS_FIELD),
            hide: interact::extract_modal_choice(components, USERNAME_FIELD).map(|v| v == HIDDEN),
        }
    }

    pub fn into_edit(self, tag: &PlayerEvent) -> Result<TagEdit, &'static str> {
        let current = tag.tag_type.as_deref().unwrap_or_default();
        if !edit_types(current).any(|def| def.name == self.tag_type) {
            return Err(UNAVAILABLE_TYPE);
        }
        let reason = if self.tag_type == REPLAYS_NEEDED {
            tag.reason.clone().unwrap_or_default()
        } else if self.reason.is_empty() {
            return Err(MISSING_REASON);
        } else {
            self.reason
        };
        Ok(TagEdit {
            tag_type: self.tag_type,
            reason,
            hide: self.hide.unwrap_or(tag.hide_username.unwrap_or(false)),
        })
    }

    pub fn into_new(self) -> Result<NewTag, &'static str> {
        if !new_types().any(|def| def.name == self.tag_type) {
            return Err(UNAVAILABLE_TYPE);
        }
        let (reason, days) = if self.tag_type == REPLAYS_NEEDED {
            let days: u16 = self.days.parse().map_err(|_| UNREADABLE_DAYS)?;
            (String::new(), (days > 0).then_some(i64::from(days)))
        } else if self.reason.is_empty() {
            return Err(MISSING_REASON);
        } else {
            (self.reason, None)
        };
        Ok(NewTag {
            tag_type: self.tag_type,
            reason,
            days,
            hide: self.hide.unwrap_or(false),
        })
    }
}

/// `own` is whether the person editing is the one who added the tag.
pub fn edit_form(custom_id: String, tag: &PlayerEvent, own: bool) -> CreateModal<'static> {
    let current = tag.tag_type.as_deref().unwrap_or_default();
    let from_replays_needed = current == REPLAYS_NEEDED;
    let mut reason = CreateLabel::input_text(
        "Reason",
        reason_input(tag.reason.as_deref().unwrap_or_default()).required(!from_replays_needed),
    );
    if from_replays_needed {
        reason = reason.description(NO_REASON_NEEDED);
    }
    let mut fields = vec![
        interact::tag_type_field(TYPE_FIELD, edit_types(current), Some(current)),
        CreateModalComponent::Label(reason),
    ];
    if tag.author.is_some() {
        let label = if own {
            "Your username"
        } else {
            "Username of whoever added it"
        };
        fields.push(username_field(label, tag.hide_username.unwrap_or(false)));
    }
    CreateModal::new(custom_id, "Edit Tag").components(fields)
}

pub fn new_form(custom_id: String) -> CreateModal<'static> {
    let days = CreateInputText::new(InputTextStyle::Short, DAYS_FIELD)
        .value(DEFAULT_DAYS)
        .max_length(3)
        .required(false);
    CreateModal::new(custom_id, "New Tag").components(vec![
        interact::tag_type_field(TYPE_FIELD, new_types(), None),
        CreateModalComponent::Label(
            CreateLabel::input_text("Reason", reason_input("").required(false))
                .description(NO_REASON_NEEDED),
        ),
        CreateModalComponent::Label(
            CreateLabel::input_text("Expires in (days)", days)
                .description("Replays Needed only. 0 means it never expires"),
        ),
        username_field("Your username", false),
    ])
}

fn new_types() -> impl Iterator<Item = &'static TagDefinition> {
    blacklist::all()
        .iter()
        .copied()
        .filter(|def| def.name != CONFIRMED_CHEATER)
}

fn edit_types(current: &str) -> impl Iterator<Item = &'static TagDefinition> {
    blacklist::all().iter().copied().filter(move |def| {
        def.name == current || (def.name != REPLAYS_NEEDED && def.name != CONFIRMED_CHEATER)
    })
}

fn reason_input(value: &str) -> CreateInputText<'static> {
    // A longer reason from elsewhere must still open, since Discord refuses a value over the limit.
    let length = u16::try_from(value.encode_utf16().count()).unwrap_or(REASON_MAX_CHARS);
    let input = CreateInputText::new(InputTextStyle::Paragraph, REASON_FIELD)
        .placeholder("Reason for this tag")
        .max_length(REASON_MAX_CHARS.max(length));
    if value.is_empty() {
        input
    } else {
        input.value(value.to_string())
    }
}

fn username_field(label: &'static str, hidden: bool) -> CreateModalComponent<'static> {
    let options = vec![
        CreateSelectMenuOption::new("Shown on the tag", SHOWN).default_selection(!hidden),
        CreateSelectMenuOption::new("Hidden", HIDDEN).default_selection(hidden),
    ];
    CreateModalComponent::Label(CreateLabel::select_menu(
        label,
        CreateSelectMenu::new(
            USERNAME_FIELD,
            CreateSelectMenuKind::String {
                options: options.into(),
            },
        ),
    ))
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    fn tag(tag_type: &str, reason: &str) -> PlayerEvent {
        PlayerEvent {
            id: 1,
            uuid: "uuid".into(),
            kind: "tag_set".into(),
            tag_type: Some(tag_type.into()),
            reason: Some(reason.into()),
            hide_username: Some(true),
            expires_at: None,
            reviewed_by: None,
            author: Some(1),
            displaced_author: None,
            ts: Utc::now(),
        }
    }

    fn answers(tag_type: &str, reason: &str, days: &str) -> Answers {
        Answers {
            tag_type: tag_type.into(),
            reason: reason.into(),
            days: days.into(),
            hide: None,
        }
    }

    #[test]
    fn edit_offers_the_current_type_but_no_unassignable_ones() {
        let names = |current| edit_types(current).map(|def| def.name).collect::<Vec<_>>();
        assert!(names("sniper").contains(&"sniper"));
        assert!(!names("sniper").contains(&REPLAYS_NEEDED));
        assert!(!names("sniper").contains(&CONFIRMED_CHEATER));
        assert!(names(CONFIRMED_CHEATER).contains(&CONFIRMED_CHEATER));
        assert!(names(REPLAYS_NEEDED).contains(&"blatant_cheater"));
    }

    #[test]
    fn an_edit_keeps_the_username_setting_it_was_not_asked_about() {
        let edit = answers("sniper", "new", "").into_edit(&tag("sniper", "old"));
        assert!(edit.unwrap().hide);
    }

    #[test]
    fn leaving_replays_needed_takes_a_reason_and_staying_does_not() {
        let tag = tag(REPLAYS_NEEDED, "");
        assert_eq!(
            answers("sniper", "", "").into_edit(&tag),
            Err(MISSING_REASON)
        );
        let kept = answers(REPLAYS_NEEDED, "ignored", "").into_edit(&tag);
        assert_eq!(kept.unwrap().reason, "");
    }

    #[test]
    fn an_edit_cannot_pick_a_type_the_form_did_not_offer() {
        let edit = answers(CONFIRMED_CHEATER, "x", "").into_edit(&tag("sniper", "old"));
        assert_eq!(edit, Err(UNAVAILABLE_TYPE));
        assert_eq!(
            answers(CONFIRMED_CHEATER, "x", "").into_new(),
            Err(UNAVAILABLE_TYPE)
        );
    }

    #[test]
    fn days_only_matter_for_replays_needed() {
        let days = |input| {
            answers(REPLAYS_NEEDED, "", input)
                .into_new()
                .map(|t| t.days)
        };
        assert_eq!(days("14"), Ok(Some(14)));
        assert_eq!(days("0"), Ok(None));
        for input in ["", "-3", "soon"] {
            assert_eq!(days(input), Err(UNREADABLE_DAYS));
        }
        let sniper = answers("sniper", "x", "soon").into_new().unwrap();
        assert_eq!(sniper.days, None);
        assert_eq!(answers("sniper", "", "").into_new(), Err(MISSING_REASON));
    }

    #[test]
    fn a_long_existing_reason_still_fits_its_field() {
        let form = edit_form("id".into(), &tag("sniper", &"a".repeat(300)), true);
        let json = serde_json::to_value(form).unwrap();
        assert_eq!(json["components"][1]["component"]["max_length"], 300);
    }
}
