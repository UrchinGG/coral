use serde_json::Value;
use serenity::all::*;
use serenity::http::{LightMethod, Request, Route};

const MEDIA_GALLERY: u64 = 12;
const THUMBNAIL: u64 = 11;
const COLLAPSIBLE: u64 = 24;
const LOADING_FAILED: u64 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageMedia {
    pub attachment_id: AttachmentId,
    pub filename: String,
    pub url: String,
    pub in_gallery: bool,
    pub loading_state: Option<u64>,
}

impl MessageMedia {
    pub fn failed_to_load(&self) -> bool {
        self.loading_state == Some(LOADING_FAILED)
    }
}

#[derive(Debug)]
pub enum MediaReadError {
    Http(serenity::Error),
    MissingAttachmentId(String),
}

impl std::fmt::Display for MediaReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(e) => write!(f, "could not fetch message: {e}"),
            Self::MissingAttachmentId(url) => write!(f, "media item has no attachment id: {url}"),
        }
    }
}

impl std::error::Error for MediaReadError {}

pub async fn message_media(
    http: &Http,
    channel_id: GenericChannelId,
    message_id: MessageId,
) -> Result<Vec<MessageMedia>, MediaReadError> {
    let raw: Value = http
        .fire(Request::new(
            Route::ChannelMessage {
                channel_id,
                message_id,
            },
            LightMethod::Get,
        ))
        .await
        .map_err(MediaReadError::Http)?;
    media_from_components(raw.get("components").unwrap_or(&Value::Null))
}

pub fn media_from_components(components: &Value) -> Result<Vec<MessageMedia>, MediaReadError> {
    let mut found = Vec::new();
    for component in components.as_array().into_iter().flatten() {
        collect_media(component, &mut found)?;
    }
    Ok(found)
}

fn collect_media(component: &Value, found: &mut Vec<MessageMedia>) -> Result<(), MediaReadError> {
    match component.get("type").and_then(Value::as_u64) {
        Some(MEDIA_GALLERY) => {
            for item in component
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                found.push(read_media(item.get("media").unwrap_or(&Value::Null), true)?);
            }
        }
        Some(THUMBNAIL) => {
            found.push(read_media(
                component.get("media").unwrap_or(&Value::Null),
                false,
            )?);
        }
        Some(COLLAPSIBLE) => {
            for item in component
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                // A folded item has no type of its own, only components.
                collect_media(item, found)?;
            }
        }
        _ => {}
    }
    for child in component
        .get("components")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        collect_media(child, found)?;
    }
    if let Some(accessory) = component.get("accessory") {
        collect_media(accessory, found)?;
    }
    Ok(())
}

fn read_media(media: &Value, in_gallery: bool) -> Result<MessageMedia, MediaReadError> {
    let url = media
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let attachment_id = media
        .get("attachment_id")
        .and_then(Value::as_str)
        .and_then(|raw| raw.parse::<u64>().ok())
        .or_else(|| attachment_id_from_url(&url))
        .ok_or_else(|| MediaReadError::MissingAttachmentId(url.clone()))?;
    Ok(MessageMedia {
        attachment_id: AttachmentId::new(attachment_id),
        filename: filename_from_url(&url),
        url,
        in_gallery,
        loading_state: media.get("loading_state").and_then(Value::as_u64),
    })
}

fn attachment_id_from_url(url: &str) -> Option<u64> {
    let path = url.split('?').next()?;
    let mut segments = path.split("/attachments/").nth(1)?.split('/');
    segments.next()?;
    segments.next()?.parse().ok()
}

fn filename_from_url(url: &str) -> String {
    url.split('?')
        .next()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_gallery_items_and_thumbnails_in_order() {
        let components = json!([{
            "type": 17,
            "components": [
                {"type": 9, "components": [{"type": 10, "content": "x"}],
                 "accessory": {"type": 11, "media": {
                     "url": "https://cdn.discordapp.com/attachments/1/7/face_a.png?ex=1",
                     "attachment_id": "7"}}},
                {"type": 12, "items": [
                    {"media": {"url": "https://cdn.discordapp.com/attachments/1/8/Hexze_1.mp4?ex=2",
                               "attachment_id": "8"}},
                    {"media": {"url": "https://cdn.discordapp.com/attachments/1/9/Hexze_2.png",
                               "attachment_id": "9"}}
                ]}
            ]
        }]);
        let media = media_from_components(&components).unwrap();
        let ids: Vec<u64> = media.iter().map(|m| m.attachment_id.get()).collect();
        assert_eq!(ids, vec![7, 8, 9]);
        assert_eq!(media[1].filename, "Hexze_1.mp4");
        assert!(!media[0].in_gallery && media[1].in_gallery);
    }

    #[test]
    fn reads_media_inside_folded_items() {
        let components = json!([{"type": 17, "components": [{"type": 24, "items": [
            {"label": "Evidence", "components": [
                {"type": 10, "content": "x"},
                {"type": 12, "items": [{"media": {
                    "url": "https://cdn.discordapp.com/attachments/1/8/Hexze_1.mp4"}}]}
            ]},
            {"label": "Votes", "components": [{"type": 10, "content": "y"}]}
        ]}]}]);
        let media = media_from_components(&components).unwrap();
        assert_eq!(media.len(), 1);
        assert!(media[0].in_gallery && media[0].filename == "Hexze_1.mp4");
    }

    #[test]
    fn reads_a_failed_loading_state() {
        let components = json!([{"type": 12, "items": [
            {"media": {"url": "https://cdn.discordapp.com/attachments/1/8/A_1.mov", "loading_state": 3}},
            {"media": {"url": "https://cdn.discordapp.com/attachments/1/9/A_2.mov", "loading_state": 2}}
        ]}]);
        let media = media_from_components(&components).unwrap();
        assert!(media[0].failed_to_load() && !media[1].failed_to_load());
    }

    #[test]
    fn falls_back_to_the_id_in_the_cdn_url() {
        let components = json!([{"type": 12, "items": [{"media": {
            "url": "https://cdn.discordapp.com/attachments/1559641120630374500/1559641122119360663/RaconAPI_1.gif?ex=6a&is=6a&hm=83"
        }}]}]);
        let media = media_from_components(&components).unwrap();
        assert_eq!(media[0].attachment_id.get(), 1559641122119360663);
        assert_eq!(media[0].filename, "RaconAPI_1.gif");
    }

    #[test]
    fn an_item_without_any_attachment_id_is_an_error() {
        let components = json!([{"type": 12, "items": [{"media": {"url": "https://x/y.png"}}]}]);
        assert!(matches!(
            media_from_components(&components),
            Err(MediaReadError::MissingAttachmentId(_))
        ));
    }
}
