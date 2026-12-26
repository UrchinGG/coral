use blacklist::{EMOTE_EVIDENCE, EMOTE_NO_EVIDENCE};
use database::{BlacklistRepository, EvidencePost, PostReplay, suspect_watch_url};
use serenity::all::*;

use super::super::channel::{format_added_line, format_reviewed_line, format_tag_block};
use super::FACE_FILENAME;
use crate::framework::Data;
use crate::utils::{format_uuid_dashed, sanitize_reason, separator, text};

const WATCH_LABEL: &str = "Watch";
pub const CHEATER_TAGS: &[&str] = &["confirmed_cheater", "blatant_cheater", "closet_cheater"];

pub struct TagView {
    pub tag_type: Option<String>,
    pub reason: String,
    pub added_line: Option<String>,
    pub reviewed_line: Option<String>,
}

pub async fn tag_view(ctx: &Context, data: &Data, post: &EvidencePost) -> anyhow::Result<TagView> {
    let tags = BlacklistRepository::new(data.db.pool())
        .get_active_tags(&post.uuid)
        .await?;
    let tag = CHEATER_TAGS
        .iter()
        .find_map(|wanted| tags.iter().find(|t| t.tag_type.as_deref() == Some(*wanted)));
    if let Some(tag) = tag {
        return Ok(TagView {
            tag_type: tag.tag_type.clone(),
            reason: tag.reason.clone().unwrap_or_default(),
            added_line: Some(format_added_line(ctx, tag).await),
            reviewed_line: format_reviewed_line(ctx, tag.reviewed_by.as_deref()).await,
        });
    }
    if let Some(pending) = &post.pending {
        let name = super::super::channel::get_username(ctx, pending.by as u64).await;
        return Ok(TagView {
            tag_type: Some(pending.tag_type.clone()),
            reason: pending.reason.clone(),
            added_line: Some(format!("> -# **\\- Added by `@{name}`**")),
            reviewed_line: None,
        });
    }
    Ok(TagView {
        tag_type: None,
        reason: String::new(),
        added_line: None,
        reviewed_line: None,
    })
}

pub fn live(
    username: &str,
    uuid: &str,
    tag: &TagView,
    refs: &Refs,
) -> Vec<CreateComponent<'static>> {
    let block = format_tag_block(
        tag.tag_type.as_deref().unwrap_or("confirmed_cheater"),
        &sanitize_reason(&tag.reason),
        "",
        tag.added_line.as_deref(),
        tag.reviewed_line.as_deref(),
        false,
    );
    let mut parts = vec![text(format!(
        "## {} Evidence — `{username}`",
        header_emote(refs)
    ))];
    parts.extend(gallery(&refs.gallery));
    parts.extend(replay_rows(&refs.replays, uuid));
    if !refs.has_evidence() {
        parts.push(text("-# No evidence added yet"));
    }
    parts.push(face_section_with(
        format!("{block}\n-# UUID: {}", format_uuid_dashed(uuid)),
        &refs.face,
    ));
    parts.push(history_row(uuid));
    parts.push(separator());
    let mut buttons = vec![
        CreateButton::new("evidence_add_media")
            .label("Add Media")
            .style(ButtonStyle::Primary),
    ];
    buttons.push(
        CreateButton::new("evidence_add_replay")
            .label("Add Replay")
            .style(ButtonStyle::Primary),
    );
    if !refs.gallery.is_empty() {
        buttons.push(
            CreateButton::new(format!("evidence_manage:{uuid}"))
                .label("Remove Media")
                .style(ButtonStyle::Secondary),
        );
    }
    if !refs.replays.is_empty() {
        buttons.push(
            CreateButton::new("evidence_remove_replay")
                .label("Remove Replay")
                .style(ButtonStyle::Secondary),
        );
    }
    parts.push(CreateContainerComponent::ActionRow(
        CreateActionRow::buttons(buttons),
    ));
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

pub fn archived(username: &str, uuid: &str, refs: &Refs) -> Vec<CreateComponent<'static>> {
    let mut parts = vec![face_section_with(
        format!(
            "## {} Evidence — `{username}` (Archived)\n-# UUID: {}",
            header_emote(refs),
            format_uuid_dashed(uuid)
        ),
        &refs.face,
    )];
    parts.extend(gallery(&refs.gallery));
    parts.extend(replay_rows(&refs.replays, uuid));
    parts.push(history_row(uuid));
    parts.push(separator());
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

pub struct Refs {
    pub gallery: Vec<String>,
    pub replays: Vec<PostReplay>,
    pub face: String,
}

impl Refs {
    pub fn fresh() -> Self {
        Self {
            gallery: Vec::new(),
            replays: Vec::new(),
            face: format!("attachment://{FACE_FILENAME}"),
        }
    }

    fn has_evidence(&self) -> bool {
        !self.gallery.is_empty() || !self.replays.is_empty()
    }
}

pub fn face_section(content: String) -> CreateContainerComponent<'static> {
    face_section_with(content, &format!("attachment://{FACE_FILENAME}"))
}

fn face_section_with(content: String, face: &str) -> CreateContainerComponent<'static> {
    CreateContainerComponent::Section(CreateSection::new(
        vec![CreateSectionComponent::TextDisplay(CreateTextDisplay::new(
            content,
        ))],
        CreateSectionAccessory::Thumbnail(CreateThumbnail::new(CreateUnfurledMediaItem::new(
            face.to_string(),
        ))),
    ))
}

fn header_emote(refs: &Refs) -> &'static str {
    if refs.has_evidence() {
        EMOTE_EVIDENCE
    } else {
        EMOTE_NO_EVIDENCE
    }
}

fn replay_rows(replays: &[PostReplay], uuid: &str) -> Vec<CreateContainerComponent<'static>> {
    replays
        .iter()
        .map(|replay| {
            let replay_id = replay.replay_id.to_string();
            let timestamps = replay.timestamps.as_deref();
            let block = replay_block(&format!("/replay {replay_id}"), None, timestamps);
            watch_row(block, &replay_id, uuid, timestamps)
        })
        .collect()
}

pub fn replay_block(command: &str, note: Option<&str>, timestamps: Option<&str>) -> String {
    let mut lines = vec![match timestamps {
        Some(timestamps) => format!("`{command}` ({timestamps})"),
        None => format!("`{command}`"),
    }];
    if let Some(note) = note {
        lines.push(format!("> {}", sanitize_reason(note)));
    }
    lines.join("\n")
}

pub fn replay_label(command: &str, timestamps: Option<&str>) -> String {
    match timestamps {
        Some(timestamps) => format!("`{command}` at {timestamps}"),
        None => format!("`{command}`"),
    }
}

fn gallery(files: &[String]) -> Option<CreateContainerComponent<'static>> {
    let items: Vec<CreateMediaGalleryItem> = files
        .iter()
        .map(|f| CreateMediaGalleryItem::new(CreateUnfurledMediaItem::new(f.clone())))
        .collect();
    (!items.is_empty())
        .then(|| CreateContainerComponent::MediaGallery(CreateMediaGallery::new(items)))
}

fn history_row(uuid: &str) -> CreateContainerComponent<'static> {
    CreateContainerComponent::ActionRow(CreateActionRow::buttons(vec![
        CreateButton::new(format!("tag_history:{uuid}"))
            .label("Tag History")
            .style(ButtonStyle::Secondary),
    ]))
}

pub fn watch_row(
    line: String,
    replay_id: &str,
    suspect_uuid: &str,
    timestamps: Option<&str>,
) -> CreateContainerComponent<'static> {
    CreateContainerComponent::Section(watch_section(line, replay_id, suspect_uuid, timestamps))
}

pub fn watch_section(
    line: String,
    replay_id: &str,
    suspect_uuid: &str,
    timestamps: Option<&str>,
) -> CreateSection<'static> {
    CreateSection::new(
        vec![CreateSectionComponent::TextDisplay(CreateTextDisplay::new(
            line,
        ))],
        CreateSectionAccessory::Button(
            CreateButton::new_link(suspect_watch_url(replay_id, suspect_uuid, timestamps))
                .label(WATCH_LABEL),
        ),
    )
}

pub fn notice(
    emote_title: &str,
    username: &str,
    thread_link: Option<&str>,
    lines: &[&str],
) -> Vec<CreateComponent<'static>> {
    let mut body = format!("## {emote_title}\nIGN - `{username}`");
    if let Some(link) = thread_link {
        body.push_str(&format!("\nThread: {link}"));
    }
    let mut parts = vec![face_section(body)];
    for line in lines {
        parts.push(text(format!("-# {line}")));
    }
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::super::{MAX_EVIDENCE_ITEMS, MAX_POST_REPLAYS};
    use super::*;
    use crate::utils::component_limits::assert_sendable;

    #[test]
    fn a_full_post_fits_in_one_message() {
        let uuid = "0".repeat(32);
        let tag = TagView {
            tag_type: Some("closet_cheater".into()),
            reason: "reach".into(),
            added_line: None,
            reviewed_line: None,
        };
        let refs = Refs {
            gallery: vec!["https://example.com/a.png".into(); MAX_EVIDENCE_ITEMS],
            replays: (0..MAX_POST_REPLAYS)
                .map(|_| PostReplay {
                    replay_id: Uuid::new_v4(),
                    timestamps: None,
                })
                .collect(),
            face: format!("attachment://{FACE_FILENAME}"),
        };
        assert_sendable(&live("Hexze", &uuid, &tag, &refs));
        assert_sendable(&archived("Hexze", &uuid, &refs));
    }
}
