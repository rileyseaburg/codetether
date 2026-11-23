//! Human-readable checkpoint progress for issue comments. Only display fields
//! are accepted; routing and publication remain the caller's responsibility.
use super::check_redaction as clean;
use crate::json::{Object, Value};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Limit,
}
pub struct Progress<'a> {
    pub task: &'a str,
    pub percentage: f64,
    pub message: &'a str,
    pub elapsed_seconds: u64,
    pub resume_attempt: u32,
    pub checkpoint: Option<&'a Object>,
}
/// Format an already-authorized task run. This function does not establish
/// ownership or accept a repository/URL from the stored progress payload.
pub fn from_run(
    task: &str,
    run: &Object,
    now: &crate::timestamp::Timestamp,
) -> Result<String, Error> {
    let progress = match run.get("task_progress") {
        None | Some(Value::Null) => None,
        Some(Value::Object(o)) => Some(o),
        _ => return Err(Error::Invalid),
    };
    let percentage = match progress.and_then(|o| o.get("progress_pct")) {
        None | Some(Value::Null) => 0.0,
        Some(Value::Number(n)) => n.as_str().parse::<f64>().map_err(|_| Error::Invalid)?,
        _ => return Err(Error::Invalid),
    };
    let message = match progress.and_then(|o| o.get("status_message")) {
        None | Some(Value::Null) => "Working...",
        Some(Value::String(s)) => s,
        _ => return Err(Error::Invalid),
    };
    let elapsed_seconds = match run.get("started_at") {
        None | Some(Value::Null) => 0,
        Some(value) => {
            let started =
                crate::timestamp::Timestamp::from_value(value).map_err(|_| Error::Invalid)?;
            let elapsed = now.elapsed_utc_micros(&started).max(0) / 1_000_000;
            u64::try_from(elapsed).map_err(|_| Error::Invalid)?
        }
    };
    let resume_attempt = match run.get("resume_attempt") {
        None | Some(Value::Null) => 0,
        Some(Value::Number(n)) => n.as_str().parse::<u32>().map_err(|_| Error::Invalid)?,
        _ => return Err(Error::Invalid),
    };
    let checkpoint = match run.get("checkpoint") {
        None | Some(Value::Null) => None,
        Some(Value::Object(o)) => Some(o),
        _ => return Err(Error::Invalid),
    };
    render(&Progress {
        task,
        percentage,
        message,
        elapsed_seconds,
        resume_attempt,
        checkpoint,
    })
}
fn display(value: &str, limit: usize) -> Result<String, Error> {
    clean::markdown(value, limit).map_err(|_| Error::Limit)
}
pub fn render(progress: &Progress<'_>) -> Result<String, Error> {
    if progress.task.is_empty()
        || progress.task.len() > 255
        || progress.task.chars().any(|c| c.is_control() || c == '`')
        || !progress.percentage.is_finite()
        || progress.elapsed_seconds > i64::MAX as u64
    {
        return Err(Error::Invalid);
    }
    let percent = progress.percentage.clamp(0.0, 100.0);
    let filled = (percent / 5.0).floor() as usize;
    let bar = format!("{}{}", "█".repeat(filled), "░".repeat(20 - filled));
    let hours = progress.elapsed_seconds / 3600;
    let minutes = (progress.elapsed_seconds % 3600) / 60;
    let seconds = progress.elapsed_seconds % 60;
    let elapsed = if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    };
    let task = display(&progress.task.chars().take(16).collect::<String>(), 128)?;
    let message = display(
        if progress.message.is_empty() {
            "Working..."
        } else {
            progress.message
        },
        8000,
    )?;
    let quoted = message
        .lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut body = format!(
        "### 🔄 Task Progress — `{task}…`\n\n`{bar}` **{:.0}%** complete ({elapsed} elapsed)\n{quoted}",
        percent.round_ties_even()
    );
    if progress.resume_attempt > 0 {
        body.push_str(&format!(
            "\n\n> ℹ️ Resumed from checkpoint ({} time{})",
            progress.resume_attempt,
            if progress.resume_attempt == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    if let Some(Value::Array(steps)) = progress.checkpoint.and_then(|c| c.get("completed_steps"))
        && !steps.is_empty()
    {
        body.push_str("\n\n<details><summary>Completed Steps</summary>\n\n");
        for step in steps.iter().skip(steps.len().saturating_sub(5)) {
            let Value::Object(step) = step else { continue };
            let name = match step.get("name") {
                Some(Value::String(s)) if !s.is_empty() => s.as_str(),
                _ => "Unknown step",
            };
            let name = display(name, 1024)?
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let done = step.get("status") == Some(&Value::String("done".into()));
            body.push_str(&format!("- {} {name}\n", if done { "✅" } else { "🔄" }));
        }
        if steps.len() > 5 {
            body.push_str(&format!("- … and {} more\n", steps.len() - 5));
        }
        body.push_str("\n</details>");
    }
    body.push_str("\n\n_Updated automatically by CodeTether_");
    if body.len() > 60000 {
        return Err(Error::Limit);
    }
    Ok(body)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stored_run_uses_utc_elapsed_time_and_validates_types() {
        let Value::Object(mut run)=crate::json::parse(r#"{"started_at":"2026-11-23T02:00:00+02:00","resume_attempt":2,"task_progress":{"progress_pct":42.5,"status_message":"Testing"},"checkpoint":null}"#).unwrap() else{panic!()};
        let now =
            crate::timestamp::Timestamp::from_value(&Value::String("2026-11-23T00:01:05Z".into()))
                .unwrap();
        let text = from_run("task-1", &run, &now).unwrap();
        assert!(text.contains("**42%** complete (1m 5s elapsed)"));
        assert!(text.contains("2 times"));
        run.insert(
            "started_at".into(),
            Value::String("2026-11-24T00:00:00Z".into()),
        );
        assert!(
            from_run("task-1", &run, &now)
                .unwrap()
                .contains("(0s elapsed)")
        );
        run.insert("resume_attempt".into(), Value::from(-1i64));
        assert_eq!(from_run("task-1", &run, &now), Err(Error::Invalid));
        assert!(
            from_run("task-1", &Object::new(), &now)
                .unwrap()
                .contains("> Working...")
        );
    }
    fn progress() -> Progress<'static> {
        Progress {
            task: "1234567890abcdefghijkl",
            percentage: 25.0,
            message: "Building",
            elapsed_seconds: 3661,
            resume_attempt: 1,
            checkpoint: None,
        }
    }
    #[test]
    fn preserves_progress_bar_elapsed_and_resume_text() {
        assert_eq!(
            render(&progress()).unwrap(),
            "### 🔄 Task Progress — `1234567890abcdef…`\n\n`█████░░░░░░░░░░░░░░░` **25%** complete (1h 1m elapsed)\n> Building\n\n> ℹ️ Resumed from checkpoint (1 time)\n\n_Updated automatically by CodeTether_"
        );
        let mut p = progress();
        p.percentage = 200.0;
        p.elapsed_seconds = 61;
        p.resume_attempt = 2;
        let text = render(&p).unwrap();
        assert!(text.contains("████████████████████"));
        assert!(text.contains("100%** complete (1m 1s elapsed)"));
        assert!(text.contains("(2 times)"));
        p.percentage = -1.0;
        p.elapsed_seconds = 5;
        assert!(render(&p).unwrap().contains("0%** complete (5s elapsed)"));
        p.percentage = 2.5;
        assert!(render(&p).unwrap().contains("**2%**"));
        p.percentage = f64::NAN;
        assert_eq!(render(&p), Err(Error::Invalid));
    }
    #[test]
    fn redacts_display_fields_and_omits_raw_checkpoint_details() {
        let Value::Object(checkpoint)=crate::json::parse(r#"{"completed_steps":[{"name":"one"},{"name":"two"},{"name":"three","status":"done"},{"name":"token=secretvalue","status":"done","result":"private-result"},{"name":"<script>bad</script>"},{"name":"six\ncontinued"}],"raw":"private-checkpoint"}"#).unwrap() else{panic!()};
        let mut p = progress();
        p.checkpoint = Some(&checkpoint);
        p.message = "Authorization: Bearer hidden\nnext line";
        let text = render(&p).unwrap();
        for secret in [
            "secretvalue",
            "private-result",
            "private-checkpoint",
            "hidden",
            "- 🔄 one",
        ] {
            assert!(!text.contains(secret));
        }
        assert!(text.contains("> next line"));
        assert!(text.contains("- ✅ three"));
        assert!(text.contains("&lt;script&gt;"));
        assert!(text.contains("- 🔄 six continued"));
        assert!(text.contains("… and 1 more"));
    }
    #[test]
    fn bounds_unicode_and_rejects_invalid_identifiers() {
        let mut p = progress();
        p.task = "éééééééééééééééééé";
        let message = "é".repeat(10000);
        p.message = &message;
        let text = render(&p).unwrap();
        assert!(text.len() < 9000);
        assert!(text.contains("éééééééééééééééé…"));
        p.task = "bad\nidentifier";
        assert_eq!(render(&p), Err(Error::Invalid));
        p.task = "`bad";
        assert_eq!(render(&p), Err(Error::Invalid));
    }
}
