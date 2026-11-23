//! Bounded loop/history listing after shared proactive-read authorization.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows},
    execution_rest::{failure, no_store},
    loop_http::{Route, response_row},
    usage::Config,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
};
use std::collections::BTreeSet;
struct Filter {
    limit: u32,
    offset: u32,
    status: Option<String>,
    persona: Option<String>,
}
impl Filter {
    fn parse(target: &str, history: bool) -> Result<Self, ()> {
        let mut result = Self {
            limit: 50,
            offset: 0,
            status: None,
            persona: None,
        };
        let mut seen = BTreeSet::new();
        for pair in target
            .split_once('?')
            .map_or("", |(_, query)| query)
            .split('&')
            .filter(|p| !p.is_empty())
        {
            let (key, value) = pair.split_once('=').ok_or(())?;
            let decode = crate::conversations::session_listing_http::decode;
            let key = decode(key).ok_or(())?;
            let value = decode(value).ok_or(())?;
            if !seen.insert(key.clone()) || value.contains('\0') {
                return Err(());
            }
            match key.as_str() {
                "limit" => {
                    result.limit = value.parse().map_err(|_| ())?;
                    if !(1..=200).contains(&result.limit) {
                        return Err(());
                    }
                }
                "offset" => {
                    result.offset = value.parse().map_err(|_| ())?;
                    if result.offset > i32::MAX as u32 {
                        return Err(());
                    }
                }
                "status" | "persona_slug" if !history && value.len() <= 100 => {
                    if !value.is_empty() {
                        if key == "status" {
                            result.status = Some(value);
                        } else {
                            result.persona = Some(value);
                        }
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(result)
    }
}
pub(super) fn handle(request: &Request, config: &Config, tenant: &str, route: Route) -> Response {
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push((
            "Allow".into(),
            if matches!(route, Route::Collection) {
                "GET, POST"
            } else {
                "GET"
            }
            .into(),
        ));
        return response;
    }
    let history = matches!(route, Route::Iterations(_));
    let filter = match Filter::parse(&request.target, history) {
        Ok(filter) if request.body.is_empty() => filter,
        _ => return failure(422, "invalid_loop_filter"),
    };
    let result = (|| {
        let mut connection = Session::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let limit = filter.limit.to_string();
        let offset = filter.offset.to_string();
        let found=match route {
            Route::Iterations(id)=>{
                if one(&mut connection,"SELECT jsonb_build_object('id',id) FROM perpetual_loops WHERE id=$1 AND tenant_id=$2 FOR SHARE",&[Some(&id),Some(tenant)])?.is_none() {
                    return Ok(None);
                }
                rows(&mut connection,
                    "SELECT to_jsonb(i) FROM perpetual_loop_iterations i JOIN perpetual_loops l ON l.id=i.loop_id WHERE l.id=$1 AND l.tenant_id=$2 ORDER BY i.iteration_number DESC,i.id LIMIT $3::integer OFFSET $4::integer",
                    &[Some(&id),Some(tenant),Some(&limit),Some(&offset)])?
                    .into_iter().map(iteration_row).collect()
            }
            Route::Collection=>{
                rows(&mut connection,
                    "SELECT to_jsonb(l) FROM perpetual_loops l WHERE tenant_id=$1 AND ($2::text IS NULL OR status=$2) AND ($3::text IS NULL OR persona_slug=$3) ORDER BY created_at DESC,id LIMIT $4::integer OFFSET $5::integer",
                    &[Some(tenant),filter.status.as_deref(),filter.persona.as_deref(),Some(&limit),Some(&offset)])?
                    .into_iter().map(response_row).collect()
            }
            Route::Detail(_)=>return Err(Error::Invalid),
        };
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        Ok(Some(Value::Array(found)))
    })();
    match result {
        Ok(Some(value)) if json::encode(&value).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &value))
        }
        Ok(Some(_)) => failure(413, "loop_page_too_large"),
        Ok(None) => failure(404, "loop_not_found"),
        Err(_) => failure(503, "loop_listing_unavailable"),
    }
}
fn iteration_row(mut row: Object) -> Value {
    for field in ["input_state", "output_state"] {
        if !matches!(row.get(field), Some(Value::Object(_))) {
            row.insert(field.into(), Value::Object(Object::new()));
        }
    }
    Value::Object(row)
}
