//! Loop creation/deletion after proactive permission checks.
use super::{
    Session, Transaction,
    conversations::Database,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::{Services, patch, response_row},
    usage::Config,
};
use crate::{
    conversations::access,
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
struct Create {
    persona: String,
    workspace: String,
    fields: [Option<String>; 5],
}
impl Create {
    fn parse(body: &[u8]) -> Result<Self, ()> {
        if body.len() > 256 * 1024 {
            return Err(());
        }
        let Value::Object(mut row) =
            json::parse(std::str::from_utf8(body).map_err(|_| ())?).map_err(|_| ())?
        else {
            return Err(());
        };
        let Some(Value::String(persona)) = row.remove("persona_slug") else {
            return Err(());
        };
        if persona.is_empty() || persona.len() > 100 || persona.contains('\0') {
            return Err(());
        }
        let workspace = row.remove("workspace_id");
        let legacy = row.remove("codebase_id");
        if workspace.is_some() && legacy.is_some() && workspace != legacy {
            return Err(());
        }
        let Some(Value::String(workspace)) = workspace.or(legacy) else {
            return Err(());
        };
        if workspace.is_empty() || workspace.len() > 1024 || workspace.contains('\0') {
            return Err(());
        }
        if row.contains_key("status") || row.values().any(|v| *v == Value::Null) {
            return Err(());
        }
        for (key, value) in [
            ("iteration_interval_seconds", 300_i64.into()),
            ("max_iterations_per_day", 100_i64.into()),
            ("daily_cost_ceiling_cents", 500_i64.into()),
            ("state", Value::Object(Object::new())),
        ] {
            if !row.contains_key(key) {
                row.insert(key.into(), value);
            }
        }
        let fields = patch(json::encode(&Value::Object(row)).as_bytes())?;
        Ok(Self {
            persona,
            workspace,
            fields,
        })
    }
}
pub(super) fn create(
    request: &Request,
    user: &Object,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    if request.target.contains('?') {
        return failure(422, "invalid_loop_request");
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return failure(415, "json_required");
    }
    let data = match Create::parse(&request.body) {
        Ok(data) => data,
        Err(()) => return failure(422, "invalid_loop_create"),
    };
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return failure(403, "tenant_required");
    };
    let input = match build_input(
        user,
        "tasks:write",
        &Object::from([("tenant_id".into(), Value::String(tenant.clone()))]),
        services.roles,
    ) {
        Ok(input) => input,
        Err(_) => return failure(401, "invalid_identity"),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "policy_unavailable"),
    }
    let config = services.database;
    let database = match Database::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    ) {
        Ok(db) => db,
        Err(_) => return failure(503, "workspace_unavailable"),
    };
    let binding = match access::authorize_workspace(
        &data.workspace,
        &Verified(user.clone()),
        &database,
        services.opa,
        services.roles,
    ) {
        Ok(binding) => binding,
        Err(access::Error::Unavailable) => return failure(503, "workspace_unavailable"),
        Err(_) => return failure(403, "workspace_denied"),
    };
    let id = match Uuid::generate() {
        Ok(id) => id.hyphenated(),
        Err(_) => return failure(503, "id_unavailable"),
    };
    let owner = ["user_id", "id", "sub"]
        .iter()
        .find_map(|key| match user.get(*key) {
            Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
            _ => None,
        });
    let result = (|| {
        let mut connection = Session::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        one(&mut connection,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",&[Some(binding.id()),Some(tenant),Some(binding.path())])?.ok_or(Error::Forbidden)?;
        one(&mut connection,"SELECT jsonb_build_object('slug',slug) FROM worker_profiles WHERE slug=$1 AND (tenant_id=$2 OR (tenant_id IS NULL AND is_builtin=true)) FOR SHARE",&[Some(&data.persona),Some(tenant)])?.ok_or(Error::Forbidden)?;
        let fields = &data.fields;
        let row=one(&mut connection,
            "WITH created AS (INSERT INTO perpetual_loops(id,tenant_id,user_id,persona_slug,workspace_id,state,iteration_interval_seconds,max_iterations_per_day,daily_cost_ceiling_cents,created_at,updated_at,iterations_today_reset_at,cost_today_reset_at) VALUES ($1,$2,$3,$4,$5,$6::jsonb,$7::integer,$8::integer,$9::integer,$10::timestamptz,$10::timestamptz,$10::timestamptz,$10::timestamptz) RETURNING *) SELECT to_jsonb(created) FROM created",
            &[Some(&id),Some(tenant),owner,Some(&data.persona),Some(binding.id()),fields[4].as_deref(),fields[1].as_deref(),fields[2].as_deref(),fields[3].as_deref(),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
        command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(row)
    })();
    match result {
        Ok(row) => {
            let mut response = no_store(Response::json(201, &response_row(row)));
            response
                .headers
                .push(("Location".into(), format!("/v1/proactive/loops/{id}")));
            response
        }
        Err(Error::Forbidden) => failure(403, "loop_scope_denied"),
        Err(Error::OutcomeUnknown) => unknown(&id),
        Err(_) => failure(503, "loop_create_unavailable"),
    }
}
pub(super) fn delete(request: &Request, config: &Config, tenant: &str, id: &str) -> Response {
    if request.target.contains('?') || !request.body.is_empty() {
        return failure(422, "invalid_loop_request");
    }
    let result = (|| {
        let mut connection = Session::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let removed=one(&mut connection,"WITH removed AS (DELETE FROM perpetual_loops WHERE id=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(removed) FROM removed",&[Some(id),Some(tenant)])?.is_some();
        command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok::<_, Error>(removed)
    })();
    match result {
        Ok(true) => no_store(Response {
            status: 204,
            headers: vec![],
            body: vec![],
        }),
        Ok(false) => failure(404, "loop_not_found"),
        Err(Error::OutcomeUnknown) => unknown(id),
        Err(_) => failure(503, "loop_delete_unavailable"),
    }
}
fn unknown(id: &str) -> Response {
    no_store(Response::json(
        503,
        &Value::Object(Object::from([
            (
                "detail".into(),
                Value::String("loop_mutation_outcome_unknown".into()),
            ),
            ("loop_id".into(), Value::String(id.into())),
        ])),
    ))
}
