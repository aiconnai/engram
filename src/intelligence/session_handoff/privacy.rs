/// Find the byte offset of an ASCII needle in `haystack` using ASCII
/// case-insensitive matching. Because ASCII bytes never appear inside
/// multi-byte UTF-8 sequences, returned offsets are always valid UTF-8
/// character boundaries (Invariant #28).
fn find_ascii_case_insensitive(haystack: &str, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
}

pub(super) fn strip_private_content(content: &str) -> String {
    const OPEN: &[u8] = b"<private>";
    const CLOSE: &[u8] = b"</private>";

    let mut result = String::with_capacity(content.len());
    let mut remaining = content;
    while let Some(start) = find_ascii_case_insensitive(remaining, OPEN) {
        result.push_str(&remaining[..start]);
        let after_open = &remaining[start + OPEN.len()..];
        if let Some(end_offset) = find_ascii_case_insensitive(after_open, CLOSE) {
            remaining = &after_open[end_offset + CLOSE.len()..];
        } else {
            return result;
        }
    }
    result.push_str(remaining);
    result
}
