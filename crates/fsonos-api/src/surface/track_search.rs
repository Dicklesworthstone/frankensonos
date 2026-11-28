//! Title, creator and album matching shared by active and saved Sonos queues.
use crate::Failure;
use fsonos_types::text::normalize;

pub(super) const MAX_QUERY_BYTES: usize = 1024;
pub(super) const MAX_QUERY_TERMS: usize = 32;

pub(super) fn query(value: &str) -> Result<String, Failure> {
    if value.len() > MAX_QUERY_BYTES || value.chars().any(char::is_control) {
        return Err(Failure::invalid(format!(
            "query must be at most {MAX_QUERY_BYTES} bytes without control characters"
        )));
    }
    let normalized = normalize(value);
    let terms = normalized.split_whitespace().count();
    if terms == 0 || terms > MAX_QUERY_TERMS {
        return Err(Failure::invalid(format!(
            "query must contain 1 to {MAX_QUERY_TERMS} words of a title, artist or album"
        )));
    }
    Ok(normalized)
}

pub(super) fn matches(
    terms: &[&str],
    title: &str,
    creator: Option<&str>,
    album: Option<&str>,
) -> bool {
    let fields = [
        normalize(title),
        normalize(creator.unwrap_or_default()),
        normalize(album.unwrap_or_default()),
    ];
    terms
        .iter()
        .all(|term| fields.iter().any(|field| field.contains(*term)))
}
