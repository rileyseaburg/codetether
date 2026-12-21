//! Safe, task-local action summaries shared by cursor replay and Project Bus.
use super::{Object, Value, json, object, string, text};
use std::collections::BTreeMap;

fn field<'a>(source: &'a Object, names: &[&str]) -> Option<&'a str> {
    names
        .iter()
        .map(|key| string(source, key, "").trim())
        .find(|v| !v.is_empty())
}

fn action(event: &Object, chunk: &Object, index: usize) -> Option<Object> {
    let empty = Object::new();
    let mut kind = field(event, &["codetether_event_type", "type"])?;
    let part = if kind == "message.part.updated" {
        let nested = object(object(event, "properties", &empty), "part", &empty);
        kind = field(nested, &["type"])?;
        nested
    } else {
        object(event, "part", object(event, "payload", event))
    };
    let (kind, default_status) = match kind {
        "step_start" | "step-start" | "part.step-start" => ("step_start", "started"),
        "step_finish" | "step-finish" | "part.step-finish" => ("step_finish", "finished"),
        "tool.call" | "tool_call" | "tool.started" => ("tool", "running"),
        "tool.result" | "tool_result" | "tool.completed" => ("tool", "completed"),
        "tool" | "tool_use" | "part.tool" | "action" | "subtask" => ("tool", "recorded"),
        _ => return None,
    };
    let Value::Number(cursor) = chunk.get("cursor")? else {
        return None;
    };
    let id = if let Some(call) =
        field(part, &["call_id", "callID", "tool_call_id"]).filter(|v| v.len() <= 256)
    {
        format!("call:{call}")
    } else if let Some(part_id) = field(part, &["part_id", "id"]).filter(|v| v.len() <= 256) {
        format!("part:{part_id}")
    } else {
        format!("chunk:{}:{index}", cursor.as_str())
    };
    let state = object(part, "state", part);
    let status = match field(state, &["status"]).or(field(part, &["status"])) {
        Some("error" | "failed") => "failed",
        Some("success" | "completed") => "completed",
        Some("running" | "started" | "pending") => "running",
        Some("cancelled" | "canceled") => "cancelled",
        _ if state
            .get("error")
            .is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false))) =>
        {
            "failed"
        }
        _ => default_status,
    };
    let mut out = Object::from([
        ("action_id".into(), text(&id)),
        ("output_cursor".into(), Value::Number(cursor.clone())),
        ("type".into(), text(kind)),
        ("status".into(), text(status)),
    ]);
    if kind == "tool" {
        let name = field(part, &["tool", "tool_name", "name"])
            .or_else(|| field(object(part, "function", &empty), &["name"]))
            .unwrap_or("Tool");
        out.insert(
            "tool_name".into(),
            text(&name.chars().take(64).collect::<String>()),
        );
    }
    if let Some(Value::String(time)) = chunk.get("timestamp") {
        out.insert("timestamp".into(), text(time));
    }
    Some(out)
}

pub(crate) fn project(chunk: &Object) -> Vec<Object> {
    if let Some(Value::Object(event)) = chunk.get("event") {
        if let Some(summary) = action(event, chunk, 0) {
            return vec![summary];
        }
        // Never reinterpret a typed non-action (including reasoning) as a tool.
        if event.contains_key("type") {
            return vec![];
        }
    }
    let mut result = Vec::new();
    for (index, line) in string(chunk, "output", "")
        .lines()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .enumerate()
    {
        if !line.starts_with('{') {
            return vec![];
        }
        let Ok(Value::Object(event)) = json::parse(line) else {
            return vec![];
        };
        if let Some(summary) = action(&event, chunk, index) {
            result.push(summary);
        }
    }
    result
}

/// Count unique calls in this bounded page. A total is known only for a complete first page.
pub(crate) fn add_page(page: &mut Object, since: i64, only_actions: bool) -> Result<(), ()> {
    let Some(Value::Array(chunks)) = page.get("outputs") else {
        return Err(());
    };
    let mut indices = BTreeMap::new();
    let mut actions = Vec::new();
    for chunk in chunks {
        let Value::Object(chunk) = chunk else {
            return Err(());
        };
        for item in project(chunk) {
            let id = string(&item, "action_id", "").to_owned();
            let index = *indices.entry(id).or_insert(actions.len());
            if index == actions.len() {
                if index >= 4096 {
                    return Err(());
                }
                actions.push(Value::Object(item));
            } else {
                actions[index] = Value::Object(item);
            }
        }
    }
    let count = Value::from(actions.len() as i64);
    if only_actions {
        page.remove("outputs");
        let total = if since == 0 && page.get("has_more") == Some(&Value::Bool(false)) {
            count.clone()
        } else {
            Value::Null
        };
        page.insert("total".into(), total);
    }
    page.insert("action_count".into(), count);
    page.insert("actions".into(), Value::Array(actions));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_updates_coalesce_by_id_without_returning_private_bodies() {
        let Value::Object(mut page) = json::parse(r#"{
          "task_id":"one","next_cursor":5,"has_more":false,"outputs":[
            {"cursor":1,"event":{"type":"tool.call","payload":{"call_id":"a","tool":"read","input":"private"}}},
            {"cursor":2,"event":{"type":"message.part.updated","properties":{"part":{"type":"tool","callID":"a","tool":"read","state":{"status":"error","output":"private"}}}}},
            {"cursor":3,"event":{"type":"tool.result","payload":{"call_id":"b","tool":"read","output":"private"}}},
            {"cursor":4,"output":"{\"type\":\"step_start\"}\n{\"type\":\"step_finish\"}"},
            {"cursor":5,"event":{"type":"agent.reasoning","payload":{"text":"private"}},"output":"{\"type\":\"tool\",\"tool\":\"private\"}"}
          ]}"#).unwrap() else {panic!()};
        add_page(&mut page, 0, true).unwrap();
        assert_eq!(page["total"], Value::from(4_i64));
        let Value::Array(actions) = &page["actions"] else {
            panic!()
        };
        let Value::Object(first) = &actions[0] else {
            panic!()
        };
        assert_eq!(first["status"], text("failed"));
        assert_eq!(first["output_cursor"], Value::from(2_i64));
        let body = json::encode(&Value::Object(page));
        assert!(body.contains("chunk:4:1"));
        assert!(!body.contains("private"));
    }

    #[test]
    fn an_empty_page_can_have_more_chunks() {
        let Value::Object(mut page) = json::parse(
            r#"{"has_more":true,"next_cursor":12,"outputs":[{"cursor":12,"output":"narration"}]}"#,
        )
        .unwrap() else {
            panic!()
        };
        add_page(&mut page, 11, true).unwrap();
        assert_eq!(page["total"], Value::Null);
        assert_eq!(page["action_count"], Value::from(0_i64));
        assert_eq!(page["next_cursor"], Value::from(12_i64));
    }
}
