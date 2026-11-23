//! Dispatch accepts custom agent/model names and large review prompts.
use super::execution_claim::Error;
use crate::{
    http::Request,
    json::{self, Object, Value},
};
pub(super) fn parse(request: &Request) -> Result<Object, Error> {
    if request.body.len() > 1024 * 1024 || request.target.contains('?') {
        return Err(Error::Invalid);
    }
    let headers: Vec<_> = request.header_values("content-type").collect();
    if headers.len() != 1
        || !std::str::from_utf8(headers[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return Err(Error::Invalid);
    }
    let Value::Object(mut v) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    if v.keys().any(|k| {
        !matches!(
            k.as_str(),
            "title"
                | "description"
                | "agent_type"
                | "model"
                | "priority"
                | "webhook_url"
                | "metadata"
                | "task_timeout_seconds"
        )
    }) {
        return Err(Error::Invalid);
    }
    for (key, min, max) in [("title", 1, 200), ("description", 10, 100000)] {
        if !matches!(v.get(key),Some(Value::String(s)) if (min..=max).contains(&s.chars().count())&&!s.contains('\0'))
        {
            return Err(Error::Invalid);
        }
    }
    for (key, default) in [
        ("agent_type", Value::String("build".into())),
        ("model", Value::Null),
        ("priority", Value::from(0_u64)),
        ("webhook_url", Value::Null),
        ("metadata", Value::Object(Object::new())),
        ("task_timeout_seconds", Value::from(600_u64)),
    ] {
        if !v.contains_key(key) {
            v.insert(key.into(), default);
        }
    }
    if !matches!(v.get("agent_type"),Some(Value::String(s)) if valid_name(s)) {
        return Err(Error::Invalid);
    }
    if !matches!(v.get("model"), Some(Value::Null))
        && !matches!(v.get("model"),Some(Value::String(s)) if valid_name(s))
    {
        return Err(Error::Invalid);
    }
    for (key, min, max) in [("priority", 0, 100), ("task_timeout_seconds", 60, 604800)] {
        if !matches!(v.get(key),Some(Value::Number(n)) if n.as_str().parse::<u32>().is_ok_and(|n|(min..=max).contains(&n)))
        {
            return Err(Error::Invalid);
        }
    }
    if v.get("metadata") == Some(&Value::Null) {
        v.insert("metadata".into(), Value::Object(Object::new()));
    }
    if !matches!(v.get("metadata"), Some(Value::Object(_)))
        || json::encode(&v["metadata"]).len() > 256 * 1024
    {
        return Err(Error::Invalid);
    }
    if !matches!(v.get("webhook_url"), Some(Value::Null))
        && !matches!(v.get("webhook_url"),Some(Value::String(s)) if super::automation_input::callback(s))
    {
        return Err(Error::Invalid);
    }
    Ok(v)
}
fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn custom_agents_large_prompts_and_bounds() {
        let req = |body: &str| Request {
            method: "POST".into(),
            target: "/v1/tasks/dispatch".into(),
            headers: vec![crate::http::Header {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            }],
            body: body.as_bytes().to_vec(),
            trailers: vec![],
        };
        let body = r#"{"title":"Review","description":"Review this pull request","agent_type":"code-review","model":"provider:model","metadata":{"source":"github-actions"}}"#;
        let v = parse(&req(body)).unwrap();
        assert_eq!(v["task_timeout_seconds"], Value::from(600_u64));
        for extra in [
            r#", "tenant_id":"forged""#,
            r#", "priority":101"#,
            r#", "task_timeout_seconds":59"#,
            r#", "webhook_url":"file:///etc/passwd""#,
        ] {
            assert!(parse(&req(&format!("{}{extra}}}", &body[..body.len() - 1]))).is_err());
        }
        assert!(
            parse(&req(
                &body.replace("Review this pull request", &"x".repeat(100000))
            ))
            .is_ok()
        );
        assert!(
            parse(&req(
                &body.replace("Review this pull request", &"x".repeat(100001))
            ))
            .is_err()
        );
    }
}
