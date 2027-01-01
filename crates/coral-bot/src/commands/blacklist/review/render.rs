use std::collections::HashMap;

use blacklist::{
    EMOTE_EDITTAG, EMOTE_EVIDENCE, EMOTE_NO_EVIDENCE, EMOTE_TAG, Replay, lookup as lookup_tag,
};
use chrono::{DateTime, Utc};
use serenity::all::*;

use database::{
    ConfirmState, Evidence, EvidenceKind, Member, PromptTally, Review, ReviewStatus,
    RevisionRequest, Vote, VoteKind,
};

use super::super::channel::{format_ign, format_tag_block};
use super::super::evidence_post::render::{replay_block, replay_label, watch_section};
use super::community::{ADD, DISMISS};
use super::{
    EVIDENCE_VOTES_NEEDED, Loaded, REVISION_VOTES_NEEDED, custom_id, custom_id_with, face_filename,
    media_label,
};
use crate::utils::{
    collapsible, format_uuid_dashed, item_row, item_text, sanitize_reason, separator, text,
};

pub const ANONYMITY_NOTE: &str =
    "Be aware that users may still be able to determine who made this report with the replay.";
const MAX_LISTED_REQUESTS: usize = 4;
/// Keeps the evidence editor under Discord's limit of 40 components.
const PIECES_PER_PAGE: usize = 5;
const MAX_DESCRIPTION_CHARS: usize = 100;
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mov"];
const EVIDENCE_QUESTION: &str = "Add this to the review's evidence?";

pub enum ConsoleMode {
    Draft {
        expires_at: DateTime<Utc>,
    },
    Edit {
        expires_at: DateTime<Utc>,
        can_withdraw: bool,
    },
}

pub struct MediaUrls {
    pub evidence: HashMap<i64, String>,
    pub face: Option<String>,
}

impl MediaUrls {
    pub fn attached() -> Self {
        Self {
            evidence: HashMap::new(),
            face: None,
        }
    }
}

pub fn console(
    loaded: &Loaded,
    mode: &ConsoleMode,
    notice: Option<&str>,
) -> Vec<CreateComponent<'static>> {
    let review_id = loaded.review.id;
    let has_replay = loaded
        .evidence
        .iter()
        .any(|e| e.kind == EvidenceKind::Replay);
    let mut parts = vec![
        text(format!("## {EMOTE_TAG} Tag Review")),
        separator(),
        text(format!("IGN - `{}`", loaded.username)),
    ];
    if let Some(list) = evidence_list(&loaded.evidence) {
        parts.push(text(list));
    }
    parts.push(tag_card(
        loaded,
        None,
        &format!("attachment://{}", face_filename(&loaded.review.player_uuid)),
    ));
    parts.push(CreateContainerComponent::ActionRow(
        CreateActionRow::buttons(vec![
            CreateButton::new(custom_id("replay", review_id))
                .label("+ Replay")
                .style(ButtonStyle::Primary),
            CreateButton::new(custom_id("media", review_id))
                .label("+ Media")
                .style(ButtonStyle::Primary),
            CreateButton::new(custom_id("manage", review_id))
                .label("Edit")
                .style(ButtonStyle::Secondary),
        ]),
    ));
    parts.push(separator());

    if let Some(notice) = notice {
        parts.push(text(format!("-# {notice}")));
    }
    parts.push(text(match (mode, has_replay) {
        (_, false) => "Add a replay to submit this for review.".to_string(),
        (ConsoleMode::Draft { .. }, true) => {
            "Add your evidence, then press **Submit** when you're ready for review.".to_string()
        }
        (ConsoleMode::Edit { .. }, true) => {
            "Make your changes, then press **Save** to update the review.".to_string()
        }
    }));
    if loaded.review.hide_username {
        parts.push(text(format!("-# {ANONYMITY_NOTE}")));
    }
    parts.extend(console_actions(review_id, mode, has_replay));
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

fn console_actions(
    review_id: i64,
    mode: &ConsoleMode,
    has_replay: bool,
) -> Vec<CreateContainerComponent<'static>> {
    match mode {
        ConsoleMode::Draft { expires_at } => vec![
            CreateContainerComponent::ActionRow(CreateActionRow::buttons(vec![
                CreateButton::new(custom_id("submit", review_id))
                    .label("Submit")
                    .style(ButtonStyle::Success)
                    .disabled(!has_replay),
                CreateButton::new(custom_id("discard", review_id))
                    .label("Discard")
                    .style(ButtonStyle::Danger),
            ])),
            text(format!(
                "-# This draft expires <t:{}:R> if left untouched.",
                expires_at.timestamp()
            )),
        ],
        ConsoleMode::Edit {
            expires_at,
            can_withdraw,
        } => {
            let mut parts = vec![text(format!(
                "-# Saving will clear any accept votes so that reviewers read what changed. \
                 Voting is paused until you finish. This edit is cancelled <t:{}:R> if left \
                 untouched.",
                expires_at.timestamp()
            ))];
            parts.push(CreateContainerComponent::ActionRow(
                CreateActionRow::buttons(vec![
                    CreateButton::new(custom_id("save", review_id))
                        .label("Save")
                        .style(ButtonStyle::Success)
                        .disabled(!has_replay),
                    CreateButton::new(custom_id("discard", review_id))
                        .label("Cancel edit")
                        .style(ButtonStyle::Secondary),
                ]),
            ));
            if *can_withdraw {
                parts.push(CreateContainerComponent::ActionRow(
                    CreateActionRow::buttons(vec![
                        CreateButton::new(custom_id("withdraw", review_id))
                            .label("Withdraw review")
                            .style(ButtonStyle::Danger),
                    ]),
                ));
            } else {
                parts.push(text(
                    "-# You can't withdraw a review once anyone has voted on it. If you made a \
                     mistake, ask a staff member.",
                ));
            }
            parts
        }
    }
}

/// `previews` holds a link for each file that can be shown.
pub fn evidence_manager(
    loaded: &Loaded,
    page: usize,
    previews: &HashMap<i64, String>,
    notice: Option<&str>,
) -> Vec<CreateComponent<'static>> {
    let review_id = loaded.review.id;
    let pages = last_page(loaded) + 1;
    let page = page.min(pages - 1);
    let mut heading = format!("## {EMOTE_TAG} Edit `{}`", loaded.username);
    if pages > 1 {
        heading.push_str(&format!("\n-# Evidence page {} of {pages}", page + 1));
    }
    let tag = format_tag_block(
        &loaded.revision.tag_type,
        &sanitize_reason(&loaded.revision.reason),
        "",
        None,
        None,
        false,
    );
    let mut parts = vec![
        text(heading),
        CreateContainerComponent::Section(CreateSection::new(
            vec![CreateSectionComponent::TextDisplay(CreateTextDisplay::new(
                tag,
            ))],
            CreateSectionAccessory::Button(
                CreateButton::new(custom_id("reason", review_id))
                    .label("Edit Type or Reason")
                    .style(ButtonStyle::Secondary),
            ),
        )),
    ];
    if let Some(notice) = notice {
        parts.push(text(format!("-# {notice}")));
    }
    let items: Vec<CreateCollapsibleItem> = evidence_page(loaded, page)
        .iter()
        .map(|piece| {
            piece_item(
                review_id,
                piece_label(&loaded.evidence, piece),
                piece,
                previews,
            )
        })
        .collect();
    if !items.is_empty() {
        parts.push(collapsible(items));
    }
    let mut buttons = Vec::new();
    if pages > 1 {
        // Only one of the two can be disabled, so their IDs never match.
        let turn = |label: &'static str, to: Option<usize>| {
            CreateButton::new(custom_id_with(
                "manage",
                review_id,
                to.unwrap_or(page) as i64,
            ))
            .label(label)
            .style(ButtonStyle::Secondary)
            .disabled(to.is_none())
        };
        buttons.push(turn("Previous", page.checked_sub(1)));
        buttons.push(turn("Next", (page + 1 < pages).then_some(page + 1)));
    }
    buttons.push(
        CreateButton::new(custom_id("done", review_id))
            .label("Done")
            .style(ButtonStyle::Primary),
    );
    parts.push(CreateContainerComponent::ActionRow(
        CreateActionRow::buttons(buttons),
    ));
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

pub fn evidence_page(loaded: &Loaded, page: usize) -> &[Evidence] {
    loaded
        .evidence
        .chunks(PIECES_PER_PAGE)
        .nth(page)
        .unwrap_or_default()
}

pub fn last_page(loaded: &Loaded) -> usize {
    loaded.evidence.len().saturating_sub(1) / PIECES_PER_PAGE
}

/// The page a piece is on, for going back to it after a change.
pub fn page_of(loaded: &Loaded, piece_id: i64) -> usize {
    loaded
        .evidence
        .iter()
        .position(|e| e.id == piece_id)
        .map_or(0, |index| index / PIECES_PER_PAGE)
}

fn piece_item(
    review_id: i64,
    label: String,
    piece: &Evidence,
    previews: &HashMap<i64, String>,
) -> CreateCollapsibleItem<'static> {
    let (body, edit) = match piece.kind {
        EvidenceKind::Replay => (
            replay_block(
                &replay_command(piece),
                piece.note.as_deref(),
                marked_timestamps(piece),
            ),
            CreateButton::new(custom_id_with("evreplay", review_id, piece.id)).label("Edit Replay"),
        ),
        EvidenceKind::Media => {
            let name = piece.filename.as_deref().map(media_label);
            let mut body = format!("`{}`", name.unwrap_or_default());
            if let Some(note) = &piece.note {
                body.push_str(&format!("\n> {}", sanitize_reason(note)));
            }
            (
                body,
                CreateButton::new(custom_id_with("evnote", review_id, piece.id)).label("Edit Note"),
            )
        }
    };
    let mut parts = vec![item_text(body)];
    if let Some(url) = previews.get(&piece.id) {
        parts.push(CreateCollapsibleItemComponent::MediaGallery(
            CreateMediaGallery::new(vec![CreateMediaGalleryItem::new(
                CreateUnfurledMediaItem::new(url.clone()),
            )]),
        ));
    }
    parts.push(item_row(CreateActionRow::buttons(vec![
        edit.style(ButtonStyle::Secondary),
        CreateButton::new(custom_id_with("evdel", review_id, piece.id))
            .label("Remove")
            .style(ButtonStyle::Danger),
    ])));
    let item = CreateCollapsibleItem::new(label, parts);
    match piece.note.as_deref().map(str::trim) {
        Some(note) if !note.is_empty() => {
            item.description(note.chars().take(MAX_DESCRIPTION_CHARS).collect::<String>())
        }
        _ => item,
    }
}

pub struct PostState<'a> {
    pub revise_supporters: i64,
    pub votes: &'a [Vote],
    pub paused: bool,
    pub edited_at: Option<DateTime<Utc>>,
}

pub fn public_post(
    loaded: &Loaded,
    state: &PostState,
    urls: &MediaUrls,
) -> Vec<CreateComponent<'static>> {
    let review = &loaded.review;
    let face = urls
        .face
        .clone()
        .unwrap_or_else(|| format!("attachment://{}", face_filename(&review.player_uuid)));
    let open = review.status == ReviewStatus::Open;
    let mut folded = false;
    let ign = format_ign(&loaded.username, None, review.player);
    let mut parts = vec![text(format!("## {EMOTE_TAG} Tag Review")), separator()];
    if open {
        parts.push(text(ign));
        parts.extend(
            media_gallery(&loaded.evidence, urls).map(CreateContainerComponent::MediaGallery),
        );
        parts.extend(
            replay_rows(&loaded.evidence, &review.player_uuid)
                .into_iter()
                .map(CreateContainerComponent::Section),
        );
        parts.push(tag_card(loaded, None, &face));
    } else {
        parts.push(tag_card(loaded, Some(&ign), &face));
    }
    if let Some(at) = state.edited_at {
        parts.push(text(format!("-# Edited <t:{}:R>", at.timestamp())));
    }
    parts.push(separator());

    if open {
        parts.extend(vote_sections(review.id, state));
    } else {
        parts.push(text(outcome_text(loaded, state.votes)));
        let items: Vec<CreateCollapsibleItem> =
            [evidence_item(loaded, urls), votes_item(review, state.votes)]
                .into_iter()
                .flatten()
                .collect();
        folded = !items.is_empty();
        if folded {
            parts.push(collapsible(items));
        }
    }
    // A folded list draws its own line below, so the next part only needs one without it.
    if review.confirm == Some(ConfirmState::Pending) {
        if !folded {
            parts.push(separator());
        }
        parts.extend(confirm_section(review.id));
        parts.push(separator());
    } else if !folded {
        parts.push(separator());
    }
    let submitted = if review.hide_username {
        "-# Tag submitted anonymously".to_string()
    } else {
        format!("-# Tag submitted by <@{}>", review.submitter_id)
    };
    parts.push(text(match review.confirm.and_then(confirm_line) {
        Some(line) => format!("{submitted}\n{line}"),
        None => submitted,
    }));
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

pub struct ReviewInfo {
    pub submitter: Option<Member>,
    pub votes: Vec<Vote>,
    pub requests: Vec<RevisionRequest>,
    pub edits: i64,
    pub paused: bool,
}

pub fn review_info(loaded: &Loaded, info: &ReviewInfo) -> Vec<CreateComponent<'static>> {
    let review = &loaded.review;
    let tag = format_tag_block(
        &loaded.revision.tag_type,
        &sanitize_reason(&loaded.revision.reason),
        "",
        None,
        None,
        false,
    );
    let ign = format_ign(&loaded.username, None, review.player);
    let mut parts = vec![
        text(format!("## {EMOTE_TAG} Review Info\n{ign}\n{tag}")),
        separator(),
        text(submission_text(loaded, info)),
        separator(),
        text(status_text(loaded, info)),
    ];
    if review.status != ReviewStatus::Voided {
        for (heading, kind) in [
            (format!("{EMOTE_EVIDENCE} Accept"), VoteKind::Accept),
            (format!("{EMOTE_NO_EVIDENCE} Reject"), VoteKind::Reject),
        ] {
            parts.push(text(side_text(
                &heading,
                kind,
                &info.votes,
                loaded.revision.revision,
            )));
        }
    }
    if !info.requests.is_empty() {
        parts.push(separator());
        parts.push(text(format!(
            "### {EMOTE_EDITTAG} Open Revisions [{}]",
            info.requests.len()
        )));
        let skipped = info.requests.len().saturating_sub(MAX_LISTED_REQUESTS);
        parts.extend(info.requests[skipped..].iter().map(|request| {
            text(format!(
                "{}\n-# Suggested by <@{}>. {} yes, {} no",
                request_summary(request),
                request.author_id,
                request.tally.yes,
                request.tally.no
            ))
        }));
    }
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

fn submission_text(loaded: &Loaded, info: &ReviewInfo) -> String {
    let review = &loaded.review;
    let anonymous = if review.hide_username {
        " anonymously"
    } else {
        ""
    };
    let mut lines = vec![format!(
        "Submitted{anonymous} by <@{}> <t:{}:R>",
        review.submitter_id,
        review.created_at.timestamp()
    )];
    if let Some(member) = &info.submitter {
        let mut record = format!(
            "-# Submissions: {} accepted, {} rejected",
            member.accepted_tags, member.rejected_tags
        );
        if let Some(strikes) = counted(database::standing::strike_count(member), "active strike") {
            record.push_str(&format!(", {strikes}"));
        }
        lines.push(record);
    }
    if let Some(edits) = counted(info.edits.max(0) as usize, "edit") {
        let last = loaded
            .revision
            .published_at
            .map(|at| format!(", last <t:{}:R>", at.timestamp()))
            .unwrap_or_default();
        lines.push(format!("-# {edits}{last}"));
    }
    lines.join("\n")
}

fn status_text(loaded: &Loaded, info: &ReviewInfo) -> String {
    let review = &loaded.review;
    if review.status == ReviewStatus::Open {
        return if info.paused {
            "### Open\n-# Voting is paused while the submitter is editing.".to_string()
        } else {
            "### Open".to_string()
        };
    }
    let closed = review
        .resolved_at
        .or(review.voided_at)
        .map(|at| format!("\n-# Closed <t:{}:R>", at.timestamp()))
        .unwrap_or_default();
    format!("{}{closed}", outcome_text(loaded, &info.votes))
}

fn side_text(heading: &str, kind: VoteKind, votes: &[Vote], live_revision: i32) -> String {
    let side: Vec<&Vote> = votes.iter().filter(|v| v.kind == kind).collect();
    let mut lines = vec![format!("### {heading} [{}]", side.len())];
    lines.extend(side.into_iter().map(|vote| {
        let mut line = format!("<@{}> <t:{}:R>", vote.voter_id, vote.cast_at.timestamp());
        if vote.first_kind != vote.kind {
            line.push_str(", switched sides");
        }
        if vote.revision < live_revision {
            line.push_str(", before the last edit");
        }
        line
    }));
    lines.join("\n")
}

fn confirm_section(review_id: i64) -> Vec<CreateContainerComponent<'static>> {
    let emote = lookup_tag("confirmed_cheater").map_or("", |d| d.emote);
    vec![
        text(format!("### {emote} Confirm Tag")),
        CreateContainerComponent::ActionRow(CreateActionRow::buttons(vec![
            CreateButton::new(custom_id("confirmtag", review_id))
                .label("Confirm Tag")
                .style(ButtonStyle::Success),
            CreateButton::new(custom_id("dismisstag", review_id))
                .label("Dismiss")
                .style(ButtonStyle::Secondary),
        ])),
    ]
}

fn confirm_line(state: ConfirmState) -> Option<String> {
    match state {
        ConfirmState::Pending => None,
        ConfirmState::Confirmed(id) => Some(format!("-# Confirmed by <@{id}>")),
        ConfirmState::Dismissed(id) => Some(format!("-# Dismissed by <@{id}>")),
        ConfirmState::Closed(id) => Some(format!("-# Closed by <@{id}>")),
    }
}

fn vote_sections(review_id: i64, state: &PostState) -> Vec<CreateContainerComponent<'static>> {
    let revise_emote = lookup_tag("replays_needed").map_or("", |d| d.emote);
    let revise_heading = format!("### {revise_emote} Revise [{}]", state.revise_supporters);

    let mut parts = vec![
        vote_section(
            format!("### {EMOTE_EVIDENCE} Accept"),
            custom_id("accept", review_id),
            "Accept",
            ButtonStyle::Success,
            state.paused,
        ),
        vote_section(
            format!("### {EMOTE_NO_EVIDENCE} Reject"),
            custom_id("reject", review_id),
            "Reject",
            ButtonStyle::Danger,
            state.paused,
        ),
        vote_section(
            revise_heading,
            custom_id("revise", review_id),
            "Revise",
            ButtonStyle::Secondary,
            state.paused,
        ),
    ];
    let status = if state.paused {
        "Voting is paused while the submitter is editing."
    } else {
        "Votes stay hidden until the review is resolved. Only your first vote earns credit."
    };
    parts.push(text(format!("-# {status}")));
    parts.push(CreateContainerComponent::ActionRow(
        CreateActionRow::buttons(vec![
            CreateButton::new(custom_id("editpost", review_id))
                .label("Edit")
                .style(ButtonStyle::Secondary),
        ]),
    ));
    parts
}

pub fn revision_request(
    review_id: i64,
    request: &RevisionRequest,
    votable: bool,
) -> Vec<CreateComponent<'static>> {
    let mut parts = vec![text(format!(
        "## {EMOTE_EDITTAG} Revision\n{}",
        request_summary(request)
    ))];
    if votable {
        parts.push(separator());
        parts.extend(request_votes(review_id, request));
    }
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

pub fn applied_revision(
    request: &RevisionRequest,
    by_submitter: bool,
) -> Vec<CreateComponent<'static>> {
    let applied_by = if by_submitter {
        "the submitter"
    } else {
        "vote"
    };
    simple(format!(
        "## {EMOTE_EDITTAG} Revision\n{}\n-# Applied by {applied_by}.",
        request_summary(request)
    ))
}

pub fn revise_menu(review_id: i64, requests: &[RevisionRequest]) -> Vec<CreateComponent<'static>> {
    let mut parts = vec![text(format!("## {EMOTE_EDITTAG} Revise"))];
    let skipped = requests.len().saturating_sub(MAX_LISTED_REQUESTS);
    for request in &requests[skipped..] {
        parts.push(separator());
        parts.push(text(request_summary(request)));
        parts.extend(request_votes(review_id, request));
    }
    parts.push(separator());
    parts.push(CreateContainerComponent::ActionRow(
        CreateActionRow::buttons(vec![
            CreateButton::new(custom_id("rqnew", review_id))
                .label("New Revision")
                .style(ButtonStyle::Primary),
        ]),
    ));
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

fn request_summary(request: &RevisionRequest) -> String {
    format_tag_block(
        &request.tag_type,
        &sanitize_reason(&request.reason),
        "",
        None,
        None,
        false,
    )
}

fn request_votes(
    review_id: i64,
    request: &RevisionRequest,
) -> Vec<CreateContainerComponent<'static>> {
    vec![
        vote_section(
            format!("### Yes [{}/{REVISION_VOTES_NEEDED}]", request.tally.yes),
            custom_id_with("rqyes", review_id, request.id),
            "Yes",
            ButtonStyle::Success,
            false,
        ),
        vote_section(
            format!("### No [{}/{REVISION_VOTES_NEEDED}]", request.tally.no),
            custom_id_with("rqno", review_id, request.id),
            "No",
            ButtonStyle::Danger,
            false,
        ),
    ]
}

pub fn evidence_prompt(
    review_id: i64,
    source_id: u64,
    tally: PromptTally,
    votable: bool,
) -> Vec<CreateComponent<'static>> {
    let mut parts = vec![text(EVIDENCE_QUESTION)];
    if votable {
        parts.push(separator());
        parts.push(vote_section(
            format!("### Add [{}/{EVIDENCE_VOTES_NEEDED}]", tally.add),
            custom_id_with(ADD, review_id, source_id),
            "Add",
            ButtonStyle::Success,
            false,
        ));
        parts.push(vote_section(
            format!("### Dismiss [{}/{EVIDENCE_VOTES_NEEDED}]", tally.dismiss),
            custom_id_with(DISMISS, review_id, source_id),
            "Dismiss",
            ButtonStyle::Danger,
            false,
        ));
    }
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

fn vote_section(
    heading: String,
    id: String,
    label: &'static str,
    style: ButtonStyle,
    paused: bool,
) -> CreateContainerComponent<'static> {
    CreateContainerComponent::Section(CreateSection::new(
        vec![CreateSectionComponent::TextDisplay(CreateTextDisplay::new(
            heading,
        ))],
        CreateSectionAccessory::Button(
            CreateButton::new(id)
                .label(label)
                .style(style)
                .disabled(paused),
        ),
    ))
}

fn voters(votes: &[Vote], kind: VoteKind) -> Vec<String> {
    votes
        .iter()
        .filter(|v| v.kind == kind)
        .map(|v| format!("<@{}>", v.voter_id))
        .collect()
}

fn counted(count: usize, noun: &str) -> Option<String> {
    match count {
        0 => None,
        1 => Some(format!("1 {noun}")),
        n => Some(format!("{n} {noun}s")),
    }
}

fn outcome_text(loaded: &Loaded, votes: &[Vote]) -> String {
    let review = &loaded.review;
    match review.status {
        ReviewStatus::Accepted => outcome(review, votes, &format!("{EMOTE_EVIDENCE} Approved")),
        ReviewStatus::Rejected => outcome(review, votes, &format!("{EMOTE_NO_EVIDENCE} Rejected")),
        ReviewStatus::Voided if review.voided_by == Some(review.submitter_id) => {
            "### Voided\n-# Withdrawn by the submitter.".to_string()
        }
        ReviewStatus::Voided => format!(
            "### Voided\n-# Voided by <@{}>",
            review.voided_by.unwrap_or_default()
        ),
        ReviewStatus::Draft | ReviewStatus::Open | ReviewStatus::Expired => String::new(),
    }
}

fn outcome(review: &Review, votes: &[Vote], verdict: &str) -> String {
    let resolved_by = review
        .staff_resolved
        .then_some(review.resolved_by)
        .flatten()
        .map(|id| format!("Resolved by <@{id}>."));
    let counts: Vec<String> = [
        counted(voters(votes, VoteKind::Accept).len(), "accept"),
        counted(voters(votes, VoteKind::Reject).len(), "reject"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let counts = (!counts.is_empty()).then(|| counts.join(", "));
    let detail: Vec<String> = [resolved_by, counts].into_iter().flatten().collect();
    if detail.is_empty() {
        format!("### {verdict}")
    } else {
        format!("### {verdict}\n-# {}", detail.join(" "))
    }
}

/// Starts open while staff still have to confirm the tag, since they need the evidence to decide.
fn evidence_item(loaded: &Loaded, urls: &MediaUrls) -> Option<CreateCollapsibleItem<'static>> {
    let mut parts: Vec<CreateCollapsibleItemComponent> =
        replay_rows(&loaded.evidence, &loaded.review.player_uuid)
            .into_iter()
            .map(CreateCollapsibleItemComponent::Section)
            .collect();
    parts.extend(
        media_gallery(&loaded.evidence, urls).map(CreateCollapsibleItemComponent::MediaGallery),
    );
    let of_kind = |kind| loaded.evidence.iter().filter(move |e| e.kind == kind);
    let videos = of_kind(EvidenceKind::Media).filter(|e| is_video(e)).count();
    let summary: Vec<String> = [
        counted(of_kind(EvidenceKind::Replay).count(), "replay"),
        counted(of_kind(EvidenceKind::Media).count() - videos, "image"),
        counted(videos, "video"),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| {
        CreateCollapsibleItem::new("Evidence", parts)
            .description(summary.join(", "))
            .expanded(loaded.review.confirm == Some(ConfirmState::Pending))
    })
}

fn votes_item(review: &Review, votes: &[Vote]) -> Option<CreateCollapsibleItem<'static>> {
    if !matches!(
        review.status,
        ReviewStatus::Accepted | ReviewStatus::Rejected
    ) {
        return None;
    }
    let sides = [
        ("Accepted by", voters(votes, VoteKind::Accept)),
        ("Rejected by", voters(votes, VoteKind::Reject)),
    ];
    let total = counted(sides.iter().map(|(_, names)| names.len()).sum(), "vote")?;
    let lines: Vec<String> = sides
        .iter()
        .filter(|(_, names)| !names.is_empty())
        .map(|(verb, names)| format!("**{verb}** {}", names.join(", ")))
        .collect();
    Some(CreateCollapsibleItem::new("Votes", vec![item_text(lines.join("\n"))]).description(total))
}

pub fn is_video(piece: &Evidence) -> bool {
    piece
        .filename
        .as_deref()
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, extension)| {
            VIDEO_EXTENSIONS
                .iter()
                .any(|video| extension.eq_ignore_ascii_case(video))
        })
}

fn tag_card(
    loaded: &Loaded,
    ign: Option<&str>,
    face_url: &str,
) -> CreateContainerComponent<'static> {
    let added = (!loaded.review.hide_username)
        .then(|| format!("> -# **\\- Added by `@{}`**", loaded.submitter_name));
    let block = format_tag_block(
        &loaded.revision.tag_type,
        &sanitize_reason(&loaded.revision.reason),
        "",
        added.as_deref(),
        None,
        false,
    );
    let ign = ign.map(|line| format!("{line}\n")).unwrap_or_default();
    let uuid_line = format!(
        "-# UUID: {}",
        format_uuid_dashed(&loaded.review.player_uuid)
    );
    CreateContainerComponent::Section(CreateSection::new(
        vec![CreateSectionComponent::TextDisplay(CreateTextDisplay::new(
            format!("{ign}{block}\n{uuid_line}"),
        ))],
        CreateSectionAccessory::Thumbnail(CreateThumbnail::new(CreateUnfurledMediaItem::new(
            face_url.to_string(),
        ))),
    ))
}

fn media_gallery(evidence: &[Evidence], urls: &MediaUrls) -> Option<CreateMediaGallery<'static>> {
    let items: Vec<CreateMediaGalleryItem> = evidence
        .iter()
        .filter(|e| e.kind == EvidenceKind::Media)
        .filter_map(|e| {
            let url = urls
                .evidence
                .get(&e.id)
                .cloned()
                .or_else(|| e.filename.as_ref().map(|f| format!("attachment://{f}")))?;
            Some(CreateMediaGalleryItem::new(CreateUnfurledMediaItem::new(
                url,
            )))
        })
        .collect();
    (!items.is_empty()).then(|| CreateMediaGallery::new(items))
}

fn replay_rows(evidence: &[Evidence], suspect_uuid: &str) -> Vec<CreateSection<'static>> {
    evidence
        .iter()
        .filter(|e| e.kind == EvidenceKind::Replay)
        .map(|piece| {
            let replay_id = piece.replay_id.as_deref().unwrap_or_default();
            let timestamps = marked_timestamps(piece);
            let block = replay_block(&replay_command(piece), piece.note.as_deref(), timestamps);
            watch_section(block, replay_id, suspect_uuid, timestamps)
        })
        .collect()
}

fn evidence_list(evidence: &[Evidence]) -> Option<String> {
    let lines: Vec<String> = evidence
        .iter()
        .enumerate()
        .map(|(i, piece)| format!("{}. {}", i + 1, piece_line(piece)))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn piece_line(piece: &Evidence) -> String {
    match piece.kind {
        EvidenceKind::Replay => replay_line(piece).trim_start_matches("- ").to_string(),
        EvidenceKind::Media => {
            let label = piece
                .filename
                .as_deref()
                .map(media_label)
                .unwrap_or_default();
            with_note(format!("Media `{label}`"), piece.note.as_deref())
        }
    }
}

fn replay_line(piece: &Evidence) -> String {
    let label = replay_label(&replay_command(piece), marked_timestamps(piece));
    with_note(format!("- {label}"), piece.note.as_deref())
}

pub fn replay_command(piece: &Evidence) -> String {
    Replay {
        id: piece.replay_id.clone().unwrap_or_default(),
        timestamp: piece.replay_ts.clone().filter(|code| is_hypixel_code(code)),
    }
    .format_command()
}

pub fn marked_timestamps(piece: &Evidence) -> Option<&str> {
    piece
        .replay_ts
        .as_deref()
        .filter(|timestamps| !is_hypixel_code(timestamps))
}

fn is_hypixel_code(timestamp: &str) -> bool {
    timestamp.starts_with('#')
}

fn with_note(line: String, note: Option<&str>) -> String {
    match note {
        Some(note) => format!("{line} Note: \"{}\"", sanitize_reason(note)),
        None => line,
    }
}

fn piece_label(evidence: &[Evidence], piece: &Evidence) -> String {
    let n = evidence
        .iter()
        .take_while(|e| e.id != piece.id)
        .filter(|e| e.kind == piece.kind)
        .count()
        + 1;
    match piece.kind {
        EvidenceKind::Media => format!("Media {n}"),
        EvidenceKind::Replay => format!("Replay {n}"),
    }
}

pub fn simple(lines: impl Into<String>) -> Vec<CreateComponent<'static>> {
    vec![CreateComponent::Container(CreateContainer::new(vec![
        text(lines.into()),
    ]))]
}

#[cfg(test)]
mod tests {
    use database::Revision;

    use super::*;
    use crate::utils::component_limits::assert_sendable;

    fn piece(id: i64, kind: EvidenceKind) -> Evidence {
        Evidence {
            id,
            review_id: 1,
            revision: 1,
            kind,
            replay_id: (kind == EvidenceKind::Replay).then(|| format!("replay-{id}")),
            replay_ts: None,
            filename: (kind == EvidenceKind::Media).then(|| format!("Hexze_{id}.png")),
            content_type: None,
            attachment_message_id: None,
            attachment_id: None,
            note: Some("n".repeat(75)),
            added_by: 1,
            added_at: Utc::now(),
            position: 0,
        }
    }

    fn loaded(status: ReviewStatus, evidence: Vec<Evidence>) -> Loaded {
        Loaded {
            review: Review {
                id: 1,
                player_uuid: "0".repeat(32),
                submitter_id: 1,
                hide_username: false,
                thread_id: Some(1),
                status,
                staff_resolved: true,
                resolved_by: Some(9),
                resolved_at: None,
                voided_by: Some(9),
                voided_at: None,
                created_at: Utc::now(),
                player: None,
                confirm: None,
            },
            revision: Revision {
                review_id: 1,
                revision: 1,
                reason: "autoblock".into(),
                tag_type: "closet_cheater".into(),
                created_at: Utc::now(),
                last_activity_at: Utc::now(),
                published_at: None,
            },
            evidence,
            username: "Hexze".into(),
            submitter_name: "submitter".into(),
        }
    }

    fn vote(voter_id: i64, kind: VoteKind) -> Vote {
        Vote {
            id: voter_id,
            review_id: 1,
            voter_id,
            revision: 1,
            kind,
            reason: None,
            disposition: "active".into(),
            cast_at: Utc::now(),
            first_kind: kind,
            after_dispute: false,
        }
    }

    fn post(loaded: &Loaded, votes: &[Vote]) -> String {
        let view = public_post(
            loaded,
            &PostState {
                revise_supporters: 0,
                votes,
                paused: false,
                edited_at: Some(Utc::now()),
            },
            &MediaUrls::attached(),
        );
        assert_sendable(&view);
        serde_json::to_string(&view).unwrap()
    }

    fn evidence() -> Vec<Evidence> {
        vec![
            piece(1, EvidenceKind::Replay),
            piece(2, EvidenceKind::Media),
            piece(3, EvidenceKind::Replay),
        ]
    }

    #[test]
    fn a_resolved_post_folds_evidence_and_voters() {
        let votes = [
            vote(2, VoteKind::Accept),
            vote(3, VoteKind::Accept),
            vote(4, VoteKind::Reject),
        ];
        let shown = post(&loaded(ReviewStatus::Accepted, evidence()), &votes);
        assert!(shown.contains("Resolved by <@9>. 2 accepts, 1 reject"));
        assert!(shown.contains("2 replays, 1 image"));
        assert!(shown.contains("**Accepted by** <@2>, <@3>"));
        assert!(shown.contains("**Rejected by** <@4>"));
        assert!(shown.contains("attachment://Hexze_2.png"));
    }

    #[test]
    fn an_open_post_reveals_no_votes_and_folds_nothing() {
        let shown = post(
            &loaded(ReviewStatus::Open, evidence()),
            &[vote(2, VoteKind::Accept)],
        );
        assert!(!shown.contains("<@2>") && !shown.contains("\"type\":24"));
    }

    #[test]
    fn a_voided_post_reveals_no_votes() {
        let shown = post(
            &loaded(ReviewStatus::Voided, evidence()),
            &[vote(2, VoteKind::Accept)],
        );
        assert!(!shown.contains("<@2>") && shown.contains("Voided by <@9>"));
    }

    fn info(loaded: &Loaded, votes: Vec<Vote>) -> String {
        let request = RevisionRequest {
            id: 1,
            review_id: 1,
            author_id: 7,
            tag_type: "sniper".into(),
            reason: "r".repeat(120),
            message_id: None,
            status: database::RequestStatus::Open,
            applied_by: None,
            created_at: Utc::now(),
            resolved_at: None,
            tally: database::RequestTally { yes: 2, no: 1 },
        };
        let view = review_info(
            loaded,
            &ReviewInfo {
                submitter: None,
                votes,
                requests: vec![request; MAX_LISTED_REQUESTS + 1],
                edits: 1,
                paused: false,
            },
        );
        assert_sendable(&view);
        serde_json::to_string(&view).unwrap()
    }

    #[test]
    fn review_info_names_an_anonymous_submitter_and_open_voters() {
        let mut review = loaded(ReviewStatus::Open, evidence());
        review.review.hide_username = true;
        review.revision.revision = 2;
        let mut switched = vote(3, VoteKind::Reject);
        switched.first_kind = VoteKind::Accept;
        switched.revision = 2;
        let shown = info(&review, vec![vote(2, VoteKind::Accept), switched]);
        assert!(shown.contains("Submitted anonymously by <@1>"));
        let (accepts, rejects) = shown.split_once("Reject [1]").unwrap();
        assert!(accepts.contains("Accept [1]") && accepts.contains("<@2>"));
        assert!(accepts.contains("before the last edit") && !accepts.contains("switched sides"));
        assert!(rejects.contains("<@3>") && rejects.contains("switched sides"));
        assert!(rejects.contains("Open Revisions [5]"));
        assert!(rejects.contains("Suggested by <@7>. 2 yes, 1 no"));
    }

    #[test]
    fn review_info_says_how_a_closed_review_ended() {
        let accepted = info(
            &loaded(ReviewStatus::Accepted, evidence()),
            vec![vote(2, VoteKind::Accept)],
        );
        assert!(accepted.contains("Resolved by <@9>. 1 accept") && accepted.contains("<@2>"));
        let voided = info(&loaded(ReviewStatus::Voided, evidence()), Vec::new());
        assert!(voided.contains("Voided by <@9>") && !voided.contains("Accept ["));
    }

    #[test]
    fn evidence_starts_open_only_until_staff_confirm() {
        let mut review = loaded(ReviewStatus::Accepted, evidence());
        assert!(!post(&review, &[]).contains("\"expanded\":true"));
        review.review.confirm = Some(ConfirmState::Pending);
        assert!(post(&review, &[]).contains("\"expanded\":true"));
    }

    #[test]
    fn the_editor_fits_discords_limits_on_every_page() {
        for count in [0, 1, 5, 6, 12] {
            let pieces: Vec<Evidence> = (0..count)
                .map(|id| piece(id, EvidenceKind::Media))
                .collect();
            let previews = pieces
                .iter()
                .map(|p| (p.id, "https://example.com/a.png".to_string()))
                .collect();
            let loaded = loaded(ReviewStatus::Open, pieces);
            for page in 0..4 {
                let view = evidence_manager(&loaded, page, &previews, Some("notice"));
                assert_sendable(&view);
                let json = serde_json::to_string(&view).unwrap();
                let mut ids: Vec<&str> = json.split("\"custom_id\":\"").skip(1).collect();
                ids.iter_mut()
                    .for_each(|id| *id = id.split('"').next().unwrap());
                let total = ids.len();
                ids.sort_unstable();
                ids.dedup();
                assert_eq!(ids.len(), total, "{count} pieces, page {page}");
            }
        }
    }

    #[test]
    fn pieces_are_numbered_by_kind() {
        let evidence = evidence();
        let labels: Vec<String> = evidence.iter().map(|e| piece_label(&evidence, e)).collect();
        assert_eq!(labels, ["Replay 1", "Media 1", "Replay 2"]);
    }
}
