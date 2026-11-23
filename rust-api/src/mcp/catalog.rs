//! Progressive discovery projects the same definitions returned by tools/list.
use super::dispatch::HandlerError;
use crate::json::{self, Object, Value};
use std::collections::BTreeSet;

pub fn definitions() -> Vec<Value> {
    let Value::Array(v) = json::parse(r#"[
      {"name":"search_tools","description":"Search available tools by name, description, or category. An empty query lists all tools.","inputSchema":{"type":"object","properties":{"query":{"type":"string","maxLength":512},"detail_level":{"type":"string","enum":["name_only","summary","full"],"default":"summary"}},"required":["query"],"additionalProperties":false}},
      {"name":"get_tool_schema","description":"Get the complete current definition for an available tool.","inputSchema":{"type":"object","properties":{"tool_name":{"type":"string","minLength":1,"maxLength":512}},"required":["tool_name"],"additionalProperties":false}}
    ]"#).expect("static discovery schemas") else { unreachable!() };
    v
}

pub fn invoke(name: &str, args: &Object, catalog: Vec<Value>) -> Result<Object, HandlerError> {
    let mut names = BTreeSet::new();
    let mut categories = BTreeSet::new();
    for tool in &catalog {
        let name = field(tool, "name")?;
        field(tool, "description")?;
        if !names.insert(name) {
            return Err(HandlerError::Unavailable);
        }
        categories.insert(category(name));
    }
    let body = match name {
        "search_tools" => {
            if args
                .keys()
                .any(|k| !matches!(k.as_str(), "query" | "detail_level"))
            {
                return Err(HandlerError::InvalidParams);
            }
            let query = argument(args, "query")?.trim().to_lowercase();
            let detail = match args.get("detail_level") {
                None => "summary",
                Some(Value::String(s))
                    if matches!(s.as_str(), "name_only" | "summary" | "full") =>
                {
                    s
                }
                _ => return Err(HandlerError::InvalidParams),
            };
            let is_category = categories.contains(query.as_str());
            let mut tools = Vec::new();
            for tool in &catalog {
                let name = field(tool, "name")?;
                let description = field(tool, "description")?;
                let matches = if is_category {
                    category(name) == query
                } else {
                    name.to_lowercase().contains(&query)
                        || description.to_lowercase().contains(&query)
                };
                if !matches {
                    continue;
                }
                tools.push(match detail {
                    "full" => tool.clone(),
                    "name_only" => {
                        Value::Object(Object::from([("name".into(), Value::String(name.into()))]))
                    }
                    _ => {
                        let mut summary: String = description.chars().take(200).collect();
                        if description.chars().count() > 200 {
                            summary.push_str("...");
                        }
                        Value::Object(Object::from([
                            ("name".into(), Value::String(name.into())),
                            ("description".into(), Value::String(summary)),
                        ]))
                    }
                });
            }
            Object::from([
                ("success".into(), Value::Bool(true)),
                ("count".into(), Value::from(tools.len() as u64)),
                ("tools".into(), Value::Array(tools)),
                (
                    "categories".into(),
                    Value::Array(
                        categories
                            .into_iter()
                            .map(|s| Value::String(s.into()))
                            .collect(),
                    ),
                ),
                (
                    "hint".into(),
                    Value::String(
                        "Use get_tool_schema with tool_name to read the full parameter schema."
                            .into(),
                    ),
                ),
            ])
        }
        "get_tool_schema" => {
            if args.len() != 1 {
                return Err(HandlerError::InvalidParams);
            }
            let name = argument(args, "tool_name")?;
            if name.is_empty() {
                return Err(HandlerError::InvalidParams);
            }
            if let Some(tool) = catalog.iter().find(|t| field(t, "name") == Ok(name)) {
                Object::from([
                    ("success".into(), Value::Bool(true)),
                    ("tool".into(), tool.clone()),
                    ("examples".into(), Value::Array(vec![])),
                    (
                        "hint".into(),
                        Value::String(format!("Call {name} with arguments matching inputSchema.")),
                    ),
                ])
            } else {
                Object::from([(
                    "error".into(),
                    Value::String(format!("Tool '{name}' not found")),
                )])
            }
        }
        _ => return Err(HandlerError::Unsupported),
    };
    let error = body.get("error").is_some();
    let body = Value::Object(body);
    let encoded = json::encode(&body);
    if encoded.len() > 900000 {
        return Err(HandlerError::Unavailable);
    }
    Ok(Object::from([
        ("resultType".into(), Value::String("complete".into())),
        ("isError".into(), Value::Bool(error)),
        ("structuredContent".into(), body),
        (
            "content".into(),
            Value::Array(vec![Value::Object(Object::from([
                ("type".into(), Value::String("text".into())),
                ("text".into(), Value::String(encoded)),
            ]))]),
        ),
    ]))
}
fn argument<'a>(args: &'a Object, key: &str) -> Result<&'a str, HandlerError> {
    match args.get(key) {
        Some(Value::String(s)) if s.len() <= 512 && !s.chars().any(char::is_control) => Ok(s),
        _ => Err(HandlerError::InvalidParams),
    }
}
fn field<'a>(tool: &'a Value, key: &str) -> Result<&'a str, HandlerError> {
    if let Value::Object(tool) = tool
        && let Some(Value::String(value)) = tool.get(key)
    {
        Ok(value)
    } else {
        Err(HandlerError::Unavailable)
    }
}
fn category(name: &str) -> &'static str {
    if name.starts_with("ralph_") {
        "ralph"
    } else if name.starts_with("prd_") {
        "prd"
    } else if name.contains("codebase") {
        "workspaces"
    } else if name.contains("task") || name.contains("queue") {
        "tasks"
    } else if matches!(
        name,
        "get_agent_card"
            | "get_agent"
            | "register_agent"
            | "unregister_agent"
            | "refresh_agent_heartbeat"
            | "discover_agents"
    ) {
        "agents"
    } else if name == "list_models" {
        "models"
    } else if matches!(name, "search_tools" | "get_tool_schema") {
        "discovery"
    } else {
        "other"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn body(result: Object) -> Object {
        let Some(Value::Object(body)) = result.get("structuredContent") else {
            panic!("body")
        };
        body.clone()
    }
    fn args(query: &str, detail: &str) -> Object {
        Object::from([
            ("query".into(), Value::String(query.into())),
            ("detail_level".into(), Value::String(detail.into())),
        ])
    }
    #[test]
    fn full_discovery_and_schema_preserve_the_catalog() {
        let mut catalog = super::super::task_tools::definitions();
        catalog.extend(definitions());
        let all = body(invoke("search_tools", &args("", "full"), catalog.clone()).unwrap());
        assert_eq!(all["tools"], Value::Array(catalog.clone()));
        for tool in &catalog {
            let input = Object::from([(
                "tool_name".into(),
                Value::String(field(tool, "name").unwrap().into()),
            )]);
            let schema = body(invoke("get_tool_schema", &input, catalog.clone()).unwrap());
            assert_eq!(&schema["tool"], tool);
        }
        let tasks = body(invoke("search_tools", &args(" TASKS ", "name_only"), catalog).unwrap());
        let Value::Array(tasks) = &tasks["tools"] else {
            panic!()
        };
        assert_eq!(tasks.len(), 4);
        for task in tasks {
            let Value::Object(task) = task else { panic!() };
            assert_eq!(task.len(), 1);
        }
    }
    #[test]
    fn unicode_search_and_summary_keep_character_boundaries() {
        let description = format!("É{}", "界".repeat(200));
        let catalog = vec![Value::Object(Object::from([
            ("name".into(), Value::String("unicode".into())),
            ("description".into(), Value::String(description)),
        ]))];
        let result = body(invoke("search_tools", &args("é", "summary"), catalog).unwrap());
        let Value::Array(tools) = &result["tools"] else {
            panic!()
        };
        assert_eq!(tools.len(), 1);
        let description = field(&tools[0], "description").unwrap();
        assert_eq!(description.chars().count(), 203);
        assert!(description.ends_with("..."));
        assert_eq!(
            result["categories"],
            Value::Array(vec![Value::String("other".into())])
        );
    }
    #[test]
    fn invalid_requests_and_missing_tools_are_distinct() {
        for arguments in [
            Object::new(),
            args("query", "invalid"),
            args("\n", "full"),
            args(&"q".repeat(513), "full"),
        ] {
            assert_eq!(
                invoke("search_tools", &arguments, definitions()),
                Err(HandlerError::InvalidParams)
            );
        }
        let missing = invoke(
            "get_tool_schema",
            &Object::from([("tool_name".into(), Value::String("not-implemented".into()))]),
            definitions(),
        )
        .unwrap();
        assert_eq!(missing["isError"], Value::Bool(true));
        assert!(body(missing).contains_key("error"));
        let empty = body(
            invoke(
                "search_tools",
                &args("not-implemented", "full"),
                definitions(),
            )
            .unwrap(),
        );
        assert_eq!(empty["count"], Value::from(0_u64));
    }
    #[test]
    fn duplicate_definitions_and_oversized_outputs_fail() {
        let mut duplicate = definitions();
        duplicate.push(duplicate[0].clone());
        assert_eq!(
            invoke("search_tools", &args("", "full"), duplicate),
            Err(HandlerError::Unavailable)
        );
        let oversized = vec![Value::Object(Object::from([
            ("name".into(), Value::String("large".into())),
            ("description".into(), Value::String("x".repeat(900001))),
        ]))];
        assert_eq!(
            invoke("search_tools", &args("", "full"), oversized),
            Err(HandlerError::Unavailable)
        );
    }
}
