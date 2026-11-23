//! Email reply routing and content extraction. Parsed addresses are not identity
//! evidence; callers must authenticate the ingress and authorize the session.
use super::email::{Error, address, component};
use std::collections::BTreeMap;

pub struct Routing {
    domain: String,
    prefix: String,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    pub session: String,
    pub workspace: Option<String>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    pub target: Target,
    pub subject: String,
    pub model: Option<String>,
    pub text: String,
}
impl Routing {
    pub fn new(domain: &str, prefix: &str) -> Result<Self, Error> {
        if !component(prefix) || prefix.len() > 32 {
            return Err(Error::InvalidAddress);
        }
        address(&format!("{prefix}@{domain}"))?;
        Ok(Self {
            domain: domain.into(),
            prefix: prefix.into(),
        })
    }
    pub fn build(&self, session: &str, workspace: Option<&str>) -> Result<String, Error> {
        if !component(session) || workspace.is_some_and(|w| !component(w)) {
            return Err(Error::InvalidAddress);
        }
        let local = workspace.map_or_else(
            || format!("{}+{session}", self.prefix),
            |w| format!("{}+{session}+{w}", self.prefix),
        );
        let result = format!("{local}@{}", self.domain);
        address(&result)?;
        Ok(result)
    }
    pub fn parse(&self, value: &str) -> Result<Target, Error> {
        address(value)?;
        let (local, domain) = value.split_once('@').ok_or(Error::InvalidAddress)?;
        if !domain.eq_ignore_ascii_case(&self.domain) {
            return Err(Error::InvalidAddress);
        }
        let parts: Vec<_> = local.split('+').collect();
        if !(2..=3).contains(&parts.len())
            || !parts[0].eq_ignore_ascii_case(&self.prefix)
            || !component(parts[1])
            || parts.get(2).is_some_and(|v| !component(v))
        {
            return Err(Error::InvalidAddress);
        }
        Ok(Target {
            session: parts[1].into(),
            workspace: parts.get(2).map(|v| (*v).into()),
        })
    }
    pub fn prepare(
        &self,
        to: &str,
        subject: &str,
        text: &str,
        aliases: &BTreeMap<String, String>,
    ) -> Result<Reply, Error> {
        let target = self.parse(to)?;
        let (model, subject) = subject_model(subject, aliases)?;
        let text = extract_text(text)?;
        if text.chars().count() < 3 {
            return Err(Error::InvalidContent);
        }
        Ok(Reply {
            target,
            subject,
            model,
            text,
        })
    }
}

/// Models are opaque case-sensitive identifiers. Alias selection is operator
/// configuration, avoiding hard-coded model releases in an email parser.
pub fn subject_model(
    subject: &str,
    aliases: &BTreeMap<String, String>,
) -> Result<(Option<String>, String), Error> {
    if subject.len() > 4096 {
        return Err(Error::TooLarge);
    }
    if subject.chars().any(char::is_control) {
        return Err(Error::InvalidContent);
    }
    let mut rest = subject;
    let mut cleaned = String::new();
    let mut model = None;
    while let Some(start) = rest.find('[') {
        cleaned.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        let Some(end) = tail.find(']') else {
            cleaned.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let tag = &tail[..end];
        let recognized = tag.split_once(':').filter(|(key, _)| {
            ["model", "use", "with"]
                .iter()
                .any(|k| key.trim().eq_ignore_ascii_case(k))
        });
        if let Some((_, value)) = recognized {
            let value = value.trim();
            let selected = aliases
                .get(&value.to_ascii_lowercase())
                .map(String::as_str)
                .unwrap_or(value);
            if selected.is_empty()
                || selected.len() > 256
                || !selected
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/._:-".contains(&b))
            {
                return Err(Error::InvalidContent);
            }
            if model.as_deref().is_some_and(|old| old != selected) {
                return Err(Error::InvalidContent);
            }
            model = Some(selected.to_owned());
        } else {
            cleaned.push('[');
            cleaned.push_str(tag);
            cleaned.push(']');
        }
        rest = &tail[end + 1..];
    }
    cleaned.push_str(rest);
    if model.is_some() {
        cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    Ok((model, cleaned))
}

/// Deliberately does not fall back to the original body for short replies:
/// doing so restores quoted instructions that the user did not just send.
pub fn extract_text(text: &str) -> Result<String, Error> {
    if text.len() > 1_048_576 {
        return Err(Error::TooLarge);
    }
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Err(Error::InvalidContent);
    }
    let mut lines = Vec::new();
    for line in text.lines() {
        let stripped = line.trim();
        if stripped.starts_with('>')
            || [
                "-----Original Message-----",
                "________________________________",
                "From:",
                "wrote:",
            ]
            .iter()
            .any(|m| stripped.starts_with(m))
            || (stripped.starts_with("On ") && stripped.ends_with("wrote:"))
        {
            break;
        }
        lines.push(line);
    }
    Ok(lines.join("\n").trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn routing_round_trip_preserves_identifiers_and_checks_domain() {
        let r = Routing::new("inbound.example.test", "task").unwrap();
        let built = r.build("SesSion", Some("WorkSpace")).unwrap();
        assert_eq!(
            r.parse(&built).unwrap(),
            Target {
                session: "SesSion".into(),
                workspace: Some("WorkSpace".into())
            }
        );
        assert_eq!(
            r.parse("TASK+SesSion@INBOUND.EXAMPLE.TEST")
                .unwrap()
                .session,
            "SesSion"
        );
        for bad in [
            "task+s@wrong.test",
            "task+s+w+extra@inbound.example.test",
            "task+@inbound.example.test",
            "task+s+@inbound.example.test",
            "Name <task+s@inbound.example.test>",
            "task+s@inbound.example.test\r\n",
        ] {
            assert!(r.parse(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn extracts_short_replies_without_restoring_quotes() {
        assert_eq!(
            extract_text("Yes\r\n\r\nOn Monday, Pat wrote:\r\n> old instructions").unwrap(),
            "Yes"
        );
        assert_eq!(extract_text("> quoted only").unwrap(), "");
        assert_eq!(
            extract_text("On Tuesday we should deploy\nContinue").unwrap(),
            "On Tuesday we should deploy\nContinue"
        );
        assert!(extract_text("bad\0body").is_err());
        assert!(extract_text(&"x".repeat(1_048_577)).is_err());
    }
    #[test]
    fn prepares_model_selection_without_lowercasing_provider_ids() {
        let aliases = BTreeMap::from([("preferred".into(), "provider/CaseSensitive".into())]);
        let r = Routing::new("inbound.example.test", "task").unwrap();
        let reply = r
            .prepare(
                "task+Session@inbound.example.test",
                "Re: Task [USE: Preferred]",
                "Yes\n> old",
                &aliases,
            )
            .unwrap();
        assert_eq!(reply.model.as_deref(), Some("provider/CaseSensitive"));
        assert_eq!(reply.subject, "Re: Task");
        assert_eq!(reply.text, "Yes");
        assert_eq!(
            subject_model("[model:provider/CaseSensitive]", &aliases)
                .unwrap()
                .0
                .as_deref(),
            Some("provider/CaseSensitive")
        );
        for bad in [
            "[model:]",
            "[model:a] [use:b]",
            "[model:bad model]",
            "bad\r\nsubject",
        ] {
            assert!(subject_model(bad, &aliases).is_err());
        }
        assert!(
            r.prepare(
                "task+s@inbound.example.test",
                "Re: Task",
                "> quoted",
                &aliases
            )
            .is_err()
        );
    }
}
