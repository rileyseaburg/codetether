//! Allowlisted check schema and bounded human-readable output. Routing metadata
//! is supplied separately so callers can use immutable workflow admission data.
use super::check_redaction::{self as clean, Error};
use crate::json::{self, Object, Value};
use std::collections::BTreeSet;
#[derive(Debug, PartialEq, Eq)]
pub struct Output {
    pub title: String,
    pub summary: String,
    pub text: String,
}
fn present(v: &&Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Bool(b) => *b,
        _ => true,
    }
}
fn pick<'a>(o: &'a Object, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| o.get(*k).filter(present))
}
fn raw(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.as_str().into(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}
fn string(v: Option<&Value>, redactions: &mut BTreeSet<String>) -> Result<Value, Error> {
    let original = raw(v);
    let text = clean::redact(&original)?;
    if text != original {
        redactions.insert("secret_pattern".into());
    }
    Ok(Value::String(text))
}
fn numeric(v: Option<&Value>) -> Value {
    raw(v)
        .trim()
        .parse::<i64>()
        .ok()
        .map_or(Value::Null, Value::from)
}
fn items(v: Option<&Value>, single: bool) -> Vec<&Value> {
    match v {
        Some(Value::Array(a)) => a.iter().take(50).collect(),
        Some(v @ Value::Object(_)) if single => vec![v],
        _ => vec![],
    }
}
fn text<'a>(o: &'a Object, key: &str, fallback: &'a str) -> &'a str {
    match o.get(key) {
        Some(Value::String(s)) if !s.is_empty() => s,
        _ => fallback,
    }
}
pub fn schema(task: &Object, meta: &Object) -> Result<Object, Error> {
    let mut redactions = BTreeSet::new();
    let mut task_info = Object::new();
    for key in ["id", "title", "status", "worker_id"] {
        task_info.insert(key.into(), string(task.get(key), &mut redactions)?);
    }
    let mut github = Object::from([
        ("repo".into(), string(meta.get("repo"), &mut redactions)?),
        ("issue_number".into(), numeric(meta.get("issue_number"))),
        ("pr_number".into(), numeric(meta.get("pr_number"))),
    ]);
    let stage = string(meta.get("workflow_stage"), &mut redactions)?;
    github.insert(
        "workflow_stage".into(),
        if stage == Value::String(String::new()) {
            Value::Null
        } else {
            stage
        },
    );
    let mut steps = Vec::new();
    for (index, item) in items(pick(meta, &["steps", "check_steps"]), false)
        .into_iter()
        .take(50)
        .enumerate()
    {
        let mut row = Object::new();
        if let Value::Object(item) = item {
            row.insert(
                "name".into(),
                string(
                    pick(item, &["name", "title"])
                        .or(Some(&Value::String(format!("Step {}", index + 1)))),
                    &mut redactions,
                )?,
            );
            for (key, aliases) in [
                ("status", vec!["status"]),
                ("conclusion", vec!["conclusion"]),
                ("evidence", vec!["evidence", "path", "url"]),
            ] {
                row.insert(key.into(), string(pick(item, &aliases), &mut redactions)?);
            }
        } else {
            row.insert("name".into(), string(Some(item), &mut redactions)?);
            for key in ["status", "conclusion", "evidence"] {
                row.insert(key.into(), Value::String(String::new()));
            }
        }
        steps.push(Value::Object(row));
    }
    let mut tools = Vec::new();
    for (index, item) in items(pick(meta, &["tool_calls", "check_tool_calls"]), false)
        .into_iter()
        .take(50)
        .enumerate()
    {
        let (name, status) = if let Value::Object(item) = item {
            if [
                "args",
                "arguments",
                "result",
                "results",
                "output",
                "stdout",
                "stderr",
            ]
            .iter()
            .any(|k| item.contains_key(*k))
            {
                redactions.insert("tool_call_details".into());
            }
            (
                string(
                    pick(item, &["name", "tool"])
                        .or(Some(&Value::String(format!("tool-{}", index + 1)))),
                    &mut redactions,
                )?,
                string(pick(item, &["status", "conclusion"]), &mut redactions)?,
            )
        } else {
            (
                string(Some(item), &mut redactions)?,
                Value::String(String::new()),
            )
        };
        tools.push(Value::Object(
            [
                ("name".into(), name),
                ("status".into(), status),
                ("redacted".into(), Value::Bool(true)),
            ]
            .into(),
        ));
    }
    let mut provenance = Object::new();
    if let Some(Value::Object(source)) = pick(meta, &["codetether_provenance", "policy_decision"]) {
        for (key, value) in source.iter() {
            if matches!(
                key.to_ascii_lowercase().as_str(),
                "origin"
                    | "actor"
                    | "intent"
                    | "policy"
                    | "decision"
                    | "reason"
                    | "workflow"
                    | "run_id"
                    | "commit"
                    | "sha"
                    | "ap_origin"
            ) {
                provenance.insert(key.clone(), value.clone());
            }
        }
    }
    let provenance = clean::recursive(&Value::Object(provenance), &mut redactions)?;
    let mut evidence = Vec::new();
    for item in items(pick(meta, &["evidence", "validation_evidence"]), true)
        .into_iter()
        .take(20)
    {
        let mut row = Object::new();
        if let Value::Object(item) = item {
            row.insert(
                "label".into(),
                string(pick(item, &["label", "name", "type"]), &mut redactions)?,
            );
            for key in ["path", "url", "id"] {
                row.insert(key.into(), string(item.get(key), &mut redactions)?);
            }
        } else {
            row.insert("label".into(), string(Some(item), &mut redactions)?);
            for key in ["path", "url", "id"] {
                row.insert(key.into(), Value::String(String::new()));
            }
        }
        evidence.push(Value::Object(row));
    }
    Ok([
        (
            "schema_version".into(),
            Value::String("codetether.checks.v1".into()),
        ),
        ("task".into(), Value::Object(task_info)),
        ("github".into(), Value::Object(github)),
        ("steps".into(), Value::Array(steps)),
        ("tool_calls".into(), Value::Array(tools)),
        ("provenance".into(), provenance),
        ("evidence".into(), Value::Array(evidence)),
        (
            "redactions".into(),
            Value::Array(redactions.into_iter().map(Value::String).collect()),
        ),
    ]
    .into())
}
pub fn render(task: &Object, meta: &Object) -> Result<Output, Error> {
    let schema = schema(task, meta)?;
    let Value::Object(info) = &schema["task"] else {
        unreachable!()
    };
    let Value::Object(github) = &schema["github"] else {
        unreachable!()
    };
    let title = clean::markdown(text(info, "title", "CodeTether task"), 80)?;
    let mut summary = format!(
        "### CodeTether {} task\n\n- Task: `{}`\n- Status: `{}`",
        clean::markdown(text(github, "workflow_stage", "task"), 80)?,
        clean::markdown(text(info, "id", "unknown"), 120)?,
        clean::markdown(text(info, "status", "unknown"), 80)?
    );
    for (key, label) in [("pr_number", "Pull request"), ("issue_number", "Issue")] {
        if let Some(Value::Number(n)) = github.get(key)
            && n.as_str() != "0"
        {
            summary.push_str(&format!("\n- {label}: `#{}`", n.as_str()));
            break;
        }
    }
    let result = raw(pick(task, &["error", "result"]));
    if !result.is_empty() {
        summary.push_str(&format!(
            "\n\n#### Task output\n{}",
            clean::markdown(&result, 8000)?
        ));
    }
    for (key, label, limit) in [
        ("steps", "Steps", 20),
        ("tool_calls", "Tool calls", 10),
        ("evidence", "Evidence", 10),
    ] {
        let Value::Array(rows) = &schema[key] else {
            unreachable!()
        };
        if rows.is_empty() {
            continue;
        }
        summary.push_str(&format!("\n\n#### {label}"));
        for row in rows.iter().take(limit) {
            let Value::Object(row) = row else {
                unreachable!()
            };
            match key {
                "steps" => {
                    let status = text(row, "status", text(row, "conclusion", ""));
                    summary.push_str(&format!(
                        "\n- {}",
                        clean::markdown(text(row, "name", "step"), 160)?
                    ));
                    if !status.is_empty() {
                        summary.push_str(&format!(" — `{}`", clean::markdown(status, 40)?));
                    }
                }
                "tool_calls" => summary.push_str(&format!(
                    "\n- {} — details {}",
                    clean::markdown(text(row, "name", "tool"), 120)?,
                    clean::REDACTED
                )),
                _ => {
                    let path = text(row, "path", text(row, "url", text(row, "id", "")));
                    summary.push_str(&format!(
                        "\n- {}",
                        clean::markdown(text(row, "label", text(row, "id", "evidence")), 120)?
                    ));
                    if !path.is_empty() {
                        summary.push_str(&format!(": `{}`", clean::markdown(path, 220)?));
                    }
                }
            }
        }
    }
    // Fields are already sanitized. Redacting serialized JSON again can consume
    // its delimiters (for example after a URL query token) and corrupt the block.
    let encoded = json::encode(&Value::Object(schema))
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let body = clean::truncate(&encoded, 30000);
    Ok(Output {
        title,
        summary: clean::truncate(&summary, 60000),
        text: format!("```json\n{body}\n```"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn object(source: &str) -> Object {
        let Value::Object(o) = json::parse(source).unwrap() else {
            panic!()
        };
        o
    }
    #[test]
    fn preserves_public_schema_and_omits_private_details() {
        let task = object(
            r#"{"id":"task-1","title":"Apply PR fix #7","status":"completed","result":"done with token=ghs_abcdefghijklmnopqrstuvwxyz123456","metadata":{"repo":"attacker/other","private_prompt":"task-hidden"}}"#,
        );
        let meta = object(
            r#"{"repo":"owner/repo","pr_number":7,"workflow_stage":"code","steps":[{"name":"<build>","status":"completed","password":"step-hidden"}],"tool_calls":[{"name":"bash","status":"completed","args":{"command":"command-hidden"},"result":"tool-hidden"}],"codetether_provenance":{"origin":"github-app","intent":"test","token":"must-redact","ignored":"not-allowed","ap_origin":{"authorization":"Bearer ghp_abcdefghijklmnopqrstuvwxyz123456","ghs_abcdefghijklmnopqrstuvwxyz_keysecret":"value"}},"evidence":[{"label":"pytest","path":"/tmp/report.txt","url":"https://user:pass@example.test/report?access_token=secret&ok=1","password":"evidence-hidden"}],"private_prompt":"do-not-render"}"#,
        );
        let schema = schema(&task, &meta).unwrap();
        assert_eq!(
            schema["schema_version"],
            Value::String("codetether.checks.v1".into())
        );
        let Value::Array(calls) = &schema["tool_calls"] else {
            panic!()
        };
        assert_eq!(
            calls[0],
            Value::Object(object(
                r#"{"name":"bash","status":"completed","redacted":true}"#
            ))
        );
        let Value::Array(redactions) = &schema["redactions"] else {
            panic!()
        };
        assert!(redactions.contains(&Value::String("tool_call_details".into())));
        let output = render(&task, &meta).unwrap();
        let all = format!("{}{}{}", output.title, output.summary, output.text);
        for private in [
            "attacker/other",
            "task-hidden",
            "step-hidden",
            "command-hidden",
            "tool-hidden",
            "must-redact",
            "not-allowed",
            "user:pass@",
            "access_token=secret",
            "evidence-hidden",
            "do-not-render",
            "ghp_abcdefghijklmnopqrstuvwxyz123456",
            "ghs_abcdefghijklmnopqrstuvwxyz123456",
            "ghs_abcdefghijklmnopqrstuvwxyz_keysecret",
        ] {
            assert!(!all.contains(private), "leaked {private}");
        }
        assert!(
            all.contains("&lt;build&gt;") && all.contains("[REDACTED]") && all.contains("pytest")
        );
        assert!(output.summary.contains("Pull request: `#7`"));
        let body = output
            .text
            .strip_prefix("```json\n")
            .unwrap()
            .strip_suffix("\n```")
            .unwrap();
        assert!(json::parse(body).is_ok());
    }
    #[test]
    fn bounds_collections_and_unicode_output_and_prefers_errors() {
        let task = Object::from([
            ("title".into(), Value::String("🦀".repeat(200))),
            ("error".into(), Value::String("failure ".repeat(1500))),
            ("result".into(), Value::String("result-must-not-win".into())),
        ]);
        let rows = Value::Array(vec![Value::String("item".into()); 60]);
        let meta = Object::from([
            ("steps".into(), rows.clone()),
            ("tool_calls".into(), rows.clone()),
            ("evidence".into(), rows),
        ]);
        let built = schema(&task, &meta).unwrap();
        for (key, max) in [("steps", 50), ("tool_calls", 50), ("evidence", 20)] {
            let Value::Array(values) = &built[key] else {
                panic!()
            };
            assert_eq!(values.len(), max);
        }
        let output = render(&task, &meta).unwrap();
        assert!(output.title.len() <= 80 && output.title.ends_with(clean::TRUNCATED));
        assert!(output.summary.len() <= 60000 && output.summary.contains(clean::TRUNCATED));
        assert!(!output.summary.contains("result-must-not-win"));
        assert!(output.text.len() <= 65000);
    }
    #[test]
    fn malformed_structures_do_not_expose_raw_objects() {
        let task = object(r#"{"title":{"private":"hidden"},"result":{"secret":"hidden"}}"#);
        let meta = object(
            r#"{"steps":"hidden","tool_calls":3,"codetether_provenance":["hidden"],"evidence":{"name":"report","path":"/report"},"issue_number":"42"}"#,
        );
        let output = render(&task, &meta).unwrap();
        assert_eq!(output.title, "CodeTether task");
        assert!(!output.summary.contains("hidden") && !output.text.contains("hidden"));
        assert!(output.summary.contains("Issue: `#42`") && output.summary.contains("/report"));
    }
}
