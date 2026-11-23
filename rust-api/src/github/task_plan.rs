//! Build the durable clone/build contract from a validated checkout and mention.
//! This does not authorize, persist, or dispatch work.
use super::{
    checkout::{self, Checkout},
    payload::Context,
};
use crate::json::{Object, Value};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    NotActionable,
}
pub struct Routing<'a> {
    pub workspace: &'a str,
    pub worker: &'a str,
    pub model: &'a str,
}
pub struct Plan {
    pub title: String,
    pub prompt: String,
    pub metadata: Object,
    pub model: String,
    pub priority: u32,
    pub timeout: u32,
}
fn string(s: impl Into<String>) -> Value {
    Value::String(s.into())
}
pub fn build(context: &Context, checkout: &Checkout, routing: &Routing<'_>) -> Result<Plan, Error> {
    if checkout.title.is_empty()
        || checkout.title.len() > 4096
        || checkout.title.contains('\0')
        || checkout.description.len() > 256 * 1024
        || checkout.description.contains('\0')
    {
        return Err(Error::Invalid);
    }
    if !context.fix_requested {
        return Err(Error::NotActionable);
    };
    if context.repository != checkout.repository
        || context.issue_number != checkout.number
        || context.pr_number.is_some() != checkout.pull_request
        || context.pr_number.is_some_and(|n| n != checkout.number)
        || context.installation_id == 0
        || context.installation_id > i64::MAX as u64
        || context.comment_id == 0
        || checkout.number == 0
        || [routing.workspace, routing.worker, routing.model]
            .iter()
            .any(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control))
        || [
            context.body.as_str(),
            context.path.as_str(),
            context.diff_hunk.as_str(),
            context.actor.as_str(),
        ]
        .iter()
        .any(|s| s.len() > 512 * 1024 || s.contains('\0'))
    {
        return Err(Error::Invalid);
    }
    if checkout::repository(&checkout.repository).map_err(|_| Error::Invalid)? != checkout.clone_url
    {
        return Err(Error::Invalid);
    };
    for branch in [
        &checkout.checkout_branch,
        &checkout.work_branch,
        &checkout.base_branch,
    ] {
        checkout::branch(branch).map_err(|_| Error::Invalid)?;
    }
    if !matches!(checkout.head_sha.len(), 40 | 64)
        || !checkout.head_sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Error::Invalid);
    };
    if checkout.pull_request {
        if checkout.checkout_branch != checkout.work_branch {
            return Err(Error::Invalid);
        };
    } else if checkout.checkout_branch != checkout.base_branch
        || checkout.work_branch != format!("codetether/issue-{}", checkout.number)
    {
        return Err(Error::Invalid);
    };
    let kind = if checkout.pull_request { "PR" } else { "issue" };
    let url = format!(
        "https://github.com/{}/{}/{}",
        checkout.repository,
        if checkout.pull_request {
            "pull"
        } else {
            "issues"
        },
        checkout.number
    );
    let mut shared = Object::from([
        ("workspace_id".into(), string(routing.workspace)),
        ("source".into(), string("github-app")),
        ("repo".into(), string(&checkout.repository)),
        ("trigger_actor_login".into(), string(&context.actor)),
        (
            "github_installation_id".into(),
            context.installation_id.into(),
        ),
        ("github_issue_url".into(), string(url)),
        ("github_check_head_sha".into(), string(&checkout.head_sha)),
        ("target_agent_name".into(), string(routing.worker)),
        ("model_ref".into(), string(routing.model)),
    ]);
    shared.insert(
        if checkout.pull_request {
            "pr_number"
        } else {
            "issue_number"
        }
        .into(),
        checkout.number.into(),
    );
    if checkout.pull_request {
        shared.insert("pr_head_sha".into(), string(&checkout.head_sha));
    }
    let mut followup = shared.clone();
    followup.insert("workflow_stage".into(), string("code"));
    if checkout.pull_request {
        followup.insert("pr_head".into(), string(&checkout.work_branch));
        followup.insert("pr_base".into(), string(&checkout.base_branch));
        followup.insert("comment_path".into(), string(&context.path));
        followup.insert("comment_diff_hunk".into(), string(&context.diff_hunk));
    } else {
        followup.insert("branch_name".into(), string(&checkout.work_branch));
        followup.insert("default_branch".into(), string(&checkout.base_branch));
        followup.insert("worker_personality".into(), string("builder"));
        followup.insert(
            "codetether_provenance".into(),
            Value::Object(Object::from([
                (
                    "workflow".into(),
                    string("github-issue-code-pr-review-merge"),
                ),
                ("stage".into(), string("code")),
                ("repo".into(), string(&checkout.repository)),
                ("issue_number".into(), checkout.number.into()),
                ("branch".into(), string(&checkout.work_branch)),
                ("installation_id".into(), context.installation_id.into()),
            ])),
        );
    }
    let instruction = if checkout.pull_request {
        format!(
            "Apply the requested changes directly to the existing PR branch `{}` in {}. Do not just describe a fix. Fetch the latest base branch `{}`, merge or rebase it into the PR branch, and resolve conflicts while preserving the intended behavior. Run git status --short and git diff --check before committing. Run relevant validation, commit, and push to the existing branch. Do not open a new PR. If conflict resolution is impossible, report the conflicted files, commands attempted, and context needed to resume. Include the resulting commit SHA.",
            checkout.work_branch, checkout.repository, checkout.base_branch
        )
    } else {
        format!(
            "Implement issue #{} in {}. Create or reuse branch `{}` from `{}`, apply the requested changes, run relevant validation, commit, push, and open a pull request against `{}`. Read the issue description before editing. Add a PR body section titled CodeTether provenance stating the issue number, branch, and validation run, and that follow-up reviewer/merge-steward agents enforce policy gates. Include the resulting commit SHA and PR URL.",
            checkout.number,
            checkout.repository,
            checkout.work_branch,
            checkout.base_branch,
            checkout.base_branch
        )
    };
    let prompt = format!(
        "{instruction}\n\nUse at most 5 discovery reads or searches before the first code edit. Prefer files closest to the requested area. Continue from progress after transient failures.\n\n{kind} title:\n{}\n\n{kind} description:\n{}\n\nTriggering comment:\n{}\n\nCommented file: {}\nRelevant diff hunk:\n{}",
        checkout.title, checkout.description, context.body, context.path, context.diff_hunk
    );
    if prompt.len() > 512 * 1024 {
        return Err(Error::Invalid);
    };
    shared.insert("git_url".into(), string(&checkout.clone_url));
    shared.insert("git_branch".into(), string(&checkout.checkout_branch));
    shared.insert(
        "post_clone_task".into(),
        Value::Object(Object::from([
            (
                "title".into(),
                string(format!("Work {kind} #{}", checkout.number)),
            ),
            ("prompt".into(), string(prompt)),
            ("agent_type".into(), string("build")),
            ("priority".into(), 100_u64.into()),
            ("model_ref".into(), string(routing.model)),
            ("metadata".into(), Value::Object(followup)),
        ])),
    );
    Ok(Plan {
        title: format!("Prepare {kind} workspace #{}", checkout.number),
        prompt: format!(
            "Clone or refresh {} on branch {} for {kind} automation.",
            checkout.repository, checkout.checkout_branch
        ),
        metadata: shared,
        model: routing.model.into(),
        priority: 100,
        timeout: 604800,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(pr: bool) -> (Context, Checkout) {
        (
            Context {
                installation_id: 7,
                repository: "owner/repo".into(),
                issue_number: 42,
                pr_number: pr.then_some(42),
                comment_id: 55,
                body: "@codetether fix this".into(),
                fix_requested: true,
                path: "src/main.rs".into(),
                diff_hunk: "@@ example @@".into(),
                actor: "alice".into(),
            },
            Checkout {
                repository: "owner/repo".into(),
                title: "Fix parser".into(),
                description: "Preserve unicode: café\nHandle errors.".into(),
                clone_url: "https://github.com/owner/repo.git".into(),
                checkout_branch: if pr { "feature" } else { "main" }.into(),
                work_branch: if pr { "feature" } else { "codetether/issue-42" }.into(),
                base_branch: "main".into(),
                head_sha: "a".repeat(40),
                number: 42,
                pull_request: pr,
            },
        )
    }
    #[test]
    fn routes_clone_and_continuation_with_same_provenance() {
        let routing = Routing {
            workspace: "w1",
            worker: "worker1",
            model: "provider:model",
        };
        for pr in [true, false] {
            let (context, checkout) = fixture(pr);
            let plan = build(&context, &checkout, &routing).unwrap();
            assert_eq!(plan.timeout, 604800);
            assert_eq!(plan.priority, 100);
            let Value::Object(child) = &plan.metadata["post_clone_task"] else {
                panic!()
            };
            let Value::String(prompt) = &child["prompt"] else {
                panic!()
            };
            assert!(prompt.contains("title:\nFix parser"));
            assert!(prompt.contains("description:\nPreserve unicode: café\nHandle errors."));
            let Value::Object(meta) = &child["metadata"] else {
                panic!()
            };
            for key in [
                "workspace_id",
                "repo",
                "github_installation_id",
                "target_agent_name",
                "model_ref",
                "github_check_head_sha",
            ] {
                assert_eq!(meta[key], plan.metadata[key]);
            }
            assert_eq!(child["priority"], 100_u64.into());
            assert_eq!(child["agent_type"], string("build"));
            if pr {
                assert_eq!(meta["pr_head"], string("feature"));
                assert_eq!(meta["comment_path"], string("src/main.rs"));
            } else {
                assert_eq!(meta["branch_name"], string("codetether/issue-42"));
                assert!(meta.contains_key("codetether_provenance"));
            }
        }
    }
    #[test]
    fn rejects_mismatched_checkout_and_non_actionable_mentions() {
        let routing = Routing {
            workspace: "w1",
            worker: "worker1",
            model: "provider:model",
        };
        let (mut context, mut checkout) = fixture(true);
        context.fix_requested = false;
        assert!(matches!(
            build(&context, &checkout, &routing),
            Err(Error::NotActionable)
        ));
        context.fix_requested = true;
        checkout.number = 43;
        assert!(matches!(
            build(&context, &checkout, &routing),
            Err(Error::Invalid)
        ));
        checkout.number = 42;
        checkout.clone_url = "https://evil.test/repo.git".into();
        assert!(matches!(
            build(&context, &checkout, &routing),
            Err(Error::Invalid)
        ));
    }
}
