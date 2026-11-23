//! SendGrid-compatible task email envelopes. All task content is escaped before
//! insertion into HTML, and truncation happens before escaping entities.
use crate::{
    json::{self, Object, Value},
    protocol::models::python_text,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidAddress,
    InvalidContent,
    TooLarge,
}
#[derive(Clone, Copy)]
pub enum Status {
    Completed,
    Failed,
    NeedsInput,
}
pub struct Config {
    from: String,
    worker: String,
    reply: Option<(String, String)>,
}
pub struct Message<'a> {
    pub to: &'a str,
    pub task: &'a str,
    pub title: &'a str,
    pub status: Status,
    pub result: Option<&'a str>,
    pub error: Option<&'a str>,
    pub runtime_seconds: Option<u64>,
    pub session: Option<&'a str>,
    pub workspace: Option<&'a str>,
}
impl Config {
    pub fn new(
        from: &str,
        worker: &str,
        reply_domain: Option<&str>,
        reply_prefix: &str,
    ) -> Result<Self, Error> {
        address(from)?;
        if worker.len() > 1024 {
            return Err(Error::TooLarge);
        }
        let reply = if let Some(domain) = reply_domain {
            if !component(reply_prefix) || reply_prefix.len() > 32 {
                return Err(Error::InvalidAddress);
            }
            address(&format!("{reply_prefix}@{domain}"))?;
            Some((domain.into(), reply_prefix.into()))
        } else {
            None
        };
        Ok(Self {
            from: from.into(),
            worker: worker.into(),
            reply,
        })
    }
    pub fn build(&self, message: &Message<'_>) -> Result<String, Error> {
        address(message.to)?;
        if message.task.is_empty() || message.task.len() > 1024 || message.title.len() > 4096 {
            return Err(Error::InvalidContent);
        }
        let reply = match (&self.reply, message.session) {
            (Some((domain, prefix)), Some(session)) => {
                if !component(session) || message.workspace.is_some_and(|w| !component(w)) {
                    return Err(Error::InvalidAddress);
                }
                let local = message.workspace.map_or_else(
                    || format!("{prefix}+{session}"),
                    |w| format!("{prefix}+{session}+{w}"),
                );
                let reply = format!("{local}@{domain}");
                address(&reply)?;
                Some(reply)
            }
            _ => None,
        };
        let (label, subject) = match message.status {
            Status::Completed => ("COMPLETED", format!("✅ Done: {}", message.title)),
            Status::Failed => ("FAILED", format!("❌ Failed: {}", message.title)),
            Status::NeedsInput => (
                "WAITING FOR INPUT",
                format!("❓ Question: {}", message.title),
            ),
        };
        let subject = if reply.is_some() {
            match message.status {
                Status::Failed => format!("{subject} (reply for a fix)"),
                Status::NeedsInput => format!("{subject} (reply to continue)"),
                Status::Completed => subject,
            }
        } else {
            subject
        };
        let subject = subject.replace(['\r', '\n'], " ");
        let duration = match message.runtime_seconds {
            None | Some(0) => "N/A".into(),
            Some(s) if s >= 60 => format!("{}m {}s", s / 60, s % 60),
            Some(s) => format!("{s}s"),
        };
        let mut rows = format!(
            "<tr><th>Task</th><td>{}</td></tr><tr><th>Task ID</th><td>{}</td></tr><tr><th>Duration</th><td>{duration}</td></tr>",
            escape(message.title),
            escape(message.task)
        );
        if !matches!(message.status, Status::Failed)
            && let Some(result) = message.result
        {
            let text = result_text(result)?;
            if !text.is_empty() {
                rows.push_str(&format!(
                    "<tr><th>{}</th><td>{}</td></tr>",
                    if matches!(message.status, Status::NeedsInput) {
                        "Question"
                    } else {
                        "Output"
                    },
                    escape(&truncate(&text, 3000)).replace('\n', "<br>")
                ));
            }
        }
        if let Some(error) = message.error {
            if error.len() > 1024 * 1024 {
                return Err(Error::TooLarge);
            }
            rows.push_str(&format!(
                "<tr><th>Error</th><td><pre>{}</pre></td></tr>",
                escape(&truncate(error, 1000))
            ));
        }
        let footer = if reply.is_some() {
            "Reply to this email to continue the conversation. Add [model:&lt;model-id&gt;] to the subject to switch models."
        } else {
            "View this task in CodeTether to continue."
        };
        let html = format!(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"></head><body style=\"font-family:sans-serif;background:#f3f4f6;padding:20px\"><main style=\"max-width:600px;margin:auto;background:white;padding:24px\"><h1>Task Report</h1><p>{label}</p><table>{rows}</table><p>{footer}</p><p>Sent by CodeTether — {}</p></main></body></html>",
            escape(&self.worker)
        );
        let mut payload = Object::from([
            (
                "personalizations".into(),
                Value::Array(vec![Value::Object(Object::from([(
                    "to".into(),
                    Value::Array(vec![mailbox(message.to)]),
                )]))]),
            ),
            ("from".into(), mailbox(&self.from)),
            ("subject".into(), Value::String(subject)),
            (
                "content".into(),
                Value::Array(vec![Value::Object(Object::from([
                    ("type".into(), Value::String("text/html".into())),
                    ("value".into(), Value::String(html)),
                ]))]),
            ),
        ]);
        if let Some(reply) = reply {
            payload.insert("reply_to".into(), mailbox(&reply));
        }
        Ok(json::encode(&Value::Object(payload)))
    }
}
fn mailbox(email: &str) -> Value {
    Value::Object(Object::from([(
        "email".into(),
        Value::String(email.into()),
    )]))
}
fn component(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn address(value: &str) -> Result<(), Error> {
    let Some((local, domain)) = value.split_once('@') else {
        return Err(Error::InvalidAddress);
    };
    if value.len() > 254
        || local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&b))
        || !domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(Error::InvalidAddress);
    }
    Ok(())
}
fn truncate(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut result: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        result.push_str("...");
    }
    result
}
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}
fn result_text(result: &str) -> Result<String, Error> {
    if result.len() > 1024 * 1024 {
        return Err(Error::TooLarge);
    }
    let mut parts = Vec::new();
    for line in result.lines().map(str::trim).filter(|s| !s.is_empty()) {
        match json::parse(line) {
            Ok(Value::Object(object)) => {
                if object.get("type") == Some(&Value::String("text".into())) {
                    if let Some(Value::Object(part)) = object.get("part")
                        && let Some(Value::String(text)) = part.get("text")
                    {
                        parts.push(text.clone());
                    }
                } else if let Some(value) = ["text", "result", "output", "message"]
                    .into_iter()
                    .find_map(|key| object.get(key))
                {
                    parts.push(python_text(value));
                }
            }
            Err(_) if !line.starts_with('{') => parts.push(line.into()),
            _ => (),
        }
    }
    if !parts.is_empty() {
        return Ok(parts.join(" "));
    }
    if let Ok(Value::Object(object)) = json::parse(result)
        && let Some(value) = ["result", "output", "message", "content", "response", "text"]
            .into_iter()
            .find_map(|key| object.get(key))
    {
        return Ok(python_text(value));
    }
    Ok(result.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn message() -> Message<'static> {
        Message {
            to: "reader@example.test",
            task: "task<&>",
            title: "Title <script>",
            status: Status::Completed,
            result: Some("hello <img src=x>"),
            error: None,
            runtime_seconds: Some(65),
            session: None,
            workspace: None,
        }
    }
    fn payload(config: &Config, message: &Message<'_>) -> Object {
        let Value::Object(p) = json::parse(&config.build(message).unwrap()).unwrap() else {
            panic!()
        };
        p
    }
    fn html(p: &Object) -> &str {
        let Some(Value::Array(content)) = p.get("content") else {
            panic!()
        };
        let Value::Object(content) = &content[0] else {
            panic!()
        };
        let Some(Value::String(html)) = content.get("value") else {
            panic!()
        };
        html
    }
    #[test]
    fn escapes_all_dynamic_html_and_extracts_streamed_results() {
        let config = Config::new("sender@example.test", "<worker>", None, "task").unwrap();
        let value = payload(&config, &message());
        let html = html(&value);
        for text in [
            "Title &lt;script&gt;",
            "task&lt;&amp;&gt;",
            "hello &lt;img src=x&gt;",
            "&lt;worker&gt;",
            "1m 5s",
        ] {
            assert!(html.contains(text), "{text}");
        }
        assert!(!html.contains("<script>"));
        assert!(!html.contains("Reply to this email"));
        assert!(value.get("reply_to").is_none());
        assert_eq!(
            result_text(
                "{\"type\":\"text\",\"part\":{\"text\":\"first\"}}\n{\"output\":\"second\"}"
            )
            .unwrap(),
            "first second"
        );
        assert_eq!(
            result_text("{\"content\":\"fallback\"}").unwrap(),
            "fallback"
        );
        assert_eq!(result_text("plain output").unwrap(), "plain output");
        assert_eq!(escape(&truncate(&"<&".repeat(2000), 3)), "&lt;&amp;&lt;...");
    }
    #[test]
    fn reply_context_and_address_validation() {
        let config = Config::new(
            "sender@example.test",
            "worker",
            Some("reply.example.test"),
            "task",
        )
        .unwrap();
        let mut msg = message();
        msg.status = Status::NeedsInput;
        msg.session = Some("session-1");
        msg.workspace = Some("workspace-1");
        let p = payload(&config, &msg);
        assert_eq!(
            p.get("reply_to"),
            Some(&mailbox("task+session-1+workspace-1@reply.example.test"))
        );
        assert!(html(&p).contains("Reply to this email"));
        assert!(html(&p).contains("Question"));
        msg.session = Some("session+wrong");
        assert!(config.build(&msg).is_err());
        for addr in [
            "reader@example.test\r\nBcc:x@y",
            "x@@example.test",
            "x@",
            ".x@example.test",
            "x..x@example.test",
            "x@-bad.test",
        ] {
            assert!(address(addr).is_err(), "{addr}");
        }
    }
    #[test]
    fn failure_content_and_unicode_limits() {
        let config = Config::new("sender@example.test", "worker", None, "task").unwrap();
        let mut msg = message();
        msg.status = Status::Failed;
        msg.error = Some("failure <script>");
        let p = payload(&config, &msg);
        assert!(html(&p).contains("failure &lt;script&gt;"));
        assert!(!html(&p).contains("hello"));
        assert_eq!(truncate("λ😀界", 2), "λ😀...");
        assert!(result_text(&"x".repeat(1024 * 1024 + 1)).is_err());
    }
}
