use super::{Error, Object, Value, text};
fn node(id: &str, kind: &str, label: &str, config: Object, y: u64) -> Value {
    Value::Object(Object::from([
        ("id".into(), Value::String(id.into())),
        (
            "type".into(),
            Value::String(
                if id == "start-1" {
                    "trigger"
                } else if id == "end-1" {
                    "end"
                } else {
                    "action"
                }
                .into(),
            ),
        ),
        (
            "position".into(),
            Value::Object(Object::from([
                ("x".into(), 100_u64.into()),
                ("y".into(), y.into()),
            ])),
        ),
        (
            "data".into(),
            Value::Object(Object::from([
                ("type".into(), Value::String(kind.into())),
                ("label".into(), Value::String(label.into())),
                ("config".into(), Value::Object(config)),
            ])),
        ),
    ]))
}
fn edge(from: &str, to: &str) -> Value {
    Value::Object(Object::from([
        ("id".into(), Value::String(format!("edge-{from}-{to}"))),
        ("source".into(), Value::String(from.into())),
        ("target".into(), Value::String(to.into())),
    ]))
}
pub(super) fn build(a: &Object) -> Result<Object, Error> {
    let Value::Object(config) = &a["trigger_config"] else {
        return Err(Error::InvalidArguments);
    };
    let mut config = config.clone();
    if !config.contains_key("trigger") {
        config.insert("trigger".into(), a["trigger_type"].clone());
    }
    let mut nodes = vec![node("start-1", "start", "Start", config, 100)];
    let mut edges = vec![];
    let mut previous = "start-1".to_string();
    let Value::Array(steps) = &a["steps"] else {
        return Err(Error::InvalidArguments);
    };
    for (i, step) in steps.iter().enumerate() {
        let (kind, label, config) = match step {
            Value::String(label) => {
                let (kind, config) = parse(label)?;
                (kind, label.as_str(), config)
            }
            Value::Object(o) => {
                let kind = o.get("type").map(text).transpose()?.unwrap_or("action");
                let label = o.get("name").map(text).transpose()?.unwrap_or(kind);
                let config = match o.get("config") {
                    None => Object::new(),
                    Some(Value::Object(c)) => c.clone(),
                    _ => return Err(Error::InvalidArguments),
                };
                (kind, label, config)
            }
            _ => return Err(Error::InvalidArguments),
        };
        let id = format!("node-{}", i + 1);
        nodes.push(node(&id, kind, label, config, (i as u64 + 2) * 100));
        edges.push(edge(&previous, &id));
        previous = id;
    }
    nodes.push(node(
        "end-1",
        "end",
        "End",
        Object::new(),
        (steps.len() as u64 + 2) * 100,
    ));
    edges.push(edge(&previous, "end-1"));
    Ok(Object::from([
        ("name".into(), a["name"].clone()),
        ("nodes".into(), Value::Array(nodes)),
        ("edges".into(), Value::Array(edges)),
    ]))
}
fn parse(step: &str) -> Result<(&'static str, Object), Error> {
    let mut c = Object::new();
    let kind = if step.starts_with("wait_") {
        let mut parts = step.split('_').skip(1);
        let duration = parts.next().unwrap_or("");
        let duration = if !duration.is_empty() && duration.bytes().all(|b| b.is_ascii_digit()) {
            duration
                .parse::<u64>()
                .map_err(|_| Error::InvalidArguments)?
        } else {
            1
        };
        c.insert("duration".into(), duration.into());
        c.insert(
            "unit".into(),
            Value::String(parts.next().unwrap_or("days").into()),
        );
        "wait"
    } else if step.contains("email") {
        c.insert("templateName".into(), Value::String(step.into()));
        "email"
    } else if step.contains("sms") {
        c.insert("templateName".into(), Value::String(step.into()));
        "sms"
    } else if step.contains("call") {
        "call"
    } else if step.contains("tag") {
        c.insert(
            "tagName".into(),
            Value::String(step.replace("tag_", "").replace('_', " ")),
        );
        "tag"
    } else {
        "action"
    };
    Ok((kind, c))
}
