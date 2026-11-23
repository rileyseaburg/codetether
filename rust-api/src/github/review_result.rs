//! Render reviewer evidence. A parsed verdict is not permission to merge.
use super::review::Event;
#[derive(Debug, PartialEq, Eq)]
pub struct Publication {
    pub verdict: Option<&'static str>,
    pub event: Event,
    pub body: String,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Invalid;
pub fn build(task: &str, result: &str, error: &str) -> Result<Publication, Invalid> {
    const MARKER: &str = "<!-- codetether-review-task:";
    if task.is_empty()
        || task.len() > 255
        || !task
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        || result.contains(MARKER)
        || error.contains(MARKER)
        || result.contains('\0')
        || error.contains('\0')
    {
        return Err(Invalid);
    }
    // Both integrations historically use the same verdict precedence.
    let verdict = crate::forgejo::review::verdict(result);
    let event = match verdict {
        Some("APPROVED") => Event::Approve,
        Some("CHANGES_REQUESTED" | "BLOCKED") => Event::RequestChanges,
        _ => Event::Comment,
    };
    let prefix = format!(
        "## CodeTether Review\n\n**Verdict:** `{}`\n\n",
        verdict.unwrap_or("COMMENT")
    );
    let marker = format!("{MARKER}{task} -->");
    let detail = if !result.is_empty() {
        result
    } else if !error.is_empty() {
        error
    } else {
        "CodeTether reviewer task completed without a textual summary."
    }
    .trim();
    let mut end = detail.len().min(60_000 - prefix.len() - marker.len() - 2);
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    Ok(Publication {
        verdict,
        event,
        body: format!("{prefix}{}\n\n{marker}", &detail[..end]),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_verdict_precedence_and_event_mapping() {
        for (result, event) in [
            ("APPROVED: safe", Event::Approve),
            ("CHANGES_REQUESTED: tests", Event::RequestChanges),
            ("BLOCKED: missing evidence", Event::RequestChanges),
            ("No terminal verdict", Event::Comment),
            ("APPROVED\nFinal verdict: BLOCKED", Event::RequestChanges),
        ] {
            let p = build("task-1", result, "").unwrap();
            assert_eq!(p.event, event);
            assert!(p.body.ends_with("<!-- codetether-review-task:task-1 -->"));
            assert!(p.body.contains(result));
        }
        assert_eq!(
            build("task-1", "", "APPROVED").unwrap().event,
            Event::Comment
        );
    }
    #[test]
    fn bounds_unicode_and_rejects_spoofed_markers() {
        let p = build("task-1", &"🛠".repeat(60000), "").unwrap();
        assert!(p.body.len() <= 60000);
        assert!(p.body.ends_with("<!-- codetether-review-task:task-1 -->"));
        assert!(build("task -->", "", "").is_err());
        assert!(build("task", "<!-- codetether-review-task:other -->", "").is_err());
        assert!(build("task", "", "\0").is_err());
    }
}
