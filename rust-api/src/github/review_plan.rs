//! Review plan and APF envelope. Admission must still authorize the workspace
//! and persist a journal; constructing this plan does not grant execution.
use super::{checkout, completion::Proof, task_plan::Plan};
use crate::{
    hash,
    json::{self, Object, Value},
    provenance,
};
pub struct Context<'a> {
    pub repository: &'a str,
    pub issue: u64,
    pub installation: u64,
    pub parent_task: &'a str,
    pub workspace: &'a str,
    pub worker: &'a str,
    pub model: &'a str,
    pub actor: &'a str,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Provenance,
}
fn s(v: impl Into<String>) -> Value {
    Value::String(v.into())
}
fn o<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn capability(operations: &[&str], depth: u64, fanout: u64, calls: u64) -> Value {
    o([
        ("root", Value::Bool(false)),
        (
            "operations",
            Value::Array(operations.iter().map(|v| s(*v)).collect()),
        ),
        (
            "spawn",
            o([("max_depth", depth.into()), ("max_fanout", fanout.into())]),
        ),
        ("budget", o([("github_api_calls", calls.into())])),
    ])
}
pub fn build(context: &Context<'_>, proof: &Proof) -> Result<Plan, Error> {
    build_stage(context, proof, false)
}
pub(super) fn build_stage(context: &Context<'_>, proof: &Proof, fix: bool) -> Result<Plan, Error> {
    let action = if fix {
        "github:fix_pr"
    } else {
        "github:review_pr"
    };
    checkout::repository(context.repository).map_err(|_| Error::Invalid)?;
    if context.issue == 0
        || context.issue > i64::MAX as u64
        || context.installation == 0
        || context.installation > i64::MAX as u64
        || proof.number == 0
        || proof.number > i64::MAX as u64
        || proof.url
            != format!(
                "https://github.com/{}/pull/{}",
                context.repository, proof.number
            )
        || [
            context.parent_task,
            context.workspace,
            context.worker,
            context.model,
        ]
        .iter()
        .any(|v| v.is_empty() || v.len() > 255 || v.chars().any(char::is_control))
        || context.actor.len() > 255
        || context.actor.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    checkout::branch(&proof.branch).map_err(|_| Error::Invalid)?;
    checkout::branch(&proof.base_branch).map_err(|_| Error::Invalid)?;
    let head = checkout::sha(&proof.head).map_err(|_| Error::Invalid)?;
    let base = checkout::sha(&proof.base_head).map_err(|_| Error::Invalid)?;
    // Sorted keys and ASCII escapes match the Python session-intent contract.
    let material = json::encode(&o([
        ("branch", s(&proof.branch)),
        ("issue_number", context.issue.into()),
        ("pr_number", proof.number.into()),
        ("repo", s(context.repository)),
    ]));
    let mut ascii = String::new();
    for c in material.chars() {
        if c.is_ascii() {
            ascii.push(c)
        } else {
            for u in c.encode_utf16(&mut [0; 2]) {
                ascii.push_str(&format!("\\u{u:04x}"))
            }
        }
    }
    let intent = hash::sha256(ascii.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let envelope = o([
        (
            "ap_origin",
            o([
                ("system", s("codetether-github-app")),
                ("intent_hash", s(&intent)),
                (
                    "intent",
                    s(format!(
                        "{action} issue #{} PR #{} in {}",
                        context.issue, proof.number, context.repository
                    )),
                ),
                ("trigger", s("github-issue-automation")),
            ]),
        ),
        (
            "ap_inputs",
            Value::Array(vec![
                o([
                    (
                        "id",
                        s(format!(
                            "github:{}#issue-{}",
                            context.repository, context.issue
                        )),
                    ),
                    ("source", s("github-webhook")),
                    ("sensitivity", s("repository-write")),
                    ("applied_at_turn", 0u64.into()),
                ]),
                o([
                    (
                        "id",
                        s(format!(
                            "github:{}#pr-{}@{head}",
                            context.repository, proof.number
                        )),
                    ),
                    ("source", s("github-rest")),
                    ("sensitivity", s("repository-write")),
                    ("applied_at_turn", 1u64.into()),
                ]),
            ]),
        ),
        (
            "ap_delegation",
            o([(
                "chain",
                Value::Array(vec![
                    o([
                        ("actor", s("codetether-github-app")),
                        (
                            "capability",
                            capability(
                                &[
                                    "github:review_pr",
                                    "github:request_changes",
                                    "github:fix_pr",
                                    "github:merge_pr",
                                ],
                                2,
                                2,
                                200,
                            ),
                        ),
                    ]),
                    o([
                        (
                            "actor",
                            s(if fix {
                                "codetether-builder"
                            } else {
                                "codetether-reviewer"
                            }),
                        ),
                        ("capability", capability(&[action], 1, 1, 100)),
                    ]),
                ]),
            )]),
        ),
        (
            "ap_runtime",
            o([
                ("service", s("a2a-server")),
                ("workflow", s("github-issue-review-merge")),
                ("parent_task_id", s(context.parent_task)),
            ]),
        ),
        (
            "ap_output",
            o([
                ("repo", s(context.repository)),
                ("issue_number", context.issue.into()),
                ("pr_number", proof.number.into()),
                ("branch", s(&proof.branch)),
                ("head_sha", s(&head)),
                ("base_sha", s(base)),
                ("installation_id", s(context.installation.to_string())),
                ("action", s(action)),
            ]),
        ),
    ]);
    let Value::Object(ref provenance) = envelope else {
        return Err(Error::Invalid);
    };
    let decision = provenance::verify(
        Some(provenance),
        action,
        &Object::new(),
        &provenance::Policy::default(),
    );
    if !decision.allowed() || !decision.complete() {
        return Err(Error::Provenance);
    }
    let footer = format!(
        "\n\n---\nAutomation provenance:\n- CodeTether workflow: `github-issue-review-merge`\n- Action: `{action}`\n- Intent hash: `{intent}`\n- PR: `#{}`\n- Head SHA: `{head}`\n- Personality/avatar: `CodeTether` / `codetether-avatar`",
        proof.number
    );
    let issue_url = format!(
        "https://github.com/{}/issues/{}",
        context.repository, context.issue
    );
    let prompt = format!(
        "You are the CodeTether reviewer agent for issue #{} in {}.\n\nReview PR #{}: {}\nSource issue / Definition of Done: {issue_url}\nBranch: {}\nHead SHA: {head}\n\nRead the issue description, checklists, acceptance criteria, linked documents, and constraints as the Definition of Done. Inspect the diff against every requirement and run the relevant validation. Do not approve if tests fail, scope drifts, secrets appear, the current head differs from this head, or any requirement is missing or unproven.\n\nFor requested changes, start the review/comment with `@codetether please address the requested PR changes`. Otherwise approve only when every requirement is proven. Include this provenance footer in any review/comment:{footer}\n\nYour final response must include one verdict: APPROVED, CHANGES_REQUESTED, or BLOCKED; the PR URL; an Issue DoD checklist marking requirements met, missing, or unproven; and validation evidence.",
        context.issue, context.repository, proof.number, proof.url, proof.branch
    );
    let metadata = Object::from([
        ("source".into(), s("github-app")),
        ("workflow_stage".into(), s("review")),
        ("workspace_id".into(), s(context.workspace)),
        ("repo".into(), s(context.repository)),
        ("issue_number".into(), context.issue.into()),
        ("pr_number".into(), proof.number.into()),
        ("branch_name".into(), s(&proof.branch)),
        ("pr_head_sha".into(), s(&head)),
        ("github_check_head_sha".into(), s(head)),
        ("github_issue_url".into(), s(issue_url)),
        ("github_installation_id".into(), context.installation.into()),
        ("trigger_actor_login".into(), s(context.actor)),
        ("target_agent_name".into(), s(context.worker)),
        ("model_ref".into(), s(context.model)),
        ("worker_personality".into(), s("reviewer")),
        (
            "personality".into(),
            o([
                ("name", s("CodeTether")),
                ("avatar", s("codetether-avatar")),
                ("tone", s("concise, safety-first, provenance-aware")),
            ]),
        ),
        ("codetether_provenance".into(), envelope),
        (
            "policy_decision".into(),
            o([
                ("allowed", Value::Bool(true)),
                ("provenance", decision.as_json()),
                ("action", s(action)),
            ]),
        ),
        (
            "post_review_task".into(),
            o([
                ("title", s(format!("Merge issue PR #{}", proof.number))),
                ("agent_type", s("merge")),
            ]),
        ),
    ]);
    Ok(Plan {
        title: format!("Review issue PR #{}", proof.number),
        prompt,
        metadata,
        model: context.model.into(),
        priority: 100,
        timeout: 604800,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn context() -> Context<'static> {
        Context {
            repository: "owner/repo",
            issue: 42,
            installation: 7,
            parent_task: "build-task",
            workspace: "workspace",
            worker: "reviewer",
            model: "provider:model",
            actor: "alice",
        }
    }
    fn proof(branch: &str) -> Proof {
        Proof {
            number: 55,
            url: "https://github.com/owner/repo/pull/55".into(),
            head: "b".repeat(40),
            base_head: "c".repeat(40),
            branch: branch.into(),
            base_branch: "main".into(),
        }
    }
    #[test]
    fn session_hash_matches_python_and_envelope_restricts_action() {
        for (branch, hash) in [
            (
                "codetether/issue-42",
                "426f5e0b13ef060f7bb84916f027039e8d6c4062928bd5d5926672848b6d155e",
            ),
            (
                "fix/café-🛠",
                "9e33f7af5bd36e6e35d199135f25396791ae609ae803b21e9d70cb26b150cf00",
            ),
        ] {
            let plan = build(&context(), &proof(branch)).unwrap();
            let Value::Object(envelope) = &plan.metadata["codetether_provenance"] else {
                panic!()
            };
            let Value::Object(origin) = &envelope["ap_origin"] else {
                panic!()
            };
            assert_eq!(origin["intent_hash"], s(hash));
            assert!(plan.prompt.contains(hash));
            assert!(plan.prompt.contains("Issue DoD"));
            assert!(plan.prompt.contains("CHANGES_REQUESTED"));
            assert_eq!(plan.metadata["pr_head_sha"], s("b".repeat(40)));
            assert_eq!(plan.metadata["workflow_stage"], s("review"));
            let Value::Object(output) = &envelope["ap_output"] else {
                panic!()
            };
            assert_eq!(output["base_sha"], s("c".repeat(40)));
            assert_eq!(output["installation_id"], s("7"));
            let policy = provenance::Policy::default();
            let allowed =
                provenance::verify(Some(envelope), "github:review_pr", &Object::new(), &policy);
            assert!(allowed.allowed() && allowed.complete());
            assert!(
                !provenance::verify(Some(envelope), "github:merge_pr", &Object::new(), &policy)
                    .allowed()
            );
            assert_eq!(plan.priority, 100);
            assert_eq!(plan.timeout, 604800);
        }
    }
    #[test]
    fn rejects_inconsistent_proof_and_routing() {
        let mut p = proof("fix/one");
        p.url = "https://attacker.test/pr/55".into();
        assert!(matches!(build(&context(), &p), Err(Error::Invalid)));
        let mut p = proof("fix/one");
        p.base_head.clear();
        assert!(matches!(build(&context(), &p), Err(Error::Invalid)));
        let p = proof("../escape");
        assert!(matches!(build(&context(), &p), Err(Error::Invalid)));
        assert!(matches!(
            build(
                &Context {
                    parent_task: "",
                    ..context()
                },
                &proof("fix/one")
            ),
            Err(Error::Invalid)
        ));
    }
}
