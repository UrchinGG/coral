//! Discord's Collapsible component, which serenity can't build or read yet.
//!
//! Keep collapsibles at the top level of a message. Serenity skips a component it doesn't know
//! there, but inside a container it rejects the whole message, so every button on it would stop
//! working.

use anyhow::Result;
use serde::Serialize;
use serenity::all::*;

const COLLAPSIBLE: u8 = 24;
const NEW_MESSAGE: u8 = 4;
const UPDATE_MESSAGE: u8 = 7;

#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum ViewComponent {
    Standard(CreateComponent<'static>),
    Collapsible(Collapsible),
}

pub type View = Vec<ViewComponent>;

impl From<CreateComponent<'static>> for ViewComponent {
    fn from(component: CreateComponent<'static>) -> Self {
        Self::Standard(component)
    }
}

/// Up to 10 items that each reader opens and closes for themselves. The components inside count
/// toward the message's limit of 40.
#[derive(Clone, Debug, Serialize)]
pub struct Collapsible {
    #[serde(rename = "type")]
    kind: u8,
    items: Vec<Item>,
}

/// The label and description are plain text of up to 100 characters each.
#[derive(Clone, Debug, Serialize)]
pub struct Item {
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    expanded: bool,
    components: Vec<CreateContainerComponent<'static>>,
}

pub fn collapsible(items: Vec<Item>) -> ViewComponent {
    ViewComponent::Collapsible(Collapsible {
        kind: COLLAPSIBLE,
        items,
    })
}

impl Item {
    pub fn new(
        label: impl Into<String>,
        components: Vec<CreateContainerComponent<'static>>,
    ) -> Self {
        Self {
            label: label.into(),
            description: None,
            expanded: false,
            components,
        }
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn expanded(mut self) -> Self {
        self.expanded = true;
        self
    }
}

#[derive(Serialize)]
struct Response<'a> {
    #[serde(rename = "type")]
    kind: u8,
    data: Message<'a>,
}

#[derive(Serialize)]
struct Message<'a> {
    flags: MessageFlags,
    allowed_mentions: CreateAllowedMentions<'static>,
    components: &'a [ViewComponent],
    attachments: Vec<Attachment>,
}

#[derive(Serialize)]
struct Attachment {
    id: usize,
    filename: String,
}

impl<'a> Message<'a> {
    fn new(view: &'a [ViewComponent], files: &[CreateAttachment<'_>]) -> Self {
        Self {
            flags: MessageFlags::IS_COMPONENTS_V2,
            allowed_mentions: CreateAllowedMentions::new(),
            components: view,
            attachments: files
                .iter()
                .enumerate()
                .map(|(id, file)| Attachment {
                    id,
                    filename: file.filename.to_string(),
                })
                .collect(),
        }
    }
}

/// Replies to a command with a view only the person who ran it can see.
pub async fn reply_privately(
    ctx: &Context,
    command: &CommandInteraction,
    view: &[ViewComponent],
    files: Vec<CreateAttachment<'static>>,
) -> Result<()> {
    let mut data = Message::new(view, &files);
    data.flags |= MessageFlags::EPHEMERAL;
    let response = Response {
        kind: NEW_MESSAGE,
        data,
    };
    ctx.http
        .create_interaction_response(command.id, &command.token, &response, files)
        .await?;
    Ok(())
}

/// Replaces the message a button is on, including its files.
pub async fn update_message(
    ctx: &Context,
    component: &ComponentInteraction,
    view: &[ViewComponent],
    files: Vec<CreateAttachment<'static>>,
) -> Result<()> {
    let response = Response {
        kind: UPDATE_MESSAGE,
        data: Message::new(view, &files),
    };
    ctx.http
        .create_interaction_response(component.id, &component.token, &response, files)
        .await?;
    Ok(())
}

/// Fills in the reply to a deferred command.
pub async fn edit_reply(
    ctx: &Context,
    command: &CommandInteraction,
    view: &[ViewComponent],
) -> Result<()> {
    ctx.http
        .edit_original_interaction_response(&command.token, &Message::new(view, &[]), Vec::new())
        .await?;
    Ok(())
}

/// Checks a view against Discord's limits, and that serenity can read the message back.
#[cfg(test)]
pub fn assert_sendable(view: &[ViewComponent]) {
    fn count(value: &serde_json::Value) -> usize {
        let nested = |key: &str| {
            value[key]
                .as_array()
                .map_or(0, |list| list.iter().map(count).sum())
        };
        usize::from(value.get("type").is_some())
            + nested("components")
            + if value["type"] == COLLAPSIBLE {
                nested("items")
            } else {
                0
            }
            + value.get("accessory").map_or(0, count)
    }

    for component in view {
        let ViewComponent::Collapsible(collapsible) = component else {
            continue;
        };
        assert!((1..=10).contains(&collapsible.items.len()));
        for item in &collapsible.items {
            assert!((1..=100).contains(&item.label.chars().count()));
            if let Some(description) = &item.description {
                assert!((1..=100).contains(&description.chars().count()));
            }
            assert!(!item.components.is_empty());
        }
    }
    let json = serde_json::to_value(view).unwrap();
    let total: usize = json.as_array().unwrap().iter().map(count).sum();
    assert!(total <= 40, "{total} components");
    let read: Vec<Component> = serde_json::from_str(&json.to_string()).unwrap();
    assert_eq!(read.len(), view.len());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::text;
    use serde_json::json;

    #[test]
    fn a_collapsible_matches_discords_format() {
        let view = vec![
            CreateComponent::TextDisplay(CreateTextDisplay::new("Title")).into(),
            collapsible(vec![
                Item::new("Open", vec![text("a")]).expanded(),
                Item::new("Closed", vec![text("b")]).description("More"),
            ]),
        ];
        let files = [CreateAttachment::bytes(&b"x"[..], "guide.gif")];
        assert_eq!(
            serde_json::to_value(Response {
                kind: NEW_MESSAGE,
                data: Message::new(&view, &files),
            })
            .unwrap(),
            json!({
                "type": 4,
                "data": {
                    "flags": 32768,
                    "allowed_mentions": serde_json::to_value(CreateAllowedMentions::new()).unwrap(),
                    "components": [
                        {"type": 10, "content": "Title"},
                        {"type": 24, "items": [
                            {
                                "label": "Open",
                                "expanded": true,
                                "components": [{"type": 10, "content": "a"}]
                            },
                            {
                                "label": "Closed",
                                "description": "More",
                                "expanded": false,
                                "components": [{"type": 10, "content": "b"}]
                            }
                        ]}
                    ],
                    "attachments": [{"id": 0, "filename": "guide.gif"}]
                }
            })
        );
        assert_sendable(&view);
    }

    #[test]
    fn serenity_still_rejects_a_collapsible_inside_a_container() {
        let nested = json!([{"type": 17, "components": [{"type": 24, "items": []}]}]);
        assert!(
            serde_json::from_str::<Vec<Component>>(&nested.to_string()).is_err(),
            "serenity reads nested collapsibles now, so they can move into containers"
        );
    }
}
