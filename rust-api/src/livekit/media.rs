//! Legacy media-command intent parsing. Text never supplies authenticated identity.
use super::{Error, Role};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Create,
    Join,
    Info,
    List,
    Help,
}
pub struct Command {
    pub action: Action,
    pub room: Option<String>,
    pub role: Role,
}
pub fn parse(text: &str) -> Result<Command, Error> {
    if text.len() > 16384 || text.contains('\0') {
        return Err(Error::Invalid);
    }
    let lower = text.to_ascii_lowercase();
    let action = if [
        "create media",
        "start video",
        "start audio",
        "create room",
        "new session",
        "video call",
        "audio call",
    ]
    .iter()
    .any(|s| lower.contains(s))
    {
        Action::Create
    } else if ["join room", "join session", "connect to"]
        .iter()
        .any(|s| lower.contains(s))
    {
        Action::Join
    } else if ["list rooms", "show rooms"]
        .iter()
        .any(|s| lower.contains(s))
    {
        Action::List
    } else if ["room info", "room details"]
        .iter()
        .any(|s| lower.contains(s))
    {
        Action::Info
    } else {
        Action::Help
    };
    let role = if lower.contains("admin") {
        Role::Admin
    } else if lower.contains("moderator") || lower.contains("mod") {
        Role::Moderator
    } else if lower.contains("publisher") || lower.contains("presenter") {
        Role::Publisher
    } else if lower.contains("viewer") || lower.contains("watch") {
        Role::Viewer
    } else {
        Role::Participant
    };
    // For the info command, skip its verb before looking for the room argument.
    let room_text = if action == Action::Info {
        lower
            .find("room info")
            .map(|i| (&text[i + 9..], &lower[i + 9..]))
            .or_else(|| {
                lower
                    .find("room details")
                    .map(|i| (&text[i + 12..], &lower[i + 12..]))
            })
    } else {
        None
    };
    let room = if let Some((original, _)) = room_text {
        let original = original.trim_start();
        extract(original, &original.to_ascii_lowercase()).or_else(|| identifier(original))
    } else {
        extract(text, &lower)
    };
    if room.as_ref().is_some_and(|r| r.len() > 512) {
        return Err(Error::Invalid);
    }
    Ok(Command { action, room, role })
}
fn identifier(text: &str) -> Option<String> {
    let end = text
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || b"_-".contains(b))
        .count();
    (end > 0).then(|| text[..end].into())
}
fn extract(original: &str, lower: &str) -> Option<String> {
    for word in ["room", "session", "called"] {
        for (start, _) in lower.match_indices(word) {
            let suffix = &original[start + word.len()..];
            if !suffix.chars().next().is_some_and(char::is_whitespace) {
                continue;
            }
            if let Some(room) = identifier(suffix.trim_start()) {
                return Some(room);
            }
        }
    }
    None
}
impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Moderator => "moderator",
            Self::Publisher => "publisher",
            Self::Participant => "participant",
            Self::Viewer => "viewer",
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_preserve_rooms_and_roles_without_identity_claims() {
        for (text, action, room, role) in [
            (
                "start video call room MyRoom",
                Action::Create,
                Some("MyRoom"),
                Role::Participant,
            ),
            (
                "join room MyRoom as moderator",
                Action::Join,
                Some("MyRoom"),
                Role::Moderator,
            ),
            (
                "room info MyRoom",
                Action::Info,
                Some("MyRoom"),
                Role::Participant,
            ),
            (
                "room details room MyRoom",
                Action::Info,
                Some("MyRoom"),
                Role::Participant,
            ),
            ("show rooms", Action::List, None, Role::Participant),
            ("help", Action::Help, None, Role::Participant),
        ] {
            let c = parse(text).unwrap();
            assert_eq!(c.action, action);
            assert_eq!(c.room.as_deref(), room);
            assert_eq!(c.role, role);
        }
        assert!(parse(&"x".repeat(16385)).is_err());
        assert!(parse("join room a\0b").is_err());
    }
}
