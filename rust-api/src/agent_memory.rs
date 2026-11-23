//! Legacy memory commands with bounded keys/values and explicit operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Store { key: String, value: String },
    Get(String),
    List,
    Delete(String),
    Reply(&'static str),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid;
impl Command {
    pub fn writes(&self) -> bool {
        matches!(self, Self::Store { .. } | Self::Delete(_))
    }
}
fn space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}
fn verb<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    text.match_indices(word).find_map(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = &text[i + word.len()..];
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_')
            || after
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            None
        } else {
            Some(after)
        }
    })
}
fn key(value: &str) -> Result<String, Invalid> {
    let value = value.trim_matches(space);
    if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        Err(Invalid)
    } else {
        Ok(value.into())
    }
}
pub fn parse(text: &str) -> Result<Command, Invalid> {
    if text.len() > 16384 || text.contains('\0') {
        return Err(Invalid);
    }
    let lower = text.to_lowercase();
    for word in ["store", "save", "remember"] {
        if let Some(suffix) = verb(&lower, word) {
            if let Some(suffix) = suffix.strip_prefix(' ')
                && let Some((value, name)) =
                    suffix.split('\n').next().unwrap_or("").rsplit_once(" as ")
            {
                let value = value.trim_matches(space);
                if value.is_empty() || value.len() > 8192 {
                    return Err(Invalid);
                }
                return Ok(Command::Store {
                    key: key(name)?,
                    value: value.into(),
                });
            }
            return Ok(Command::Reply(
                "Please use the format: 'store [value] as [key]' or 'save [value] as [key]'",
            ));
        }
    }
    for (words, delete) in [
        (&["retrieve", "get", "recall"][..], false),
        (&["delete", "remove", "forget"][..], true),
    ] {
        for word in words {
            if let Some(suffix) = verb(&lower, word) {
                if let Some(suffix) = suffix.strip_prefix(' ') {
                    let name = key(suffix.split('\n').next().unwrap_or(""))?;
                    return Ok(if delete {
                        Command::Delete(name)
                    } else {
                        Command::Get(name)
                    });
                }
                return Ok(Command::Reply(if delete {
                    "Please specify what you'd like to delete: 'delete [key]' or 'remove [key]'"
                } else {
                    "Please specify what you'd like to retrieve: 'retrieve [key]' or 'get [key]'"
                }));
            }
        }
    }
    if ["list", "show"]
        .iter()
        .any(|word| verb(&lower, word).is_some())
    {
        return Ok(Command::List);
    }
    Ok(Command::Reply(
        "I can help you store, retrieve, list, or delete information. Please specify what you'd like me to do.",
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_preserve_lowercase_and_greedy_store_separator() {
        assert_eq!(
            parse("Please STORE Value As Last AS Key").unwrap(),
            Command::Store {
                key: "key".into(),
                value: "value as last".into()
            }
        );
        assert_eq!(parse("GET Key").unwrap(), Command::Get("key".into()));
        assert_eq!(parse("forget key").unwrap(), Command::Delete("key".into()));
        assert_eq!(parse("show keys").unwrap(), Command::List);
        assert!(matches!(parse("target"), Ok(Command::Reply(_))));
    }
    #[test]
    fn invalid_memory_inputs_are_bounded() {
        for text in [
            "x".repeat(16385),
            format!("get {}", "x".repeat(513)),
            format!("store {} as key", "x".repeat(8193)),
            "get \0".into(),
            "store x as   ".into(),
        ] {
            assert_eq!(parse(&text), Err(Invalid));
        }
    }
}
