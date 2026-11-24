//! Deterministic worker instructions from frozen, authorized issue inputs.
use super::issue_plan::{Error, Plan};

/// No model call, environment read, credential access or mutable repository read.
/// Reject oversized input rather than dropping part of the requested work.
pub fn build(plan: &Plan, request: &str) -> Result<String, Error> {
    Plan::from_object(&plan.object())?;
    if request.is_empty() || request.len() > 256 * 1024 || request.contains('\0') {
        return Err(Error::Invalid);
    }
    let kind = if plan.pull_request == 0 || plan.related_issue.is_some() {
        "issue"
    } else {
        "pull request"
    };
    let mut prompt = format!(
        r#"Handle Forgejo {kind} #{number} in {repository}.

Issue title:
{title}

Issue requirements and Definition of Done:
{description}

Current user request (clarifies the issue requirements):
{request}

The authorized checkout is `{checkout}` at commit `{sha}`. Verify the pinned commit before starting; if the remote head advanced, report the conflict rather than overwriting newer work.
Use the checked-out Forgejo repository. Work on `{work}`. Reuse its existing remote branch and PR; create the branch from `{base}` only if it does not exist. Implement the requested changes, run authorized focused validation, commit, and push using the provisioned repository credential helper.
For an implementation request, a plan or documentation-only response does not establish completion of the code changes. Address the Definition of Done or explicitly identify remaining requirements and concrete blockers.
Honor the user's validation location and the repository's build restrictions. When validation is assigned to Forgejo Actions, update the authorized CI workflow to perform it; lack of a local compiler is not by itself a blocker to making code and workflow changes. Do not claim CI or compile timings passed before their results exist.
CodeTether's server publishes the issue pull request against `{base}` and workflow progress using its existing Forgejo integration. Do not retrieve additional Vault credentials or change access policies merely to create a PR or post a comment. Return the pushed commit SHA, a concise change summary, validation actually run, and any blockers. Do not claim validation passed when it was not run.
Preserve unrelated changes. Do not rebase or force-push over another writer. Do not use GitHub APIs."#,
        number = plan.number,
        repository = plan.repository,
        title = plan.title,
        description = plan.description,
        checkout = plan.checkout_branch,
        sha = plan.head_sha,
        work = plan.work_branch,
        base = plan.base_branch
    );
    if let Some(source) = plan.related_issue {
        prompt.push_str(&format!("\n\nIssue #{} belongs to the same defect family as open PR #{} (`{}`, originally for issue #{source}). Do not create a new branch or pull request. Confirm whether PR #{} resolves the evidence in issue #{}, extend it only where needed, inspect failing commit statuses and Forgejo Actions logs, and push the fix to `{}`. Add `Refs #{}` to the commit message. Report the PR number, pushed SHA, and any failing or pending checks.",plan.number,plan.pull_request,plan.work_branch,plan.pull_request,plan.number,plan.work_branch,plan.number));
    }
    if prompt.len() > 256 * 1024 {
        return Err(Error::Invalid);
    }
    Ok(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn plan() -> Plan {
        Plan {
            repository: "owner/repo".into(),
            number: 9,
            pull_request: 0,
            related_issue: None,
            title: "Unicode café".into(),
            description: "First requirement\nSecond requirement".into(),
            clone_url: "https://forgejo.example/owner/repo.git".into(),
            base_branch: "main".into(),
            checkout_branch: "main".into(),
            work_branch: "codetether/issue-9".into(),
            head_sha: "a".repeat(40),
        }
    }
    #[test]
    fn retains_requirements_and_pinned_inputs_deterministically() {
        let p = plan();
        let request = "@codetether fix this\nValidate in Forgejo Actions.";
        let result = build(&p, request).unwrap();
        assert_eq!(result, build(&p, request).unwrap());
        for text in [
            p.title.as_str(),
            p.description.as_str(),
            request,
            p.head_sha.as_str(),
            "Work on `codetether/issue-9`",
            "Return the pushed commit SHA",
            "Do not use GitHub APIs",
        ] {
            assert!(result.contains(text));
        }
        let mut pr = plan();
        pr.pull_request = 9;
        pr.work_branch = "repair".into();
        pr.checkout_branch = "repair".into();
        let result = build(&pr, request).unwrap();
        assert!(result.starts_with("Handle Forgejo pull request #9"));
        assert!(result.contains("Work on `repair`"));
    }
    #[test]
    fn refuses_invalid_plans_or_truncated_requirements() {
        let mut p = plan();
        p.head_sha = "HEAD".into();
        assert!(build(&p, "fix this").is_err());
        p = plan();
        p.work_branch = "--upload-pack=bad".into();
        assert!(build(&p, "fix this").is_err());
        p = plan();
        p.description = "x".repeat(256 * 1024);
        assert!(build(&p, "fix this").is_err());
        for request in ["", "bad\0request"] {
            assert!(build(&plan(), request).is_err());
        }
    }
}
