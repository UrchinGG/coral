//! Finding a review's media on its post.

use std::collections::{HashMap, HashSet};

use database::{Evidence, EvidenceKind};

use super::face_filename;
use super::render::MediaUrls;
use crate::utils::discord_media::MessageMedia;

pub struct Matched<'a> {
    /// The file of each piece, by evidence id.
    pub files: HashMap<i64, &'a MessageMedia>,
    /// Pieces the post has no file for. Showing one makes Discord refuse the whole post.
    pub absent: HashSet<i64>,
}

/// Matches media evidence to the files on the post. The saved attachment id decides;
/// a piece without a usable one is found by its filename, or by its place in the gallery when
/// exactly as many files as pieces are left. When no file is left, the remaining pieces are absent.
/// `uploading` names files that are not on the post yet.
pub fn match_media<'a>(
    evidence: &[Evidence],
    posted: &'a [MessageMedia],
    uploading: &[&str],
) -> Matched<'a> {
    let mut found = HashMap::new();
    let mut taken = HashSet::new();
    let mut lost = Vec::new();
    for piece in evidence.iter().filter(|e| e.kind == EvidenceKind::Media) {
        let by_id = piece.attachment_id.and_then(|id| {
            posted
                .iter()
                .find(|m| m.in_gallery && m.attachment_id.get() == id as u64)
        });
        match by_id {
            Some(file) => {
                taken.insert(file.attachment_id);
                found.insert(piece.id, file);
            }
            None if piece.attachment_id.is_none() && is_uploading(piece, uploading) => {}
            None => lost.push(piece),
        }
    }
    lost.retain(|piece| {
        let by_name = posted.iter().find(|m| {
            m.in_gallery
                && !taken.contains(&m.attachment_id)
                && piece.filename.as_deref() == Some(m.filename.as_str())
        });
        if let Some(file) = by_name {
            taken.insert(file.attachment_id);
            found.insert(piece.id, file);
        }
        by_name.is_none()
    });
    let left: Vec<&MessageMedia> = posted
        .iter()
        .filter(|m| m.in_gallery && !taken.contains(&m.attachment_id))
        .collect();
    let mut absent = HashSet::new();
    if lost.len() == left.len() {
        found.extend(lost.iter().map(|piece| piece.id).zip(left));
    } else if left.is_empty() {
        for piece in lost {
            absent.insert(piece.id);
            let name = piece.filename.as_deref().unwrap_or_default();
            if piece.attachment_id.is_some() {
                tracing::warn!("Media {name} of review {} left its post", piece.review_id);
            } else {
                tracing::info!(
                    "Media {name} of review {} never reached its post",
                    piece.review_id
                );
            }
        }
    } else if let Some(piece) = lost.first() {
        let names = |files: Vec<&str>| files.join(", ");
        tracing::warn!(
            "Media of review {} is not on its post: missing [{}], unmatched on the post [{}]",
            piece.review_id,
            names(lost.iter().filter_map(|p| p.filename.as_deref()).collect()),
            names(left.iter().map(|m| m.filename.as_str()).collect()),
        );
    }
    Matched {
        files: found,
        absent,
    }
}

fn is_uploading(piece: &Evidence, uploading: &[&str]) -> bool {
    piece
        .filename
        .as_deref()
        .is_some_and(|name| uploading.contains(&name))
}

pub fn media_urls(matched: &Matched<'_>, posted: &[MessageMedia], player_uuid: &str) -> MediaUrls {
    MediaUrls {
        evidence: matched
            .files
            .iter()
            .map(|(id, file)| (*id, file.url.clone()))
            .collect(),
        face: posted
            .iter()
            .find(|m| !m.in_gallery && m.filename == face_filename(player_uuid))
            .map(|m| m.url.clone()),
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use serenity::all::AttachmentId;

    use super::*;

    fn piece(id: i64, filename: &str, attachment_id: Option<i64>) -> Evidence {
        Evidence {
            id,
            review_id: 1,
            revision: 1,
            kind: EvidenceKind::Media,
            replay_id: None,
            replay_ts: None,
            filename: Some(filename.into()),
            content_type: None,
            attachment_message_id: None,
            attachment_id,
            note: None,
            added_by: 1,
            added_at: Utc::now(),
            position: id as i32,
        }
    }

    fn file(id: u64, filename: &str) -> MessageMedia {
        MessageMedia {
            attachment_id: AttachmentId::new(id),
            filename: filename.into(),
            url: format!("https://cdn/{id}"),
            in_gallery: true,
            loading_state: None,
        }
    }

    fn ids(evidence: &[Evidence], posted: &[MessageMedia], uploading: &[&str]) -> Vec<(i64, u64)> {
        let mut ids: Vec<(i64, u64)> = match_media(evidence, posted, uploading)
            .files
            .into_iter()
            .map(|(id, file)| (id, file.attachment_id.get()))
            .collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn a_saved_id_wins_over_the_filename() {
        let posted = [file(8, "A_2.png"), file(9, "A_1.png")];
        let evidence = [piece(1, "A_1.png", Some(8)), piece(2, "A_2.png", Some(9))];
        assert_eq!(ids(&evidence, &posted, &[]), [(1, 8), (2, 9)]);
    }

    #[test]
    fn a_file_without_a_usable_id_is_found_by_name() {
        let posted = [file(8, "A_1.mp4"), file(9, "A_2.png")];
        let evidence = [piece(1, "A_1.mp4", None), piece(2, "A_2.png", Some(77))];
        assert_eq!(ids(&evidence, &posted, &[]), [(1, 8), (2, 9)]);
    }

    #[test]
    fn a_renamed_file_is_found_by_place_only_when_nothing_else_fits() {
        let evidence = [piece(1, "A_1.mp4", None), piece(2, "A_2.png", Some(9))];
        let posted = [file(8, "other.mp4"), file(9, "A_2.png")];
        assert_eq!(ids(&evidence, &posted, &[]), [(1, 8), (2, 9)]);
        let extra = [file(7, "x.png"), file(8, "y.mp4"), file(9, "A_2.png")];
        assert_eq!(ids(&evidence, &extra, &[]), [(2, 9)]);
    }

    #[test]
    fn a_new_upload_never_takes_the_place_of_a_removed_file() {
        let posted = [file(8, "A_1.png")];
        let evidence = [piece(2, "A_1.png", None)];
        let matched = match_media(&evidence, &posted, &["A_1.png"]);
        assert!(matched.files.is_empty() && matched.absent.is_empty());
    }

    #[test]
    fn a_piece_is_absent_only_when_no_file_could_be_it() {
        let evidence = [piece(1, "A_1.mp4", None), piece(2, "A_2.png", Some(9))];
        let absent = |posted: &[MessageMedia]| {
            let mut ids: Vec<i64> = match_media(&evidence, posted, &[])
                .absent
                .into_iter()
                .collect();
            ids.sort_unstable();
            ids
        };
        assert_eq!(absent(&[]), [1, 2]);
        assert_eq!(absent(&[file(9, "A_2.png")]), [1]);
        assert!(absent(&[file(7, "x.png"), file(8, "y.mp4"), file(9, "A_2.png")]).is_empty());
    }

    #[test]
    fn the_face_is_never_evidence() {
        let mut face = file(7, &face_filename("abc"));
        face.in_gallery = false;
        let posted = [face, file(8, "A_1.mp4")];
        let matched = match_media(&[piece(1, "A_1.mp4", None)], &posted, &[]);
        let urls = media_urls(&matched, &posted, "abc");
        assert_eq!(urls.evidence[&1], "https://cdn/8");
        assert_eq!(urls.face.as_deref(), Some("https://cdn/7"));
    }
}
