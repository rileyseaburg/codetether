//! Build a merge plan from trusted review metadata and fresh PR proof.
//! This does not authorize execution: callers must verify the recorded completed
//! review, confirmed GitHub approval, current merge evidence, and workspace policy.
use super::{
    completion::Proof,
    review_plan::{self, Context, Error},
    task_plan::Plan,
};
use crate::{
    json::{Object, Value},
    provenance,
};
pub fn build(
    context: &Context<'_>,
    proof: &Proof,
    prior: &Object,
    summary: &str,
) -> Result<Plan, Error> {
    if summary.contains('\0') || !explicit_approval(summary) {
        return Err(Error::Invalid);
    }
    let verdict = crate::forgejo::review::verdict(summary)
        .filter(|v| *v == "APPROVED")
        .ok_or(Error::Invalid)?;
    for (key, expected) in [
        ("source", "github-app"),
        ("workflow_stage", "review"),
        ("repo", context.repository),
        ("workspace_id", context.workspace),
        ("branch_name", proof.branch.as_str()),
        ("pr_head_sha", proof.head.as_str()),
    ] {
        if prior.get(key) != Some(&Value::String(expected.into())) {
            return Err(Error::Invalid);
        }
    }
    for (key, expected) in [
        ("issue_number", context.issue),
        ("pr_number", proof.number),
        ("github_installation_id", context.installation),
    ] {
        if prior.get(key) != Some(&Value::from(expected)) {
            return Err(Error::Invalid);
        }
    }
    let Some(Value::Object(stored)) = prior.get("codetether_provenance") else {
        return Err(Error::Provenance);
    };
    let Some(Value::Object(origin)) = stored.get("ap_origin") else {
        return Err(Error::Provenance);
    };
    let Some(Value::String(hash)) = origin.get("intent_hash") else {
        return Err(Error::Provenance);
    };
    if hash.is_empty() {
        return Err(Error::Provenance);
    }
    let Some(Value::Array(taints)) = stored.get("ap_inputs") else {
        return Err(Error::Provenance);
    };
    let resource = Object::from([(
        "ap_session_state".into(),
        Value::Object(Object::from([
            ("origin_intent_hash".into(), Value::String(hash.clone())),
            ("taints".into(), Value::Array(taints.clone())),
        ])),
    )]);
    let mut plan = review_plan::build_stage(context, proof, review_plan::Stage::Merge)?;
    let Some(Value::Object(envelope)) = plan.metadata.get("codetether_provenance") else {
        return Err(Error::Provenance);
    };
    let decision = provenance::verify(
        Some(envelope),
        "github:merge_pr",
        &resource,
        &provenance::Policy::default(),
    );
    if !decision.allowed() || !decision.complete() {
        return Err(Error::Provenance);
    }
    plan.metadata.insert(
        "policy_decision".into(),
        Value::Object(Object::from([
            ("allowed".into(), Value::Bool(true)),
            ("provenance".into(), decision.as_json()),
            ("action".into(), Value::String("github:merge_pr".into())),
        ])),
    );
    for (key, value) in [
        ("workflow_stage", "merge"),
        ("worker_personality", "merge-steward"),
        ("review_task_id", context.parent_task),
        ("review_verdict", verdict),
    ] {
        plan.metadata
            .insert(key.into(), Value::String(value.into()));
    }
    plan.metadata.remove("post_review_task");
    plan.metadata.insert(
        "base_branch".into(),
        Value::String(proof.base_branch.clone()),
    );
    plan.title = format!("Merge issue PR #{}", proof.number);
    plan.prompt = format!(
        "Merge approved PR #{}: {}\nRepository: {}\nBranch: {}\nReviewed commit: {}\nReview task: {}\n\nBefore merging, verify that the PR still has this exact head, remains open and non-draft, all current review feedback is addressed, and required checks succeed. Honor repository merge rules. If any evidence or permission is missing, report BLOCKED. Never push a new commit or bypass branch protection to force a merge.\n\nAutomation provenance:\n- Action: `github:merge_pr`\n- Intent hash: `{hash}`\n- PR: `#{}`\n- Head SHA: `{}`",
        proof.number,
        proof.url,
        context.repository,
        proof.branch,
        proof.head,
        context.parent_task,
        proof.number,
        proof.head
    );
    Ok(plan)
}

// The legacy display classifier accepts "approved" anywhere in prose. A merge
// plan requires a deliberate verdict line, never a phrase like "not approved".
pub(crate) fn explicit_approval(summary: &str) -> bool {
    summary.lines().any(|line| {
        let line = line.trim().trim_matches('*').trim().to_ascii_uppercase();
        if line == "APPROVED" || line.starts_with("APPROVED:") {
            return true;
        }
        let Some((label, value)) = line.split_once(':') else {
            return false;
        };
        matches!(label.trim(), "VERDICT" | "FINAL VERDICT")
            && value.trim().trim_matches('*').trim() == "APPROVED"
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
            parent_task: "review-task",
            workspace: "w",
            worker: "worker",
            model: "model",
            actor: "alice",
        }
    }
    fn proof() -> Proof {
        Proof {
            number: 55,
            url: "https://github.com/owner/repo/pull/55".into(),
            head: "b".repeat(40),
            base_head: "c".repeat(40),
            branch: "codetether/issue-42".into(),
            base_branch: "main".into(),
        }
    }
    #[test]
    fn approval_delegates_only_merge_and_preserves_review_binding() {
        let p = proof();
        let prior = review_plan::build(&context(), &p).unwrap().metadata;
        for summary in [
            "APPROVED",
            "APPROVED: tests passed",
            "Final verdict: **APPROVED**",
        ] {
            let plan = build(&context(), &p, &prior, summary).unwrap();
            assert_eq!(
                plan.metadata["workflow_stage"],
                Value::String("merge".into())
            );
            assert_eq!(
                plan.metadata["review_task_id"],
                Value::String("review-task".into())
            );
            assert_eq!(plan.metadata["pr_head_sha"], Value::String(p.head.clone()));
            assert!(!plan.metadata.contains_key("post_review_task"));
            let Value::Object(envelope) = &plan.metadata["codetether_provenance"] else {
                panic!()
            };
            let policy = provenance::Policy::default();
            let allowed =
                provenance::verify(Some(envelope), "github:merge_pr", &Object::new(), &policy);
            assert!(allowed.allowed() && allowed.complete());
            for action in ["github:fix_pr", "github:review_pr"] {
                assert!(
                    !provenance::verify(Some(envelope), action, &Object::new(), &policy).allowed()
                );
            }
        }
        for summary in [
            "not approved",
            "APPROVED if tests pass",
            "CHANGES_REQUESTED",
            "BLOCKED: tests failed",
            "APPROVED\nFinal verdict: BLOCKED",
        ] {
            assert!(build(&context(), &p, &prior, summary).is_err(), "{summary}");
        }
    }
    #[test]
    fn stale_proof_or_missing_origin_cannot_create_merge_plan() {
        let p = proof();
        let prior = review_plan::build(&context(), &p).unwrap().metadata;
        for p in [
            Proof {
                head: "d".repeat(40),
                ..proof()
            },
            Proof {
                number: 56,
                ..proof()
            },
            Proof {
                branch: "other".into(),
                ..proof()
            },
        ] {
            assert!(build(&context(), &p, &prior, "APPROVED").is_err());
        }
        let mut missing = prior.clone();
        missing.remove("codetether_provenance");
        assert!(matches!(
            build(&context(), &p, &missing, "APPROVED"),
            Err(Error::Provenance)
        ));
        let other = review_plan::build(
            &Context {
                issue: 43,
                ..context()
            },
            &p,
        )
        .unwrap();
        missing.insert(
            "codetether_provenance".into(),
            other.metadata["codetether_provenance"].clone(),
        );
        assert!(matches!(
            build(&context(), &p, &missing, "APPROVED"),
            Err(Error::Provenance)
        ));
        let mut omitted = prior;
        let Some(Value::Object(mut envelope)) = omitted.remove("codetether_provenance") else {
            panic!()
        };
        let Some(Value::Array(mut inputs)) = envelope.remove("ap_inputs") else {
            panic!()
        };
        inputs.push(crate::json::parse(r#"{"id":"additional-input","source":"github-rest","sensitivity":"repository-write","applied_at_turn":2}"#).unwrap());
        envelope.insert("ap_inputs".into(), Value::Array(inputs));
        omitted.insert("codetether_provenance".into(), Value::Object(envelope));
        assert!(matches!(
            build(&context(), &p, &omitted, "APPROVED"),
            Err(Error::Provenance)
        ));
    }
}
