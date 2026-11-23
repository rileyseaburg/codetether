//! Tenant-scoped analytics reports, with coherent read-only snapshots.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::collections::BTreeSet;

pub enum Route {
    Funnel,
    Attribution(String),
}
pub fn route(path: &str) -> Option<Route> {
    if path == "/v1/analytics/funnel" {
        return Some(Route::Funnel);
    }
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/analytics/attribution/")?,
    )
    .map(Route::Attribution)
}
struct Filter {
    id: String,
    days: i32,
}
impl Filter {
    fn parse(request: &Request, funnel: bool) -> Result<Self, ()> {
        if !request.body.is_empty() {
            return Err(());
        }
        let mut result = Self {
            id: "default-signup-funnel".into(),
            days: 7,
        };
        let mut seen = BTreeSet::new();
        for pair in request
            .target
            .split_once('?')
            .map_or("", |(_, q)| q)
            .split('&')
            .filter(|s| !s.is_empty())
        {
            if !funnel {
                return Err(());
            }
            let (key, value) = pair.split_once('=').ok_or(())?;
            let decode = crate::conversations::session_listing_http::decode;
            let key = decode(key).ok_or(())?;
            let value = decode(value).ok_or(())?;
            if !seen.insert(key.clone()) {
                return Err(());
            }
            match key.as_str() {
                "funnel_id"
                    if !value.is_empty()
                        && value.len() <= 256
                        && !value.chars().any(char::is_control) =>
                {
                    result.id = value
                }
                "days" => {
                    result.days = value.parse().map_err(|_| ())?;
                    if !(1..=3660).contains(&result.days) {
                        return Err(());
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(result)
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Option<Response> {
    let route = route(request.path())?;
    let (tenant, _) = match authorize(identity, &services, "analytics:admin") {
        Ok(v) => v,
        Err(response) => return Some(response),
    };
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return Some(response);
    }
    let filter = match Filter::parse(request, matches!(route, Route::Funnel)) {
        Ok(v) => v,
        Err(()) => return Some(failure(422, "invalid_analytics_filter")),
    };
    let result = (|| {
        let mut connection = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        for (sql, tag) in [
            ("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY", "BEGIN"),
            ("SET LOCAL statement_timeout='15s'", "SET"),
        ] {
            let result = connection.query(sql, &[]).map_err(|_| Error::Unavailable)?;
            if result.command != tag || result.transaction != Transaction::InTransaction {
                return Err(Error::Unavailable);
            }
        }
        let report = match route {
            Route::Funnel => funnel(&mut connection, &tenant, &filter, now)?,
            Route::Attribution(user) => one(
                &mut connection,
                include_str!("../../sql/analytics_attribution.sql"),
                &[Some(&tenant), Some(&user)],
            )?,
        };
        command(&mut connection, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(report)
    })();
    Some(match result {
        Ok(Some(report)) if json::encode(&Value::Object(report.clone())).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &Value::Object(report)))
        }
        Ok(Some(_)) => failure(413, "analytics_report_too_large"),
        Ok(None) => failure(404, "funnel_not_found"),
        Err(_) => failure(503, "analytics_report_unavailable"),
    })
}

fn funnel(
    connection: &mut Session,
    tenant: &str,
    filter: &Filter,
    now: &Timestamp,
) -> Result<Option<Object>, Error> {
    let Some(definition) = one(
        connection,
        "SELECT jsonb_build_object('name',name,'steps',steps) FROM analytics_funnels WHERE id=$1 AND (tenant_id=$2 OR tenant_id IS NULL)",
        &[Some(&filter.id), Some(tenant)],
    )?
    else {
        return Ok(None);
    };
    let Some(Value::String(name)) = definition.get("name") else {
        return Err(Error::Unavailable);
    };
    let Some(Value::Array(definitions)) = definition.get("steps") else {
        return Err(Error::Unavailable);
    };
    if definitions.len() > 100 {
        return Err(Error::Unavailable);
    }
    let mut steps = Vec::new();
    for value in definitions {
        let Value::Object(row) = value else {
            return Err(Error::Unavailable);
        };
        let Some(Value::String(event)) = row
            .get("event_type")
            .filter(|v| matches!(v,Value::String(s) if !s.is_empty() && s.len()<=256))
        else {
            return Err(Error::Unavailable);
        };
        let label = match row.get("name") {
            None => event,
            Some(Value::String(s)) if s.len() <= 1024 => s,
            _ => return Err(Error::Unavailable),
        };
        steps.push((event.clone(), label.clone()));
    }
    let types = json::encode(&Value::Array(
        steps
            .iter()
            .map(|(event, _)| Value::String(event.clone()))
            .collect(),
    ));
    let days = filter.days.to_string();
    let time = now.isoformat();
    let mut report = one(
        connection,
        include_str!("../../sql/analytics_funnel_counts.sql"),
        &[Some(tenant), Some(&types), Some(&days), Some(&time)],
    )?
    .ok_or(Error::Unavailable)?;
    let Some(Value::Object(counts)) = report.remove("counts") else {
        return Err(Error::Unavailable);
    };
    let mut first = 0;
    let mut previous = 0;
    let mut result = Vec::new();
    for (index, (event, label)) in steps.into_iter().enumerate() {
        let count = match counts.get(&event) {
            None => 0,
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Unavailable)?,
            _ => return Err(Error::Unavailable),
        };
        if index == 0 {
            first = count;
        }
        result.push(Value::Object(Object::from([
            ("step_name".into(), Value::String(label)),
            ("event_type".into(), Value::String(event)),
            ("count".into(), Value::from(count)),
            (
                "conversion_rate".into(),
                if index == 0 {
                    Value::from(100_u64)
                } else {
                    percentage(count, previous)?
                },
            ),
            (
                "overall_rate".into(),
                if index == 0 {
                    Value::from(100_u64)
                } else {
                    percentage(count, first)?
                },
            ),
        ])));
        previous = count;
    }
    report.insert("funnel_name".into(), Value::String(name.clone()));
    report.insert("total_entered".into(), Value::from(first));
    report.insert("total_converted".into(), Value::from(previous));
    report.insert(
        "overall_conversion_rate".into(),
        percentage(previous, first)?,
    );
    report.insert("steps".into(), Value::Array(result));
    Ok(Some(report))
}

/// Round rational percentages to two decimal places, ties to even, without
/// overflowing a 64-bit count or dividing by zero.
fn percentage(count: u64, total: u64) -> Result<Value, Error> {
    if total == 0 {
        return Ok(Value::from(0_u64));
    }
    let numerator = u128::from(count) * 10000;
    let divisor = u128::from(total);
    let mut rounded = numerator / divisor;
    let remainder = numerator % divisor;
    if remainder * 2 > divisor || (remainder * 2 == divisor && rounded % 2 == 1) {
        rounded += 1;
    }
    json::parse(&format!("{}.{:02}", rounded / 100, rounded % 100)).map_err(|_| Error::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_percentages_and_bounded_queries() {
        assert_eq!(json::encode(&percentage(1, 32).unwrap()), "3.12");
        assert_eq!(json::encode(&percentage(3, 32).unwrap()), "9.38");
        assert_eq!(percentage(1, 0).unwrap(), Value::from(0_u64));
        assert!(percentage(u64::MAX, 1).is_ok());
        let req = |target: &str| Request {
            method: "GET".into(),
            target: target.into(),
            headers: vec![],
            trailers: vec![],
            body: vec![],
        };
        assert_eq!(
            Filter::parse(&req("/?days=7&funnel_id=my%2Dfunnel"), true)
                .unwrap()
                .id,
            "my-funnel"
        );
        for query in [
            "/?days=0",
            "/?days=-1",
            "/?days=3661",
            "/?days=7&days=8",
            "/?tenant_id=other",
            "/?funnel_id=%00",
        ] {
            assert!(Filter::parse(&req(query), true).is_err());
        }
        assert!(Filter::parse(&req("/?days=7"), false).is_err());
    }
}
