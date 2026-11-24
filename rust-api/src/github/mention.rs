//! Explicit bot addressing and branch-change intent, without regex dependencies.
#[derive(Clone)]
pub struct Mentions {
    aliases: Vec<String>,
}
impl Mentions {
    pub fn new(slug: &str, aliases: &str) -> Self {
        let mut names: Vec<String> = ["codetether", "codetether-bot", "codetether-agent", slug]
            .into_iter()
            .chain(aliases.split(','))
            .map(|s| s.trim().trim_start_matches('@').to_ascii_lowercase())
            .filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
            .collect();
        names.sort_by_key(|s| std::cmp::Reverse(s.len()));
        names.dedup();
        Self { aliases: names }
    }
    fn spans(&self, body: &str) -> Vec<(usize, usize)> {
        let mut spans = Vec::new();
        for (offset, _) in body.match_indices('@') {
            let previous = body[..offset].chars().next_back();
            if previous.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '/' | '-')) {
                continue;
            }
            for alias in &self.aliases {
                let end = offset + 1 + alias.len();
                let Some(candidate) = body.get(offset + 1..end) else {
                    continue;
                };
                if !candidate.eq_ignore_ascii_case(alias) {
                    continue;
                }
                if body[end..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                {
                    continue;
                }
                spans.push((offset, end));
                break;
            }
        }
        spans
    }
    pub fn is_alias(&self, login: &str) -> bool {
        self.aliases.iter().any(|alias| alias.eq_ignore_ascii_case(login))
    }
    pub fn contains(&self, body: &str) -> bool {
        !self.spans(body).is_empty()
    }
    pub fn strip(&self, body: &str) -> String {
        let mut result = String::new();
        let mut start = 0;
        for (a, b) in self.spans(body) {
            result.push_str(&body[start..a]);
            result.push(' ');
            start = b;
        }
        result.push_str(&body[start..]);
        result
    }
    pub fn is_fix_request(&self, body: &str) -> bool {
        if !self.contains(body) {
            return false;
        }
        let normalized = self
            .strip(body)
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        FIX_TERMS.iter().any(|term| normalized.contains(term))
    }
}
const FIX_TERMS: &[&str] = &[
    "fix",
    "apply",
    "address",
    "implement",
    "patch",
    "rename",
    "modify",
    "edit",
    "refactor",
    "resolve",
    "cleanup",
    "clean up",
    "please fix",
    "retry",
    "continue",
    "finish",
    "enhance",
    "improve",
    "handle",
    "change",
    "changes",
    "update",
    "follow up",
    "follow-up",
    "make changes",
    "make the changes",
    "make follow up changes",
    "address feedback",
    "address review",
    "address comments",
    "requested changes",
    "review changes",
    "finish the feature",
    "continue the fix",
    "retry this",
    "make tests pass",
    "make test pass",
    "make build pass",
    "make ci pass",
    "make lint pass",
    "make this work",
    "make it work",
    "make that work",
    "handle this bug",
    "handle this issue",
    "build failed",
    "build failure",
    "failing build",
    "failed build",
    "check failed",
    "checks failed",
    "failing check",
    "failing checks",
    "ci failed",
    "ci failure",
    "failing ci",
    "tests failed",
    "test failed",
    "lint failed",
    "typecheck failed",
    "workflow failed",
    "action failed",
    "still not working",
    "still broken",
    "still failing",
    "work on",
    "take this",
    "take it",
    "take care",
    "pick this up",
    "pick it up",
    "do this",
    "do it",
    "get this done",
    "get it done",
    "look into",
    "investigate",
    "build this",
    "build it",
    "ship this",
    "ship it",
    "tackle",
    "solve",
    "complete this",
    "complete it",
    "start on",
    "go ahead",
    "proceed",
    "you're up",
    "your turn",
    "assign",
    "assigned to you",
    "own this",
    "knock this out",
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handles_aliases_boundaries_and_unicode() {
        let m = Mentions::new("custom", " @helper, helper ");
        for body in [
            "@CODETETHER fix",
            "(@codetether-bot)",
            "@custom!",
            "@helper",
            "こんにちは @codetether",
        ] {
            assert!(m.contains(body), "{body}");
        }
        for body in [
            "x@codetether",
            "/@codetether",
            "-@codetether",
            "@codetether-other",
            "@codetether_name",
            "é@codetether",
            "@codetetheré",
        ] {
            assert!(!m.contains(body), "{body}");
        }
        assert_eq!(m.strip("@codetether-bot fix @helper!"), "  fix  !");
    }
    #[test]
    fn explicit_assignment_and_retry_intent() {
        let m = Mentions::new("codetether", "");
        for text in [
            "@codetether work on this",
            "@codetether-bot still broken",
            "@codetether make tests pass",
            "@codetether clean\nup",
        ] {
            assert!(m.is_fix_request(text), "{text}");
        }
        assert!(!m.is_fix_request("please fix this"));
        assert!(!m.is_fix_request("@codetether explain this"));
    }
}
