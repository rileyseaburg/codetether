use codetether_api::{
    forgejo::merge_gate::{self, Evidence},
    json::{self, Object, Value},
};
fn row(s: &str) -> Object {
    let Value::Object(o) = json::parse(s).unwrap() else {
        panic!()
    };
    o
}
const PR: &str = r#"{"number":9,"state":"open","merged":false,"mergeable":true,"title":"Repair","head":{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","ref":"codetether/issue-3","repo":{"full_name":"org/repo"}},"base":{"ref":"main"}}"#;
const REPO: &str = r#"{"full_name":"org/repo","default_branch":"main","allow_merge_commits":true}"#;
const NATIVE: &str = r#"{"id":7,"issue_index":3,"operation":"fix","status":"completed","branch":"codetether/issue-3"}"#;
fn evaluate(
    pr: &Object,
    repo: &Object,
    native: &Object,
    checks: &[Object],
    reviews: &[Object],
) -> Result<merge_gate::Plan, &'static str> {
    merge_gate::evaluate(
        &Evidence {
            repository: "org/repo",
            number: 9,
            issue: 3,
            native_task: 7,
            pr,
            repository_settings: repo,
            native_request: native,
            checks,
            reviews,
            native_owner: true,
        },
        &["CI".into(), "CodeTether / Harvester Review".into()],
    )
}
fn checks() -> Vec<Object> {
    vec![
        row(r#"{"context":"CI","status":"success"}"#),
        row(r#"{"context":"CodeTether / Harvester Review","status":"success"}"#),
    ]
}
#[test]
fn merge_policy_keeps_the_required_owner_check_and_pins_the_commit() {
    let policy = merge_gate::required(
        r#"{"org/repo":["CI","CodeTether / Harvester Review","CI"]}"#,
        "org/repo",
    );
    assert_eq!(policy, vec!["CI", "CodeTether / Harvester Review"]);
    for bad in [
        "",
        "[]",
        r#"{"org/repo":[]}"#,
        r#"{"org/repo":[" "]}"#,
        r#"{"org/repo":[null]}"#,
    ] {
        assert!(merge_gate::required(bad, "org/repo").is_empty());
    }
    let plan = evaluate(&row(PR), &row(REPO), &row(NATIVE), &checks(), &[]).unwrap();
    assert_eq!(plan.head, "a".repeat(40));
    assert_eq!(
        plan.body,
        row(
            r#"{"Do":"merge","head_commit_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","force_merge":false,"merge_when_checks_succeed":false,"delete_branch_after_merge":false}"#
        )
    );
}
#[test]
fn rejects_unready_misbound_and_unverified_evidence() {
    for pr in [
        PR.replace("open", "closed"),
        PR.replace("\"merged\":false", "\"merged\":false,\"draft\":\"false\""),
        PR.replace("\"merged\":false", "\"merged\":true"),
        PR.replace("\"mergeable\":true", "\"mergeable\":false"),
        PR.replace("Repair", "draft: Repair"),
        PR.replace("issue-3", "issue-4"),
        PR.replace("org/repo", "fork/repo"),
        PR.replace("main", "other"),
        PR.replace(&"a".repeat(40), "bad"),
    ] {
        assert!(evaluate(&row(&pr), &row(REPO), &row(NATIVE), &checks(), &[]).is_err());
    }
    for repo in [
        REPO.replace("org/repo", "other/repo"),
        REPO.replace("main", "other"),
        REPO.replace("true", "false"),
    ] {
        assert!(evaluate(&row(PR), &row(&repo), &row(NATIVE), &checks(), &[]).is_err());
    }
    for task in [
        NATIVE.replace("completed", "cancelled"),
        NATIVE.replace("completed", "unknown"),
        NATIVE.replace("\"id\":7", "\"id\":8"),
        NATIVE.replace("\"issue_index\":3", "\"issue_index\":4"),
        NATIVE.replace("fix", "review"),
        NATIVE.replace("issue-3", "issue-4"),
    ] {
        assert!(evaluate(&row(PR), &row(REPO), &row(&task), &checks(), &[]).is_err());
    }
    assert!(evaluate(&row(PR), &row(REPO), &row(NATIVE), &[], &[]).is_err());
    let mut statuses = checks();
    statuses.push(statuses[0].clone());
    assert!(evaluate(&row(PR), &row(REPO), &row(NATIVE), &statuses, &[]).is_err());
    statuses = checks();
    statuses.push(row(r#"{"context":"additional","status":"failure"}"#));
    assert!(evaluate(&row(PR), &row(REPO), &row(NATIVE), &statuses, &[]).is_err());
    statuses = checks();
    statuses.push(row(r#"{"context":"CodeTether PR Review / CodeTether Review (pull_request_target)","status":"failure"}"#));
    assert!(evaluate(&row(PR), &row(REPO), &row(NATIVE), &statuses, &[]).is_ok());
}
#[test]
fn latest_substantive_review_wins_per_reviewer_without_duplicate_ids() {
    let changes = row(r#"{"id":1,"user":{"id":4},"state":"REQUEST_CHANGES"}"#);
    let approve = row(r#"{"id":3,"user":{"id":4},"state":"APPROVED"}"#);
    let comment = row(r#"{"id":5,"state":"COMMENT"}"#);
    assert!(merge_gate::changes_requested(std::slice::from_ref(&changes)).unwrap());
    assert!(!merge_gate::changes_requested(&[approve.clone(), changes.clone(), comment]).unwrap());
    let other = row(r#"{"id":2,"user":{"id":5},"state":"CHANGES_REQUESTED"}"#);
    assert!(merge_gate::changes_requested(&[approve.clone(), changes, other]).unwrap());
    assert!(merge_gate::changes_requested(&[approve.clone(), approve]).is_err());
    assert!(merge_gate::changes_requested(&[row(r#"{"id":1,"state":"APPROVED"}"#)]).is_err());
    assert!(
        merge_gate::changes_requested(&[row(r#"{"id":1,"user":{"id":4},"state":"unknown"}"#)])
            .is_err()
    );
}
