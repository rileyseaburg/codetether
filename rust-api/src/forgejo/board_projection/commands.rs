//! Pure slash-command parsing, without authorization or execution.
//! ```rust
//! use codetether_api::forgejo::board_projection::commands::*;
//! assert_eq!(parse_slash_command("/ct retry"), Some(SlashCommand::Retry));
//! ```
use crate::{boards::Priority, forgejo::board_correlation::extract_echo_marker};
/// An explicit board command; block reasons contain at most 300 characters.
/// ```rust
/// use codetether_api::forgejo::board_projection::commands::SlashCommand;
/// assert_eq!(SlashCommand::Block(None), SlashCommand::Block(None));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlashCommand { Claim, Retry, Block(Option<String>), SetPriority(Priority) }
/// Return the first recognized line-leading command, ignoring bot echoes.
/// LF and CRLF delimit lines; all other control characters reject the comment.
/// ```rust
/// use codetether_api::forgejo::board_projection::{parse_slash_command, SlashCommand};
/// assert_eq!(parse_slash_command("hello\n/CT claim"), Some(SlashCommand::Claim));
/// assert_eq!(parse_slash_command("/ct priority P5"), None);
/// ```
pub fn parse_slash_command(body: &str) -> Option<SlashCommand> {
    if extract_echo_marker(body).is_some() { return None; }
    if body.replace("\r\n", "\n").chars().any(|c| c.is_control() && c != '\n') { return None; }
    for line in body.lines() {
        let Some(prefix) = line.get(..4) else { continue; };
        if !prefix.eq_ignore_ascii_case("/ct ") { continue; }
        let command = line[4..].trim();
        let (verb, rest) = command.split_once(' ').unwrap_or((command, ""));
        let rest = rest.trim();
        match verb.to_ascii_lowercase().as_str() {
            "claim" if rest.is_empty() => return Some(SlashCommand::Claim),
            "retry" if rest.is_empty() => return Some(SlashCommand::Retry),
            "block" => return Some(SlashCommand::Block((!rest.is_empty()).then(|| rest.chars().take(300).collect()))),
            "priority" => {
                let level = rest.strip_prefix('P').or_else(|| rest.strip_prefix('p')).unwrap_or(rest);
                if let [b @ b'0'..=b'4'] = level.as_bytes() {
                    return Priority::new(*b - b'0').map(SlashCommand::SetPriority);
                }
            }
            _ => {}
        }
    }
    None
}