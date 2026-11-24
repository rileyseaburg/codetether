//! Convert signed failed-check payloads into the existing PR intake contract.
//! Check output is context only; repository and execution authority are resolved later.
use super::payload::{Context, id, text};
use crate::json::{Object, Value};

pub(super) fn extract(event: &str, p: &Object, slug: &str) -> Option<Context> {
    if !matches!(event, "check_run" | "check_suite" | "workflow_run")
        || !matches!(text(p, &["action"]), "completed" | "requested_action")
        || slug.is_empty()
    {
        return None;
    }
    let Some(Value::Object(check)) = p.get(event) else {
        return None;
    };
    let conclusion = text(check, &["conclusion"]);
    if !matches!(
        conclusion.to_ascii_lowercase().as_str(),
        "action_required" | "cancelled" | "failure" | "startup_failure" | "timed_out"
    ) {
        return None;
    }
    let name = [
        text(check, &["name"]),
        text(check, &["display_title"]),
        event,
    ]
    .into_iter()
    .find(|s| !s.is_empty())?;
    let slug = slug.to_ascii_lowercase();
    let sender = text(p, &["sender", "login"]).to_ascii_lowercase();
    if name.to_ascii_lowercase().starts_with(&format!("{slug} /"))
        || text(check, &["app", "slug"]).eq_ignore_ascii_case(&slug)
        || text(check, &["app", "name"]).eq_ignore_ascii_case(&slug)
        || sender == format!("{slug}[bot]")
        || (text(p, &["sender", "type"]).eq_ignore_ascii_case("bot") && sender.starts_with(&slug))
    {
        return None;
    }
    let prs = match check.get("pull_requests") {
        Some(Value::Array(v)) if !v.is_empty() => v,
        None | Some(Value::Null | Value::Array(_)) => match p.get("pull_requests") {
            Some(Value::Array(v)) => v,
            _ => return None,
        },
        _ => return None,
    };
    // Never guess which PR an ambiguous check should modify.
    let [Value::Object(pr)] = prs.as_slice() else {
        return None;
    };
    let number = id(pr, &["number"])?;
    let repository = text(p, &["repository", "full_name"]);
    let (owner, repo) = repository.split_once('/')?;
    if owner.is_empty()
        || repo.is_empty()
        || repo.contains('/')
        || repository.len() > 255
        || repository
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let details = [
        text(check, &["details_url"]),
        text(check, &["html_url"]),
        text(check, &["url"]),
        "(none)",
    ]
    .into_iter()
    .find(|s| !s.is_empty())?;
    let head = [text(check, &["head_sha"]), "(from PR)"]
        .into_iter()
        .find(|s| !s.is_empty())?;
    let output = ["title", "summary", "text"]
        .iter()
        .map(|key| text(check, &["output", key]).trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let clip = |s: &str, limit: usize| s.chars().take(limit).collect::<String>();
    let mut body = format!(
        "@{slug} fix the failing PR check.\n\nCheck: {}\nConclusion: {}\nDetails URL: {}\nHead SHA: {}\n\n",
        clip(name, 512),
        clip(conclusion, 32),
        clip(details, 2048),
        clip(head, 128)
    );
    if !output.is_empty() {
        body.push_str("Check output excerpt (untrusted diagnostic text):\n```\n");
        body.push_str(&clip(&output, 4000));
        if output.chars().count() > 4000 {
            body.push_str("\n… [truncated]");
        }
        body.push_str("\n```\n\n");
    }
    body.push_str("Investigate the failing check logs, make the smallest appropriate fix on the PR branch, commit and push to the same branch, and report validation evidence. Do not merge the PR.");
    Some(Context {
        installation_id: id(p, &["installation", "id"])?,
        repository: repository.into(),
        issue_number: number,
        pr_number: Some(number),
        comment_id: id(check, &["id"])?,
        body,
        fix_requested: true,
        path: String::new(),
        diff_hunk: String::new(),
        actor: text(p, &["sender", "login"]).into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        github::{mention::Mentions, payload, webhook},
        hash,
        http::{Header, Request},
        json,
    };
    fn source(event: &str) -> Object {
        let raw = r#"{"action":"completed","installation":{"id":7},"repository":{"full_name":"owner/repo"},"sender":{"login":"ci-bot","type":"Bot"},"CHECK":{"id":777,"name":"Lint","conclusion":"failure","head_sha":"abc123","details_url":"https://github.com/owner/repo/actions/runs/1","app":{"slug":"github-actions"},"pull_requests":[{"number":87}],"output":{"summary":"missing column"}}}"#;
        let Value::Object(body) = json::parse(&raw.replace("CHECK", event)).unwrap() else {
            panic!()
        };
        body
    }
    fn set_check(body: &mut Object, event: &str, key: &str, value: Value) {
        let Some(Value::Object(mut check)) = body.remove(event) else {
            panic!()
        };
        check.insert(key.into(), value);
        body.insert(event.into(), Value::Object(check));
    }
    fn signed(event: &str, body: &Object) -> Option<Context> {
        let body = json::encode(&Value::Object(body.clone())).into_bytes();
        let signature: String = hash::hmac(b"test-secret", &body)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let request = Request {
            method: "POST".into(),
            target: "/v1/webhooks/github".into(),
            headers: vec![
                Header {
                    name: "x-github-event".into(),
                    value: event.as_bytes().to_vec(),
                },
                Header {
                    name: "x-hub-signature-256".into(),
                    value: format!("sha256={signature}").into_bytes(),
                },
            ],
            trailers: vec![],
            body,
        };
        let envelope = webhook::verify(&request, b"test-secret").unwrap();
        payload::extract(&envelope, "codetether", &Mentions::new("codetether", ""))
    }
    #[test]
    fn signed_failed_events_use_pr_fix_intake() {
        for event in ["check_run", "check_suite", "workflow_run"] {
            for conclusion in [
                "failure",
                "cancelled",
                "timed_out",
                "startup_failure",
                "action_required",
                "FAILURE",
            ] {
                let mut body = source(event);
                set_check(
                    &mut body,
                    event,
                    "conclusion",
                    Value::String(conclusion.into()),
                );
                let context = signed(event, &body).unwrap();
                assert_eq!(
                    (
                        context.installation_id,
                        context.issue_number,
                        context.pr_number,
                        context.comment_id
                    ),
                    (7, 87, Some(87), 777)
                );
                assert_eq!(context.repository, "owner/repo");
                assert!(context.fix_requested);
                assert!(context.body.contains("missing column"));
                assert!(context.body.ends_with("Do not merge the PR."));
            }
        }
    }
    #[test]
    fn non_failures_self_checks_and_ambiguous_prs_are_ignored() {
        for (key, value) in [
            ("conclusion", Value::String("success".into())),
            ("conclusion", Value::Null),
            ("name", Value::String("CodeTether / review".into())),
            ("app", json::parse(r#"{"slug":"CODETETHER"}"#).unwrap()),
            ("app", json::parse(r#"{"name":"CodeTether"}"#).unwrap()),
            ("id", Value::from(0u64)),
            ("pull_requests", json::parse("[]").unwrap()),
            (
                "pull_requests",
                json::parse(r#"[{"number":1},{"number":2}]"#).unwrap(),
            ),
            (
                "pull_requests",
                json::parse(r#"[{"number":"87"}]"#).unwrap(),
            ),
        ] {
            let mut body = source("check_run");
            set_check(&mut body, "check_run", key, value);
            assert!(signed("check_run", &body).is_none(), "{key}");
        }
        let mut body = source("check_run");
        body.insert("action".into(), Value::String("created".into()));
        assert!(signed("check_run", &body).is_none());
        body = source("check_run");
        body.insert(
            "sender".into(),
            json::parse(r#"{"login":"codetether[bot]"}"#).unwrap(),
        );
        assert!(signed("check_run", &body).is_none());
    }
    #[test]
    fn output_is_unicode_safe_and_bounded() {
        let mut body = source("workflow_run");
        set_check(
            &mut body,
            "workflow_run",
            "output",
            Value::Object(Object::from([(
                "text".into(),
                Value::String("🦀".repeat(5000)),
            )])),
        );
        let context = signed("workflow_run", &body).unwrap();
        assert_eq!(context.body.matches('🦀').count(), 4000);
        assert!(context.body.contains("[truncated]"));
    }
}
