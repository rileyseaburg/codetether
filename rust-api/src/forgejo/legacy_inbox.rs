//! Validate persisted legacy intake before any native ownership transfer.
use super::{
    issue_event::{self, Event},
    review_evidence::digest,
};
use crate::{
    github::mention::Mentions,
    json::{self, Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
}
pub enum Stage {
    Unstarted(Event),
    Reconcile,
    Complete,
}
pub struct Projection {
    pub stage: Stage,
    pub lock_key: String,
}
/// Only previously authenticated persisted rows may enter this migration path.
/// Provider destinations still come from operator configuration.
pub fn project(
    row: &Object,
    repository: &str,
    api_base: &str,
    mentions: &Mentions,
    bot: &str,
) -> Result<Projection, Error> {
    if text(row, "api_base")? != api_base || api_base.is_empty() {
        return Err(Error::Forbidden);
    }
    let Some(Value::Object(context)) = row.get("context") else {
        return Err(Error::Invalid);
    };
    if text(context, "repo")? != repository {
        return Err(Error::Forbidden);
    }
    let issue = number(context, "number")?;
    let comment = number(context, "comment_id")?;
    let is_pr = match context.get("is_pr") {
        Some(Value::Bool(v)) => *v,
        _ => return Err(Error::Invalid),
    };
    let actor = text(context, "actor_login")?;
    let body = text(context, "body")?;
    let event = text(row, "event")?;
    let author = Value::Object(Object::from([(
        "login".into(),
        Value::String(actor.into()),
    )]));
    let mut issue_object = Object::from([
        ("number".into(), issue.into()),
        ("body".into(), Value::String(body.into())),
        ("user".into(), author.clone()),
    ]);
    if is_pr {
        issue_object.insert(
            "pull_request".into(),
            Value::Object(Object::from([("legacy".into(), Value::Bool(true))])),
        );
    }
    if let Some(url) = context.get("html_url") {
        issue_object.insert("html_url".into(), url.clone());
    }
    let mut payload = Object::from([
        (
            "repository".into(),
            Value::Object(Object::from([(
                "full_name".into(),
                Value::String(repository.into()),
            )])),
        ),
        ("issue".into(), Value::Object(issue_object)),
        ("sender".into(), author.clone()),
    ]);
    match (event, comment) {
        ("issues", 0) => {
            payload.insert("action".into(), Value::String("opened".into()));
        }
        ("issue_comment" | "pull_request_comment", 1..) => {
            payload.insert("action".into(), Value::String("created".into()));
            payload.insert(
                "comment".into(),
                Value::Object(Object::from([
                    ("id".into(), comment.into()),
                    ("body".into(), Value::String(body.into())),
                    ("user".into(), author),
                ])),
            );
        }
        _ => return Err(Error::Invalid),
    }
    let parsed = issue_event::from_payload(
        event,
        json::encode(&Value::Object(payload)).as_bytes(),
        mentions,
        bot,
    )
    .map_err(|_| Error::Invalid)?
    .ok_or(Error::Invalid)?;
    let expected = digest(
        format!(
            "{}:{}",
            api_base.trim_end_matches('/'),
            parsed.delivery_key()
        )
        .as_bytes(),
    );
    if text(row, "delivery_id")? != expected {
        return Err(Error::Invalid);
    }
    let attempts = number(row, "attempts")?;
    let notified = match row.get("receipt_notified") {
        Some(Value::Bool(v)) => *v,
        _ => return Err(Error::Invalid),
    };
    let empty = |name: &str| row.get(name) == Some(&Value::Null);
    let stage = match text(row, "state")? {
        "acknowledged" => Stage::Complete,
        "pending"
            if attempts == 0
                && !notified
                && empty("plan")
                && empty("result")
                && empty("native_task_id") =>
        {
            Stage::Unstarted(parsed)
        }
        "pending" | "dispatched" => Stage::Reconcile,
        _ => return Err(Error::Invalid),
    };
    Ok(Projection {
        stage,
        lock_key: format!("forgejo-inbox:{api_base}:{repository}:{issue}"),
    })
}
fn text<'a>(row: &'a Object, name: &str) -> Result<&'a str, Error> {
    match row.get(name) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn number(row: &Object, name: &str) -> Result<u64, Error> {
    row.get(name)
        .and_then(super::client::number)
        .ok_or(Error::Invalid)
}
