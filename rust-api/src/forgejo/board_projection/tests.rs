use super::*;
use crate::{boards::{Priority, automation::TriggerEvent as T}, json::{Object, Value}};
fn obj<const N: usize>(fields: [(&str, Value); N]) -> Object {
    fields.into_iter().map(|(k, v)| (k.into(), v)).collect()
}
fn s(text: &str) -> Value { Value::String(text.into()) }
fn repo() -> Value { Value::Object(obj([("full_name", s("team/project"))])) }
fn pr(action: &str, draft: bool, merged: bool, number: u64, branch: &str, sha: &str) -> Object {
    obj([("repository", repo()), ("action", s(action)), ("pull_request", Value::Object(obj([
        ("number", number.into()), ("state", s(if action == "closed" { "closed" } else { "open" })),
        ("draft", Value::Bool(draft)), ("merged", Value::Bool(merged)), ("title", s("Ticket: ENG-42")),
        ("body", s("Closes #108")), ("merge_commit_sha", s(&"b".repeat(40))),
        ("head", Value::Object(obj([("ref", s(branch)), ("sha", s(sha))])))])))])
}
#[test]
fn pr_lifecycle_and_correlation() {
    for (action, draft, merged, state, trigger) in [
        ("opened", false, false, "open", Some(T::ForgejoPrOpened)),
        ("reopened", false, false, "open", Some(T::ForgejoPrOpened)),
        ("synchronize", false, false, "open", Some(T::ForgejoPrOpened)),
        ("synchronized", true, false, "draft", Some(T::ForgejoPrOpened)),
        ("ready_for_review", false, false, "open", Some(T::ForgejoPrReadyForReview)),
        ("closed", false, true, "merged", Some(T::ForgejoPrMerged)),
        ("closed", true, false, "closed", Some(T::ForgejoPrClosed)),
        ("edited", false, false, "open", None),
    ] {
        let p = parse_pr_event(&pr(action, draft, merged, 7, "codetether/ticket-eng-42", &"A".repeat(40))).unwrap();
        assert_eq!((p.remote_state, p.trigger, p.is_draft), (state, trigger, draft));
        assert_eq!((p.repository.as_str(), p.pr_number, p.head_sha), ("team/project", 7, "a".repeat(40)));
        assert_eq!(p.merge_commit_sha, Some("b".repeat(40)));
        assert_eq!(p.refs, vec![crate::forgejo::board_correlation::TicketRef::TicketKey("ENG-42".into()), crate::forgejo::board_correlation::TicketRef::IssueNumber(108)]);
    }
    for (n, branch, sha) in [(0, "topic", "a".repeat(40)), (1, "", "a".repeat(40)), (1, "a\nb", "a".repeat(40)), (1, "topic", "g".repeat(40)), (1, "topic", "a".repeat(39))] {
        assert!(parse_pr_event(&pr("opened", false, false, n, branch, &sha)).is_none());
    }
    let mut payload = pr("opened", false, false, 1, "topic", &"F".repeat(64));
    if let Some(Value::Object(mut p)) = payload.remove("pull_request") {
        p.remove("draft"); p.insert("work_in_progress".into(), Value::Bool(true));
        p.insert("merge_commit_sha".into(), Value::Null); payload.insert("pull_request".into(), Value::Object(p));
    }
    let p = parse_pr_event(&payload).unwrap(); assert!(p.is_draft); assert_eq!(p.merge_commit_sha, None);
}
#[test]
fn reviews_and_statuses() {
    for (field, state, verdict, trigger) in [("state", "APPROVED", "approved", Some(T::ForgejoReviewApproved)), ("type", "REQUEST_CHANGES", "changes_requested", Some(T::ForgejoReviewChangesRequested)), ("state", "CHANGES_REQUESTED", "changes_requested", Some(T::ForgejoReviewChangesRequested)), ("state", "COMMENT", "pending", None)] {
        let payload = obj([("repository", repo()), ("pull_request", Value::Object(obj([("number", 7u64.into())]))), ("review", Value::Object(obj([(field, s(state)), ("body", s("Looks good <!-- codetether-event:e1 -->"))])))]);
        let r = parse_review_event(&payload).unwrap(); assert!(r.is_echo);
        assert_eq!((r.verdict, r.trigger, r.pr_number, r.repository.as_str()), (verdict, trigger, 7, "team/project"));
        assert_eq!(r.summary, "Looks good <!-- codetether-event:e1 -->");
    }
    for (state, trigger) in [("pending", None), ("success", Some(T::ForgejoCiPassed)), ("failure", Some(T::ForgejoCiFailed)), ("error", Some(T::ForgejoCiFailed))] {
        let p = parse_status_event(&obj([("repository", repo()), ("sha", s(&"A".repeat(40))), ("state", s(state)), ("context", s("ci/test"))])).unwrap();
        assert_eq!((p.ci_state, p.trigger, p.context.as_str(), p.head_sha), (state, trigger, "ci/test", "a".repeat(40)));
    }
    assert!(parse_status_event(&obj([("repository", repo()), ("sha", s(&"a".repeat(40))), ("state", s("unknown"))])).is_none());
    assert!(parse_pr_event(&Object::new()).is_none()); assert!(parse_review_event(&Object::new()).is_none()); assert!(parse_status_event(&Object::new()).is_none());
}
#[test]
fn commands_and_echo_rejection() {
    assert_eq!(parse_slash_command("hello\r\n/CT CLAIM"), Some(SlashCommand::Claim));
    assert_eq!(parse_slash_command("/ct retry"), Some(SlashCommand::Retry));
    assert_eq!(parse_slash_command("/ct block"), Some(SlashCommand::Block(None)));
    assert_eq!(parse_slash_command("/ct block waiting for CI"), Some(SlashCommand::Block(Some("waiting for CI".into()))));
    assert_eq!(parse_slash_command(&format!("/ct block {}", "é".repeat(301))), Some(SlashCommand::Block(Some("é".repeat(300)))));
    for level in 0..=4 { for prefix in ["", "P", "p"] {
        assert_eq!(parse_slash_command(&format!("/ct priority {prefix}{level}")), Some(SlashCommand::SetPriority(Priority::new(level).unwrap())));
    } }
    for body in ["/ct claim\n<!-- codetether-event:e1 -->", "/ct priority P5", "/ct priority 01", "/ct claim extra", "/ct block x\0", "/ct\tclaim", "prose /ct claim", "/ct unknown"] {
        assert_eq!(parse_slash_command(body), None, "{body:?}");
    }
}