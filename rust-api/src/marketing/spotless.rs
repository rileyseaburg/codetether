//! Pure Spotless MCP request planning. No credentials or network side effects.
//! The executor must bind an upstream account to the verified tenant and authorize
//! the operation before sending any request, including automation activation.
use crate::json::{self, Object, Value};
pub mod execute;
mod graph;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gateway {
    Orpc,
    Rust,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub gateway: Gateway,
    pub method: &'static str,
    pub path: String,
    pub body: Object,
    pub activate_on_success: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    UnknownTool,
    InvalidArguments,
}
pub fn definitions() -> Vec<Value> {
    let Value::Array(items) =
        json::parse(include_str!("spotless_catalog.json")).expect("static catalog")
    else {
        unreachable!()
    };
    items
}
fn obj(value: &Value) -> Result<&Object, Error> {
    if let Value::Object(o) = value {
        Ok(o)
    } else {
        Err(Error::InvalidArguments)
    }
}
fn text(value: &Value) -> Result<&str, Error> {
    if let Value::String(s) = value {
        Ok(s)
    } else {
        Err(Error::InvalidArguments)
    }
}
fn valid(value: &Value, schema: &Object) -> bool {
    if let Some(Value::Array(choices)) = schema.get("anyOf") {
        return choices
            .iter()
            .any(|s| obj(s).is_ok_and(|s| valid(value, s)));
    }
    let kind = schema.get("type").and_then(|v| text(v).ok()).unwrap_or("");
    let typed = match (kind, value) {
        ("string", Value::String(s)) => !s.contains('\0') && s.len() <= 65536,
        ("integer", Value::Number(n)) => n.as_str().parse::<i64>().is_ok(),
        ("number", Value::Number(_)) | ("boolean", Value::Bool(_)) => true,
        ("object", Value::Object(o)) => schema
            .get("properties")
            .and_then(|v| obj(v).ok())
            .is_none_or(|props| {
                o.iter().all(|(k, v)| {
                    props
                        .get(k)
                        .and_then(|s| obj(s).ok())
                        .is_some_and(|s| valid(v, s))
                })
            }),
        ("array", Value::Array(a)) => {
            a.len() <= 1000
                && a.iter().all(|v| {
                    schema
                        .get("items")
                        .and_then(|s| obj(s).ok())
                        .is_none_or(|s| valid(v, s))
                })
        }
        _ => false,
    };
    typed
        && schema
            .get("enum")
            .is_none_or(|allowed| matches!(allowed,Value::Array(a) if a.contains(value)))
}
fn arguments(name: &str, args: &Object) -> Result<Object, Error> {
    if json::encode(&Value::Object(args.clone())).len() > 512 * 1024 {
        return Err(Error::InvalidArguments);
    }
    let definition = definitions()
        .into_iter()
        .find(|v| obj(v).ok().and_then(|o| o.get("name")) == Some(&Value::String(name.into())))
        .ok_or(Error::UnknownTool)?;
    let schema = obj(&obj(&definition)?["inputSchema"])?;
    let props = obj(&schema["properties"])?;
    if args.iter().any(|(k, v)| {
        props
            .get(k)
            .and_then(|s| obj(s).ok())
            .is_none_or(|s| !valid(v, s))
    }) {
        return Err(Error::InvalidArguments);
    }
    if let Some(Value::Array(required)) = schema.get("required") {
        for key in required {
            if args.get(text(key)?).is_none_or(empty) {
                return Err(Error::InvalidArguments);
            }
        }
    }
    let mut result = args.clone();
    for (k, v) in props.iter() {
        if !result.contains_key(k)
            && let Some(default) = obj(v)?.get("default")
        {
            result.insert(k.clone(), default.clone());
        }
    }
    Ok(result)
}
fn empty(v: &Value) -> bool {
    matches!(v, Value::Null)
        || matches!(v,Value::String(s) if s.trim().is_empty())
        || matches!(v,Value::Array(a) if a.is_empty())
}
fn defaults(a: &mut Object, raw: &str) {
    let Value::Object(d) = json::parse(raw).expect("static defaults") else {
        unreachable!()
    };
    for (k, v) in d.iter() {
        if !a.contains_key(k) {
            a.insert(k.clone(), v.clone());
        }
    }
}
fn fields(a: &Object, spec: &str, skip: bool) -> Object {
    spec.split_whitespace()
        .filter_map(|s| {
            let (from, to) = s.split_once(':').unwrap_or((s, s));
            let value = a.get(from).cloned().unwrap_or(Value::Null);
            if skip && empty(&value) {
                None
            } else {
                Some((to.into(), value))
            }
        })
        .collect()
}
fn encoded(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char)
        } else {
            out.push_str(&format!("%{b:02X}"))
        }
    }
    out
}

pub fn plan(name: &str, args: &Object) -> Result<Plan, Error> {
    let mut a = arguments(name, args)?;
    let mut gateway = Gateway::Orpc;
    let mut method = "POST";
    let mut activate = false;
    let (path, body) = match name.strip_prefix("spotless_").ok_or(Error::UnknownTool)? {
        "generate_creative" | "batch_generate_creatives" => {
            gateway = Gateway::Rust;
            let batch = name.ends_with("creatives");
            (
                if batch {
                    "/api/creative-assets/batch-generate"
                } else {
                    "/api/creative-assets/generate"
                }
                .into(),
                fields(
                    &a,
                    if batch {
                        "concepts aspect_ratio initiative_id"
                    } else {
                        "concept aspect_ratio initiative_id"
                    },
                    false,
                ),
            )
        }
        "get_top_creatives" => {
            gateway = Gateway::Rust;
            method = "GET";
            let Some(Value::Number(n)) = a.get("limit") else {
                return Err(Error::InvalidArguments);
            };
            let limit = n
                .as_str()
                .parse::<u32>()
                .map_err(|_| Error::InvalidArguments)?;
            if !(1..=1000).contains(&limit) {
                return Err(Error::InvalidArguments);
            };
            (
                format!("/api/creative-assets/top-performers?limit={limit}"),
                Object::new(),
            )
        }
        "analyze_creative_performance" => {
            gateway = Gateway::Rust;
            method = "GET";
            (
                "/api/creative-assets/analyze-concepts".into(),
                Object::new(),
            )
        }
        "create_campaign" => {
            defaults(&mut a, r#"{"targeting":{},"creative_asset_ids":[]}"#);
            (
                "campaigns/create".into(),
                fields(
                    &a,
                    "name platforms objective budget budget_type:budgetType targeting creative_asset_ids:creativeAssetIds funnel_id:funnelId initiative_id:initiativeId",
                    false,
                ),
            )
        }
        "update_campaign_status" => (
            "campaigns/updateStatus".into(),
            fields(&a, "campaign_id:id status", false),
        ),
        "update_campaign_budget" => (
            "campaigns/updateBudget".into(),
            fields(&a, "campaign_id:id budget", false),
        ),
        "get_campaign_metrics" => (
            "campaigns/getMetrics".into(),
            fields(&a, "campaign_id:id", false),
        ),
        "list_campaigns" => (
            "campaigns/list".into(),
            fields(&a, "status initiative_id:initiativeId platform", true),
        ),
        "create_automation" => {
            defaults(&mut a, r#"{"trigger_config":{},"steps":[]}"#);
            activate = a.get("auto_activate") == Some(&Value::Bool(true));
            ("automations/create".into(), graph::build(&a)?)
        }
        "trigger_automation" => {
            defaults(&mut a, r#"{"metadata":{}}"#);
            (
                "automations/trigger".into(),
                fields(
                    &a,
                    "trigger_type:triggerType lead_id:leadId customer_id:customerId email metadata",
                    false,
                ),
            )
        }
        "list_automations" => ("automations/list".into(), fields(&a, "status", true)),
        "update_automation_status" => (
            "automations/updateStatus".into(),
            fields(&a, "automation_id:id status", false),
        ),
        "create_geo_audience" => {
            let mut b = fields(&a, "name initiative_id:initiativeId platforms", false);
            b.insert("type".into(), Value::String("geo".into()));
            b.insert(
                "targeting".into(),
                Value::Object(fields(&a, "zip_codes:zipCodes", false)),
            );
            ("audiences/create".into(), b)
        }
        "create_lookalike_audience" => (
            "audiences/createLookalike".into(),
            fields(
                &a,
                "name initiative_id:initiativeId source:sourceType lookalike_percent:lookalikePercent platforms",
                false,
            ),
        ),
        "create_custom_audience" => {
            defaults(&mut a, r#"{"emails":[],"phones":[]}"#);
            if empty(&a["emails"]) && empty(&a["phones"]) {
                return Err(Error::InvalidArguments);
            };
            (
                "audiences/createCustom".into(),
                fields(
                    &a,
                    "name initiative_id:initiativeId emails phones platforms",
                    false,
                ),
            )
        }
        "get_trash_zone_zips" => {
            gateway = Gateway::Rust;
            method = "GET";
            let Value::Array(zones) = &a["zone_ids"] else {
                return Err(Error::InvalidArguments);
            };
            let zones = zones
                .iter()
                .map(|v| text(v).map(encoded))
                .collect::<Result<Vec<_>, _>>()?
                .join(",");
            (
                format!("/api/trash-zones/zip-codes?zones={zones}"),
                Object::new(),
            )
        }
        "get_unified_metrics" => (
            "analytics/getUnifiedMetrics".into(),
            fields(
                &a,
                "start_date:startDate end_date:endDate initiative_id:initiativeId",
                false,
            ),
        ),
        "get_roi_metrics" => (
            "analytics/getROIMetrics".into(),
            fields(&a, "start_date:startDate end_date:endDate", false),
        ),
        "get_channel_performance" => {
            let channel = text(&a["channel"])?;
            let platform = matches!(channel, "facebook" | "tiktok" | "google");
            (
                if platform {
                    format!("{channel}/getMetrics")
                } else {
                    "analytics/getChannelMetrics".into()
                },
                fields(
                    &a,
                    if platform {
                        "start_date:startDate end_date:endDate"
                    } else {
                        "channel start_date:startDate end_date:endDate"
                    },
                    false,
                ),
            )
        }
        "thompson_sample_budget" => {
            gateway = Gateway::Rust;
            (
                "/api/ml/thompson-sample".into(),
                fields(&a, "channels initiative_id zip_code", false),
            )
        }
        "get_conversion_attribution" => {
            gateway = Gateway::Rust;
            method = "GET";
            let b = fields(&a, "customer_id conversion_id", true);
            if b.is_empty() {
                return Err(Error::InvalidArguments);
            };
            ("/api/attribution/chain".into(), b)
        }
        "sync_facebook_metrics" | "sync_tiktok_metrics" | "sync_google_metrics" => {
            let platform = name
                .strip_prefix("spotless_sync_")
                .unwrap()
                .strip_suffix("_metrics")
                .unwrap();
            (format!("{platform}/syncMetrics"), Object::new())
        }
        "send_facebook_conversion" => (
            "facebook/sendConversion".into(),
            fields(
                &a,
                "event_name:eventName email phone value currency event_id:eventId",
                false,
            ),
        ),
        "send_tiktok_event" => (
            "tiktok/sendEvent".into(),
            fields(
                &a,
                "event_name:eventName email phone value event_id:eventId",
                false,
            ),
        ),
        _ => return Err(Error::UnknownTool),
    };
    Ok(Plan {
        gateway,
        method,
        path: if gateway == Gateway::Orpc {
            format!("/orpc/{path}")
        } else {
            path
        },
        body,
        activate_on_success: activate,
    })
}

pub mod access;
pub mod config;
