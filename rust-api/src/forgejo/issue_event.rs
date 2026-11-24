//! Signed issue mentions. Extracts task intent without trusting payload routing.
use super::webhook::{self, Error};
use crate::{
    github::mention::Mentions,
    http::Request,
    json::{self, Object, Value},
};

pub struct Event {
    issue: u64,
    comment: u64,
    event: &'static str,
    context: Object,
    digest: String,
}
impl Event {
    pub fn issue_number(&self) -> u64 {
        self.issue
    }
    pub fn delivery_key(&self) -> String {
        if self.comment == 0 {
            format!("{}#{}:issues:body", self.repository(), self.issue)
        } else {
            format!(
                "{}#{}:comment:{}",
                self.repository(),
                self.issue,
                self.comment
            )
        }
    }
    pub fn event(&self) -> &str {
        self.event
    }
    pub fn context(&self) -> &Object {
        &self.context
    }
    pub fn digest(&self) -> &str {
        &self.digest
    }
    pub fn repository(&self) -> &str {
        match &self.context["repo"] {
            Value::String(s) => s,
            _ => unreachable!(),
        }
    }
}
fn field<'a>(root: &'a Object, path: &[&str]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    let mut value = root.get(*first)?;
    for name in rest {
        let Value::Object(object) = value else {
            return None;
        };
        value = object.get(*name)?;
    }
    Some(value)
}
fn text<'a>(root: &'a Object, path: &[&str], limit: usize) -> Result<&'a str, Error> {
    match field(root, path) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(s)) if s.len() <= limit && !s.contains('\0') => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn number(value: Option<&Value>) -> Result<u64, Error> {
    let Some(Value::Number(value)) = value else {
        return Err(Error::Invalid);
    };
    value
        .as_str()
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)
}
fn login<'a>(root: &'a Object, path: &[&str]) -> Result<&'a str, Error> {
    let Some(Value::Object(user)) = field(root, path) else {
        return Ok("");
    };
    let login = text(user, &["login"], 255)?;
    if login.is_empty() {
        text(user, &["username"], 255)
    } else {
        Ok(login)
    }
}
/// Authenticating the source is separate from repository enrollment and tenant
/// authorization. The caller supplies configured bot names, never webhook data.
pub fn verify(
    request: &Request,
    secret: &[u8],
    mentions: &Mentions,
    bot_login: &str,
) -> Result<Option<Event>, Error> {
    webhook::verify_signature(request, secret)?;
    let event = webhook::header(request, &["x-forgejo-event", "x-gitea-event"])?;
    from_payload(event, &request.body, mentions, bot_login)
}
/// Shared by authenticated provider recovery, authorized legacy transfer and signed intake.
pub(super) fn from_payload(
    event: &str,
    raw: &[u8],
    mentions: &Mentions,
    bot_login: &str,
) -> Result<Option<Event>, Error> {
    let (event, author, opening) = match event {
        "issues" | "issue" => ("issues", "issue", true),
        "issue_comment" => ("issue_comment", "comment", false),
        "pull_request_comment" => ("pull_request_comment", "comment", false),
        _ => return Ok(None),
    };
    let Value::Object(root) = json::parse(std::str::from_utf8(raw).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    let action = text(&root, &["action"], 32)?;
    if (opening && action != "opened") || (!opening && !matches!(action, "created" | "edited")) {
        return Ok(None);
    }
    let sender = login(&root, &["sender"])?;
    let author_login = login(&root, &[author, "user"])?;
    if [sender, author_login].iter().any(|name| {
        !name.is_empty() && (mentions.is_alias(name) || name.eq_ignore_ascii_case(bot_login))
    }) {
        return Ok(None);
    }
    let body = text(&root, &[author, "body"], 256 * 1024)?;
    if !mentions.contains(body) {
        return Ok(None);
    }
    if action == "edited"
        && mentions.contains(text(&root, &["changes", "body", "from"], 256 * 1024)?)
    {
        return Ok(None);
    }
    let repository = text(&root, &["repository", "full_name"], 512)?;
    let issue =
        number(field(&root, &["issue", "number"]).or_else(|| field(&root, &["issue", "index"])))?;
    super::owner_identity::identities(repository, issue, &"0".repeat(40))
        .map_err(|_| Error::Invalid)?;
    let comment = if opening {
        0
    } else {
        number(field(&root, &["comment", "id"]))?
    };
    let is_pr =
        matches!(field(&root,&["issue","pull_request"]),Some(Value::Object(o)) if !o.is_empty());
    let actor = if sender.is_empty() {
        author_login
    } else {
        sender
    };
    let context = Object::from([
        ("repo".into(), Value::String(repository.into())),
        ("number".into(), issue.into()),
        ("is_pr".into(), Value::Bool(is_pr)),
        ("body".into(), Value::String(body.into())),
        ("comment_id".into(), comment.into()),
        ("actor_login".into(), Value::String(actor.into())),
        (
            "html_url".into(),
            Value::String(text(&root, &["issue", "html_url"], 8192)?.into()),
        ),
        (
            "actionable".into(),
            Value::Bool(mentions.is_fix_request(body)),
        ),
    ]);
    Ok(Some(Event {
        issue,
        comment,
        event,
        context,
        digest: super::review_evidence::digest(raw),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hash, http::Header};
    const BODY: &str = r#"{"action":"created","repository":{"full_name":"owner/repo","token":"never-store"},"issue":{"number":9,"user":{"login":"codetether-bot"}},"comment":{"id":17,"body":"@CodeTether-bot fix this","user":{"login":"human"}},"sender":{"username":"human"}}"#;
    fn request(event: &str, body: &str) -> Request {
        Request {
            method: "POST".into(),
            target: "/v1/webhooks/forgejo".into(),
            body: body.as_bytes().to_vec(),
            trailers: vec![],
            headers: vec![
                Header {
                    name: "X-Forgejo-Event".into(),
                    value: event.as_bytes().to_vec(),
                },
                Header {
                    name: "X-Forgejo-Signature".into(),
                    value: hash::hmac(b"secret", body.as_bytes())
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>()
                        .into_bytes(),
                },
            ],
        }
    }
    fn parse(event: &str, body: &str) -> Result<Option<Event>, Error> {
        verify(
            &request(event, body),
            b"secret",
            &Mentions::new("custom", "sibling"),
            "forgejo-worker",
        )
    }
    #[test]
    fn extracts_comments_without_suppressing_humans_on_bot_owned_issues() {
        for event in ["issue_comment", "pull_request_comment"] {
            let parsed = parse(event, BODY).unwrap().unwrap();
            assert_eq!(parsed.repository(), "owner/repo");
            assert_eq!(parsed.event(), event);
            assert_eq!(parsed.context()["number"], 9_u64.into());
            assert_eq!(parsed.context()["comment_id"], 17_u64.into());
            assert_eq!(parsed.context()["actionable"], Value::Bool(true));
            assert_eq!(
                parsed.context()["actor_login"],
                Value::String("human".into())
            );
            assert!(
                !json::encode(&Value::Object(parsed.context().clone())).contains("never-store")
            );
        }
    }
    #[test]
    fn opening_and_edited_mentions_follow_existing_contract() {
        let body = r#"{"action":"opened","repository":{"full_name":"owner/repo"},"issue":{"index":9,"body":"@codetether what is this?","user":{"login":"human"}}}"#;
        for event in ["issue", "issues"] {
            let parsed = parse(event, body).unwrap().unwrap();
            assert_eq!(parsed.event(), "issues");
            assert_eq!(parsed.context()["comment_id"], 0_u64.into());
            assert_eq!(parsed.context()["actionable"], Value::Bool(false));
        }
        let edited = BODY.replace("created", "edited");
        assert!(parse("issue_comment", &edited).unwrap().is_some());
        let existing = edited.replacen(
            '{',
            r#"{"changes":{"body":{"from":"@codetether already addressed"}},"#,
            1,
        );
        assert!(parse("issue_comment", &existing).unwrap().is_none());
        assert!(
            parse("issues", &body.replace("opened", "edited"))
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn ignores_bot_aliases_and_non_mentions_but_rejects_malformed_identity() {
        for bot in [
            "codetether",
            "CODETETHER-BOT",
            "custom",
            "sibling",
            "forgejo-worker",
        ] {
            assert!(
                parse("issue_comment", &BODY.replace("human", bot))
                    .unwrap()
                    .is_none()
            );
        }
        assert!(
            parse(
                "issue_comment",
                &BODY.replace("@CodeTether-bot", "@codetether-bot-extra")
            )
            .unwrap()
            .is_none()
        );
        for body in [
            BODY.replace("owner/repo", "owner/../repo"),
            BODY.replace("\"id\":17", "\"id\":0"),
            BODY.replace("\"number\":9", "\"number\":\"9\""),
        ] {
            assert!(parse("issue_comment", &body).is_err());
        }
        let mut tampered = request("issue_comment", BODY);
        tampered.body.push(b' ');
        assert!(matches!(
            verify(&tampered, b"secret", &Mentions::new("", ""), ""),
            Err(Error::Signature)
        ));
    }
}
