//! Canonical identifiers and human-readable field validation.
//! ```rust
//! assert!(codetether_api::boards::keys::validate_board_key("DEV"));
//! ```
/// Normalize a user-supplied board key by uppercasing and stripping spaces, hyphens, and underscores.
/// ```rust
/// assert_eq!(codetether_api::boards::keys::normalize_board_key("new-board"), "NEWBOARD");
/// ```
pub fn normalize_board_key(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' ' | '\t'))
        .map(|c| c.to_ascii_uppercase())
        .collect()
}
/// Accept 2–16 ASCII letters/digits with an uppercase letter first.
/// ```rust
/// assert!(codetether_api::boards::keys::validate_board_key("A2"));
/// ```
pub fn validate_board_key(key: &str) -> bool {
    (2..=16).contains(&key.len()) && key.as_bytes()[0].is_ascii_uppercase()
        && key.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}
/// Format a validated board key and positive sequence number.
/// ```rust
/// assert_eq!(codetether_api::boards::keys::format_ticket_key("AB", 7).as_deref(), Some("AB-7"));
/// ```
pub fn format_ticket_key(board_key: &str, number: u64) -> Option<String> {
    (validate_board_key(board_key) && number > 0).then(|| format!("{board_key}-{number}"))
}
/// Parse a canonical ticket key; signs, extra separators and leading zeros fail.
/// ```rust
/// assert_eq!(codetether_api::boards::keys::parse_ticket_key("AB-7"), Some(("AB", 7)));
/// ```
pub fn parse_ticket_key(key: &str) -> Option<(&str, u64)> {
    let (board, number) = key.split_once('-')?;
    if !validate_board_key(board) || number.is_empty() || number.starts_with('0')
        || !number.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let number = number.parse::<u64>().ok()?;
    (number > 0).then_some((board, number))
}
/// Accept 1–64 lowercase ASCII slug characters, beginning with a letter/digit.
/// ```rust
/// assert!(codetether_api::boards::keys::validate_slug("release_1-2"));
/// ```
pub fn validate_slug(slug: &str) -> bool {
    let allowed_start = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=64).contains(&slug.len()) && allowed_start(slug.as_bytes()[0])
        && slug.bytes().all(|b| allowed_start(b) || matches!(b, b'_' | b'-'))
}
/// Require trimmed non-emptiness, at most 300 Unicode characters and no controls.
/// ```rust
/// assert!(codetether_api::boards::keys::validate_title("Fix login"));
/// ```
pub fn validate_title(title: &str) -> bool {
    !title.trim().is_empty() && title.chars().count() <= 300
        && !title.chars().any(char::is_control)
}