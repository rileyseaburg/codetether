//! Standalone transcript presentation only. Callers must verify the signed link
//! and task/session ownership before retrieving data or invoking this renderer.
use crate::{
    json::{self, Object, Value},
    protocol::models::python_text,
};
const KEYS: [&str; 11] = [
    "authorization",
    "cookie",
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "private_key",
    "access_token",
    "refresh_token",
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidShape;
pub fn redact(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        if KEYS.contains(&key.to_lowercase().as_str()) {
                            Value::String("[REDACTED]".into())
                        } else {
                            redact(value)
                        },
                    )
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(redact).collect()),
        value => value.clone(),
    }
}
pub fn render(
    task: &Object,
    session: Option<&str>,
    messages: &[Object],
) -> Result<String, InvalidShape> {
    let metadata = redact(task.get("metadata").unwrap_or(&Value::Null));
    let empty = Object::new();
    let metadata = match &metadata {
        Value::Object(fields) => fields,
        value if !truthy(value) => &empty,
        _ => return Err(InvalidShape),
    };
    let mut title = format!("Task {}", escape(&text_or(task, &["id"], "")));
    let repo = text_or(metadata, &["repo", "forgejo_repo"], "");
    if !repo.is_empty() {
        title.push_str(&format!(" · {}", escape(&repo)));
    }
    if let Some(number) = first(metadata, &["pr_number", "issue_number"]) {
        title.push_str(&format!(" · #{}", escape(&python_text(number))));
    }
    let mut cards = String::new();
    for message in messages {
        let Value::Object(message) = redact(&Value::Object(message.clone())) else {
            unreachable!()
        };
        let mut tools = String::new();
        if let Some(value) = first(&message, &["tool_calls"]) {
            let Value::Array(calls) = value else {
                return Err(InvalidShape);
            };
            for call in calls {
                tools.push_str(&tool_card(call));
            }
        }
        let model = text_or(&message, &["model"], "");
        let footer = if model.is_empty() {
            String::new()
        } else {
            format!("Model: {}", escape(&model))
        };
        cards.push_str(&format!("<article class=\"message\"><header><strong>{}</strong><span>{}</span></header><div class=\"content\">{}</div>{}<footer>{}</footer></article>",
            escape(&text_or(&message,&["role"],"event")),escape(&text_or(&message,&["created_at"],"")),escape(&text_or(&message,&["content"],"")),tools,footer));
    }
    if cards.is_empty() {
        cards.push_str("<p class=\"empty\">No persisted messages are available yet. Refresh while the agent is running.</p>");
    }
    let status = escape(&text_or(task, &["status"], "unknown"));
    let session = escape(session.filter(|s| !s.is_empty()).unwrap_or("pending"));
    // Scan only the trusted template. User content containing placeholder text
    // must not be processed as another template substitution.
    let mut template = include_str!("transcript.html");
    let mut output = String::new();
    while let Some(start) = template.find("{{") {
        output.push_str(&template[..start]);
        template = &template[start + 2..];
        let end = template.find("}}").expect("static template placeholder");
        output.push_str(match &template[..end] {
            "TITLE" => &title,
            "STATUS" => &status,
            "SESSION" => &session,
            "CARDS" => &cards,
            _ => unreachable!(),
        });
        template = &template[end + 2..];
    }
    output.push_str(template);
    Ok(output)
}
fn tool_card(tool: &Value) -> String {
    let data = redact(tool);
    let (name, status) = if let Value::Object(fields) = &data {
        (
            text_or(fields, &["name", "tool", "function"], "Tool call"),
            text_or(fields, &["status", "state"], ""),
        )
    } else {
        ("Tool call".into(), String::new())
    };
    let title = if status.is_empty() {
        name
    } else {
        format!("{name} · {status}")
    };
    format!(
        "<details class=\"tool\"><summary>{}</summary><pre>{}</pre></details>",
        escape(&title),
        escape(&pretty(&data, 0))
    )
}
fn pretty(value: &Value, depth: usize) -> String {
    let pad = "  ".repeat(depth + 1);
    let close = "  ".repeat(depth);
    match value {
        Value::Array(values) if !values.is_empty() => format!(
            "[\n{}\n{}]",
            values
                .iter()
                .map(|v| format!("{pad}{}", pretty(v, depth + 1)))
                .collect::<Vec<_>>()
                .join(",\n"),
            close
        ),
        Value::Object(fields) if !fields.is_empty() => format!(
            "{{\n{}\n{}}}",
            fields
                .iter()
                .map(|(k, v)| format!(
                    "{pad}{}: {}",
                    json::encode(&Value::String(k.clone())),
                    pretty(v, depth + 1)
                ))
                .collect::<Vec<_>>()
                .join(",\n"),
            close
        ),
        _ => json::encode(value),
    }
}
fn first<'a>(fields: &'a Object, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|k| fields.get(*k))
        .find(|v| truthy(v))
}
fn text_or(fields: &Object, keys: &[&str], default: &str) -> String {
    first(fields, keys)
        .map(python_text)
        .unwrap_or(default.into())
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_str().parse::<f64>() != Ok(0.0),
    }
}
fn escape(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(c),
        }
    }
    out
}
