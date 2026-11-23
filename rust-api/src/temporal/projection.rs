//! Terminal-task projection compatible with ForgejoTaskTerminalSignal.
use super::{Error, TerminalSignal};
use crate::{
    forgejo::review,
    json::{Object, Value},
};
fn text<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
pub fn from_task(task: &Object) -> Result<Option<TerminalSignal<'_>>, Error> {
    let Some(Value::Object(metadata)) = task.get("metadata") else {
        return Ok(None);
    };
    if text(metadata, "source")? != "forgejo-webhook"
        || metadata.get("temporal_orchestrated") != Some(&Value::Bool(true))
    {
        return Ok(None);
    }
    let stage = text(metadata, "workflow_stage")?;
    let status = text(task, "status")?;
    if !matches!(stage, "prepare" | "code" | "fix" | "review" | "remediate")
        || !matches!(status, "completed" | "failed" | "cancelled")
    {
        return Ok(None);
    }
    let result = text(task, "result")?;
    if result.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let verdict = if stage == "review" {
        review::verdict(result).unwrap_or("")
    } else {
        ""
    };
    let pr = match metadata.get("pr_number") {
        None | Some(Value::Null) => 0,
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Invalid)?,
        Some(Value::String(s)) => s.parse().map_err(|_| Error::Invalid)?,
        _ => return Err(Error::Invalid),
    };
    let session = text(task, "session_id")?;
    let signal = TerminalSignal {
        task_id: text(task, "id")?,
        stage,
        status,
        session_id: if session.is_empty() {
            text(metadata, "session_id")?
        } else {
            session
        },
        verdict,
        head_sha: text(metadata, "pr_head_sha")?,
        pull_request_number: pr,
        review_owner: false,
    };
    signal.payload()?;
    Ok(Some(signal))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    fn task() -> Object {
        let Value::Object(t)=json::parse(r#"{"id":"t","status":"completed","result":"Final verdict: **CHANGES_REQUESTED","metadata":{"source":"forgejo-webhook","temporal_orchestrated":true,"workflow_stage":"review","session_id":"s","pr_number":"9","pr_head_sha":"abc"}}"#).unwrap() else {panic!()};
        t
    }
    #[test]
    fn projects_only_terminal_owned_stages_with_string_verdicts() {
        let mut t = task();
        let s = from_task(&t).unwrap().unwrap();
        assert_eq!(
            (
                s.task_id,
                s.stage,
                s.status,
                s.session_id,
                s.verdict,
                s.head_sha,
                s.pull_request_number
            ),
            (
                "t",
                "review",
                "completed",
                "s",
                "CHANGES_REQUESTED",
                "abc",
                9
            )
        );
        t.insert("result".into(), Value::Null);
        assert_eq!(from_task(&t).unwrap().unwrap().verdict, "");
        t.insert("session_id".into(), Value::String("native-session".into()));
        assert_eq!(from_task(&t).unwrap().unwrap().session_id, "native-session");
        t.insert("status".into(), Value::String("running".into()));
        assert!(from_task(&t).unwrap().is_none());
        let mut t = task();
        t.insert("metadata".into(), Value::Object(Object::new()));
        assert!(from_task(&t).unwrap().is_none());
    }
}
