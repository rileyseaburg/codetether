//! Validated health-check configuration. Probe execution is a separate service.
use crate::{
    http::Request,
    json::{self, Value},
};
use std::collections::BTreeSet;

pub(super) const FIELDS: [&str; 6] = [
    "name",
    "description",
    "check_type",
    "check_config",
    "interval_seconds",
    "enabled",
];
pub(super) fn fields(request: &Request, create: bool) -> Result<[Option<String>; 6], u16> {
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return Err(415);
    }
    if request.body.len() > 256 * 1024 {
        return Err(413);
    }
    let Value::Object(data) = json::parse(std::str::from_utf8(&request.body).map_err(|_| 422_u16)?)
        .map_err(|_| 422_u16)?
    else {
        return Err(422);
    };
    let mut result: [Option<String>; 6] = Default::default();
    if create {
        result[1] = Some(String::new());
        result[3] = Some("{}".into());
        result[4] = Some("300".into());
        result[5] = Some("true".into());
    }
    if data.is_empty() {
        return Err(422);
    }
    for (key, value) in data.iter() {
        let i = FIELDS.iter().position(|f| f == key).ok_or(422_u16)?;
        if i == 2 && !create {
            return Err(422);
        }
        result[i] = Some(match (i, value) {
            (0, Value::String(s))
                if !s.is_empty() && s.chars().count() <= 255 && !s.contains(char::from(0)) =>
            {
                s.clone()
            }
            (1, Value::String(s)) if !s.contains(char::from(0)) => s.clone(),
            (2, Value::String(s))
                if matches!(s.as_str(), "http" | "db_query" | "metric" | "task_queue") =>
            {
                s.clone()
            }
            (3, Value::Object(_)) => json::encode(value),
            (4, Value::Number(n)) => {
                let n = n.as_str().parse::<i32>().map_err(|_| 422_u16)?;
                if n < 10 {
                    return Err(422);
                }
                n.to_string()
            }
            (5, Value::Bool(b)) => b.to_string(),
            _ => return Err(422),
        });
    }
    if create && (result[0].is_none() || result[2].is_none()) {
        return Err(422);
    }
    Ok(result)
}
pub(super) struct Filter {
    pub kind: Option<String>,
    pub status: Option<String>,
    pub limit: String,
    pub offset: String,
}
impl Filter {
    pub fn parse(request: &Request) -> Result<Self, ()> {
        if !request.body.is_empty() {
            return Err(());
        }
        let mut result = Self {
            kind: None,
            status: None,
            limit: "50".into(),
            offset: "0".into(),
        };
        let mut seen = BTreeSet::new();
        for pair in request
            .target
            .split_once('?')
            .map_or("", |(_, q)| q)
            .split('&')
            .filter(|v| !v.is_empty())
        {
            let (k, v) = pair.split_once('=').ok_or(())?;
            let decode = crate::conversations::session_listing_http::decode;
            let k = decode(k).ok_or(())?;
            let v = decode(v).ok_or(())?;
            if !seen.insert(k.clone()) || v.contains(char::from(0)) {
                return Err(());
            }
            match k.as_str() {
                "check_type"
                    if matches!(v.as_str(), "http" | "db_query" | "metric" | "task_queue") =>
                {
                    result.kind = Some(v)
                }
                "last_status"
                    if matches!(v.as_str(), "unknown" | "healthy" | "degraded" | "failed") =>
                {
                    result.status = Some(v)
                }
                "limit" | "offset" => {
                    let n = v.parse::<i32>().map_err(|_| ())?;
                    if (k == "limit" && !(1..=200).contains(&n)) || n < 0 {
                        return Err(());
                    }
                    if k == "limit" {
                        result.limit = n.to_string();
                    } else {
                        result.offset = n.to_string();
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(result)
    }
}
