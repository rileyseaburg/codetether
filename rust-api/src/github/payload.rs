//! Normalize supported GitHub mention events. Routing and authorization are separate.
use super::{mention::Mentions, webhook::Envelope};
use crate::json::{Object, Value};
#[derive(Debug, PartialEq, Eq)]
pub struct Context {
    pub installation_id: u64,
    pub repository: String,
    pub issue_number: u64,
    pub pr_number: Option<u64>,
    pub comment_id: u64,
    pub body: String,
    pub fix_requested: bool,
    pub path: String,
    pub diff_hunk: String,
    pub actor: String,
}
fn value<'a>(root: &'a Object, path: &[&str]) -> Option<&'a Value> {
    let (first, tail) = path.split_first()?;
    let mut v = root.get(*first)?;
    for key in tail {
        let Value::Object(o) = v else {
            return None;
        };
        v = o.get(*key)?;
    }
    Some(v)
}
pub(super) fn text<'a>(root: &'a Object, path: &[&str]) -> &'a str {
    match value(root, path) {
        Some(Value::String(s)) => s,
        _ => "",
    }
}
pub(super) fn id(root: &Object, path: &[&str]) -> Option<u64> {
    let Some(Value::Number(n)) = value(root, path) else {
        return None;
    };
    n.as_str().parse::<u64>().ok().filter(|n| *n > 0)
}
pub fn extract(envelope: &Envelope, slug: &str, mentions: &Mentions) -> Option<Context> {
    extract_payload(envelope.event_hint(), envelope.payload(), slug, mentions)
}
fn extract_payload(event: &str, p: &Object, slug: &str, mentions: &Mentions) -> Option<Context> {
    if matches!(event, "check_run" | "check_suite" | "workflow_run") {
        return super::failed_check::extract(event, p, slug);
    }
    let (object, number_object, is_pr) = match event {
        "issue_comment" => ("comment", "issue", false),
        "pull_request_review_comment" => ("comment", "pull_request", true),
        "pull_request_review" => ("review", "pull_request", true),
        "issues" => ("issue", "issue", false),
        "pull_request" => ("pull_request", "pull_request", true),
        _ => return None,
    };
    let action = text(p, &["action"]);
    let actor_path = if matches!(event, "issues" | "pull_request") && action == "edited" {
        vec!["sender"]
    } else {
        vec![object, "user"]
    };
    let actor = value(p, &actor_path);
    let slug = slug.to_ascii_lowercase();
    if slug.is_empty() {
        return None;
    }
    for user in [actor, value(p, &["sender"])] {
        if let Some(Value::Object(user)) = user {
            let login = text(user, &["login"]).to_ascii_lowercase();
            if login == format!("{slug}[bot]")
                || (text(user, &["type"]).eq_ignore_ascii_case("bot") && login.starts_with(&slug))
            {
                return None;
            }
        }
    }
    let body = text(p, &[object, "body"]);
    let supported = match (event, action) {
        ("issue_comment" | "pull_request_review_comment", "created")
        | ("pull_request_review", "submitted")
        | ("issues" | "pull_request", "opened") => true,
        ("issue_comment" | "pull_request_review_comment" | "issues" | "pull_request", "edited") => {
            mentions.contains(body) && !mentions.contains(text(p, &["changes", "body", "from"]))
        }
        _ => false,
    };
    if !supported {
        return None;
    }
    let changes = event == "pull_request_review"
        && text(p, &["review", "state"]).eq_ignore_ascii_case("changes_requested");
    if !changes && !mentions.contains(body) {
        return None;
    }
    let installation_id = id(p, &["installation", "id"])?;
    let repository = text(p, &["repository", "full_name"]);
    let (owner, repo) = repository.split_once('/')?;
    if owner.is_empty()
        || repo.is_empty()
        || repo.contains('/')
        || repository
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let issue_number = id(p, &[number_object, "number"])?;
    let comment_id = id(p, &[object, "id"]).or_else(|| {
        if object == "comment" {
            None
        } else {
            Some(issue_number)
        }
    })?;
    let is_pr = is_pr || matches!(value(p, &["issue", "pull_request"]), Some(Value::Object(_)));
    let actor = match actor {
        Some(Value::Object(a)) => text(a, &["login"]),
        _ => "",
    };
    let body = if changes && !mentions.contains(body) {
        let reviewer = text(p, &["review", "user", "login"]);
        let reviewer = if reviewer.is_empty() {
            "unknown"
        } else {
            reviewer
        };
        let mut synthesized = format!(
            "@{slug} please address the requested PR changes. Changes requested by reviewer {reviewer}."
        );
        if !body.trim().is_empty() {
            synthesized.push_str("\n\n");
            synthesized.push_str(body.trim());
        }
        synthesized
    } else {
        body.to_owned()
    };
    Some(Context {
        installation_id,
        repository: repository.to_owned(),
        issue_number,
        pr_number: is_pr.then_some(issue_number),
        comment_id,
        fix_requested: changes || mentions.is_fix_request(&body),
        body,
        path: if event == "pull_request_review_comment" {
            text(p, &["comment", "path"])
        } else {
            ""
        }
        .to_owned(),
        diff_hunk: if event == "pull_request_review_comment" {
            text(p, &["comment", "diff_hunk"])
        } else {
            ""
        }
        .to_owned(),
        actor: actor.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(event: &str, body: &str) -> Option<Context> {
        let Value::Object(root) = crate::json::parse(body).unwrap() else {
            panic!()
        };
        extract_payload(event, &root, "codetether", &Mentions::new("codetether", ""))
    }
    const COMMENT: &str = r#"{"action":"created","installation":{"id":7},"repository":{"full_name":"owner/repo"},"issue":{"number":42,"pull_request":{}},"comment":{"id":123,"body":"@codetether fix this","user":{"login":"alice","type":"User"}},"sender":{"login":"alice"}}"#;
    #[test]
    fn issue_and_pull_request_authors_and_edits() {
        let issue = r#"{"action":"opened","installation":{"id":7},"repository":{"full_name":"owner/repo"},"issue":{"id":9,"number":42,"body":"@codetether handle this","user":{"login":"author"}},"sender":{"login":"editor"}}"#;
        let c = parse("issues", issue).unwrap();
        assert_eq!(c.actor, "author");
        assert_eq!(c.pr_number, None);
        assert_eq!(
            parse("issues", &issue.replace("opened", "edited"))
                .unwrap()
                .actor,
            "editor"
        );
        let pr = issue.replace("\"issue\":", "\"pull_request\":");
        assert_eq!(parse("pull_request", &pr).unwrap().pr_number, Some(42));
    }
    #[test]
    fn comment_context_and_malformed_scope() {
        let c = parse("issue_comment", COMMENT).unwrap();
        assert_eq!(
            (c.installation_id, c.issue_number, c.pr_number, c.comment_id),
            (7, 42, Some(42), 123)
        );
        assert_eq!(c.actor, "alice");
        for bad in [
            COMMENT.replace("\"id\":7", "\"id\":0"),
            COMMENT.replace("owner/repo", "owner/repo/extra"),
            COMMENT.replace("\"id\":123", "\"id\":-1"),
        ] {
            assert!(parse("issue_comment", &bad).is_none());
        }
        assert!(parse("push", COMMENT).is_none());
    }
    #[test]
    fn avoids_feedback_and_repeated_edit_mentions() {
        assert!(
            parse(
                "issue_comment",
                &COMMENT.replace("alice", "CodeTether[bot]")
            )
            .is_none()
        );
        assert!(
            parse(
                "issue_comment",
                &COMMENT
                    .replace("User", "Bot")
                    .replace("alice", "codetether-agent")
            )
            .is_none()
        );
        let edited = COMMENT.replace("created", "edited");
        assert!(parse("issue_comment", &edited).is_some());
        let edited = edited.replacen(
            '{',
            "{\"changes\":{\"body\":{\"from\":\"@codetether old request\"}},",
            1,
        );
        assert!(parse("issue_comment", &edited).is_none());
        assert!(parse("issue_comment", &COMMENT.replace("created", "deleted")).is_none());
    }
    #[test]
    fn review_state_authorizes_changes_without_a_fix_verb() {
        let review = r#"{"action":"submitted","installation":{"id":7},"repository":{"full_name":"owner/repo"},"pull_request":{"number":42},"review":{"id":90,"state":"changes_requested","body":"@codetether this needs attention","user":{"login":"reviewer"}}}"#;
        let c = parse("pull_request_review", review).unwrap();
        assert!(c.fix_requested);
        assert_eq!(c.body, "@codetether this needs attention");
        let approved = parse(
            "pull_request_review",
            &review.replace("changes_requested", "approved"),
        )
        .unwrap();
        assert!(!approved.fix_requested);
        let explicit = parse(
            "pull_request_review",
            &review
                .replace("changes_requested", "commented")
                .replace("this needs attention", "fix this"),
        )
        .unwrap();
        assert!(explicit.fix_requested);
        assert!(
            parse(
                "pull_request_review",
                &review.replace("submitted", "dismissed")
            )
            .is_none()
        );
    }
    #[test]
    fn review_change_request_and_review_comment_context() {
        let review = r#"{"action":"submitted","installation":{"id":7},"repository":{"full_name":"owner/repo"},"pull_request":{"number":42},"review":{"id":90,"state":"changes_requested","body":"Need tests","user":{"login":"reviewer"}}}"#;
        let c = parse("pull_request_review", review).unwrap();
        assert_eq!(c.pr_number, Some(42));
        assert_eq!(c.comment_id, 90);
        assert!(
            c.body
                .contains("Changes requested by reviewer reviewer.\n\nNeed tests")
        );
        assert!(
            parse(
                "pull_request_review",
                &review.replace("changes_requested", "approved")
            )
            .is_none()
        );
        let comment = COMMENT.replace("\"issue\":", "\"pull_request\":").replace(
            "\"comment\":{",
            "\"comment\":{\"path\":\"src/main.rs\",\"diff_hunk\":\"@@ -1 +1 @@\",",
        );
        let c = parse("pull_request_review_comment", &comment).unwrap();
        assert_eq!(c.path, "src/main.rs");
        assert_eq!(c.diff_hunk, "@@ -1 +1 @@");
    }
}
