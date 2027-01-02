//! What a file in a recording's recovery folder is, by its name.

/// Parses a recovery chunk (`.mp3`, `.aac` or `.gap`, 4 numeric fields) or partial (`.part`, 3 numeric fields)
/// filename into `(capture_started_at, is_partial)`.
pub(in crate::meeting) fn parse_chunk_name(name: &str) -> Option<(u64, bool)> {
    let (stem, expected_parts, is_part) = if let Some(stem) = name
        .strip_suffix(".mp3")
        .or_else(|| name.strip_suffix(".aac"))
        .or_else(|| name.strip_suffix(".gap"))
    {
        (stem, 4, false)
    } else {
        (name.strip_suffix(".part")?, 3, true)
    };
    let mut parts = stem.split('-');
    let capture_started_at = parts.next()?.parse::<u64>().ok()?;
    let mut count = 1;
    for part in parts {
        part.parse::<u64>().ok()?;
        count += 1;
    }
    (count == expected_parts).then_some((capture_started_at, is_part))
}
