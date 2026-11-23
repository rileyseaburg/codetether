use crate::{
    http::Request,
    json::{self, Object, Value},
};
pub struct Input {
    pub message: String,
    pub conversation: String,
    pub workspace: Option<String>,
    pub worker: Option<String>,
    pub model: Option<String>,
    pub title: String,
    pub prompt: String,
}
pub fn parse(r: &Request) -> Result<Input, u16> {
    if r.target.contains('?') {
        return Err(422);
    }
    if r.body.len() > 256 * 1024 {
        return Err(413);
    }
    let mut types = r.header_values("content-type");
    if !types.next().is_some_and(|v| {
        std::str::from_utf8(v).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        })
    }) || types.next().is_some()
    {
        return Err(415);
    }
    let Value::Object(mut o) =
        json::parse(std::str::from_utf8(&r.body).map_err(|_| 422u16)?).map_err(|_| 422u16)?
    else {
        return Err(422);
    };
    if o.keys().any(|k| {
        !matches!(
            k.as_str(),
            "message" | "conversation_id" | "history" | "model" | "worker_id" | "codebase_id"
        )
    }) {
        return Err(422);
    }
    let message = optional(&mut o, "message", 128 * 1024)?
        .filter(|s| !s.trim().is_empty())
        .ok_or(422u16)?;
    let conversation = optional(&mut o, "conversation_id", 255)?
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "prd-builder".into());
    let workspace =
        optional(&mut o, "codebase_id", 255)?.filter(|s| !s.is_empty() && s != "global");
    let worker = optional(&mut o, "worker_id", 255)?.filter(|s| !s.is_empty());
    let model = optional(&mut o, "model", 255)?.filter(|s| !s.is_empty());
    if [&Some(conversation.clone()), &workspace, &worker, &model]
        .iter()
        .any(|s| s.as_ref().is_some_and(|s| s.chars().any(char::is_control)))
    {
        return Err(422);
    }
    let history = match o.remove("history") {
        None | Some(Value::Null) => vec![],
        Some(Value::Array(v)) if v.len() <= 1000 => v,
        _ => return Err(422),
    };
    let mut context = String::new();
    for item in history {
        let Value::Object(mut item) = item else {
            return Err(422);
        };
        if item
            .keys()
            .any(|k| !matches!(k.as_str(), "role" | "content"))
        {
            return Err(422);
        }
        let role = optional(&mut item, "role", 32)?.unwrap_or_default();
        let content = optional(&mut item, "content", 128 * 1024)?.unwrap_or_default();
        context.push_str(if role == "user" {
            "User: "
        } else {
            "Assistant: "
        });
        context.push_str(&content);
        context.push_str("\n\n");
    }
    let prompt = format!(
        "{}\n\nPrevious conversation:\n{context}\nUser: {message}",
        include_str!("prd_prompt.txt")
    );
    if prompt.len() > 512 * 1024 {
        return Err(413);
    }
    let title = format!("PRD Chat: {}", message.chars().take(50).collect::<String>());
    Ok(Input {
        message,
        conversation,
        workspace,
        worker,
        model,
        title,
        prompt,
    })
}
fn optional(o: &mut Object, k: &str, max: usize) -> Result<Option<String>, u16> {
    match o.remove(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= max && !s.contains('\0') => Ok(Some(s)),
        _ => Err(422),
    }
}
