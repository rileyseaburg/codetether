//! Idempotent, workspace-bound strategist bootstrap. Existing human control wins.
use super::{
    Transaction,
    conversations::Database,
    execution_claim::{Error, command, one, text},
    loop_http::Services,
    queue_runs,
};
use crate::{
    conversations::access,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const ID: &str = "loop-marketing-strategist";
pub struct Options {
    pub interval: u32,
    pub max_daily: u32,
    pub cost_ceiling: u32,
}
impl Options {
    pub fn validate(&self) -> Result<(), Error> {
        if self.interval < 30
            || self.interval > i32::MAX as u32
            || !(1..=10000).contains(&self.max_daily)
            || self.cost_ceiling > i32::MAX as u32
        {
            Err(Error::Invalid)
        } else {
            Ok(())
        }
    }
}
fn initial(now: &Timestamp) -> Value {
    let Value::Object(mut state)=json::parse(r#"{"strategy_version":1,"focus_areas":["conversion_rate_optimization","cost_per_acquisition","channel_mix_efficiency"],"kpis":{"target_roas":3.0,"target_cpa_dollars":30.0,"target_conversion_rate":0.05},"channels_active":["google_ads_search","google_ads_video","organic_seo"],"learnings":[],"last_analysis":null,"iteration_history":[]}"#).expect("static strategy JSON")else{unreachable!()};
    state.insert("created_at".into(), Value::String(now.isoformat()));
    Value::Object(state)
}
/// True means created, false means an existing matching loop was left unchanged.
pub fn ensure(
    services: Services<'_>,
    identity: &impl IdentityVerifier,
    workspace: &str,
    options: &Options,
    now: &Timestamp,
) -> Result<bool, Error> {
    options.validate()?;
    let (tenant, actor) =
        queue_runs::authorize(identity, &services, "proactive:write").map_err(|r| {
            if r.status == 503 {
                Error::Unavailable
            } else {
                Error::Forbidden
            }
        })?;
    let database = Database::from_config(services.database).map_err(|_| Error::Unavailable)?;
    let binding =
        access::authorize_workspace(workspace, identity, &database, services.opa, services.roles)
            .map_err(|e| {
            if e == access::Error::Unavailable {
                Error::Unavailable
            } else {
                Error::Forbidden
            }
        })?;
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    if c.batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?
        != Transaction::InTransaction
    {
        return Err(Error::Unavailable);
    }
    one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",&[Some(binding.id()),Some(&tenant),Some(binding.path())])?.ok_or(Error::Forbidden)?;
    one(&mut c,"SELECT jsonb_build_object('slug',slug) FROM worker_profiles WHERE slug='marketer' AND (tenant_id=$1 OR (tenant_id IS NULL AND is_builtin)) FOR SHARE",&[Some(&tenant)])?.ok_or(Error::Forbidden)?;
    let state = json::encode(&initial(now));
    let time = now.isoformat();
    let created=one(&mut c,"WITH added AS (INSERT INTO perpetual_loops(id,tenant_id,user_id,persona_slug,workspace_id,status,state,iteration_interval_seconds,max_iterations_per_day,daily_cost_ceiling_cents,created_at,updated_at,iterations_today_reset_at,cost_today_reset_at) VALUES($1,$2,$3,'marketer',$4,'running',$5::jsonb,$6::int,$7::int,$8::int,$9::timestamptz,$9::timestamptz,$9::timestamptz,$9::timestamptz) ON CONFLICT(id) DO NOTHING RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(ID),Some(&tenant),Some(&actor),Some(workspace),Some(&state),Some(&options.interval.to_string()),Some(&options.max_daily.to_string()),Some(&options.cost_ceiling.to_string()),Some(&time)])?.is_some();
    let current=one(&mut c,"SELECT jsonb_build_object('tenant',tenant_id,'workspace',workspace_id,'persona',persona_slug) FROM perpetual_loops WHERE id=$1 FOR UPDATE",&[Some(ID)])?.ok_or(Error::Unavailable)?;
    if text(&current, "tenant")? != Some(tenant.as_str())
        || text(&current, "workspace")? != Some(workspace)
        || text(&current, "persona")? != Some("marketer")
    {
        return Err(Error::Conflict);
    }
    if created {
        let data = json::encode(&Value::Object(Object::from([
            ("loop_id".into(), Value::String(ID.into())),
            ("interval".into(), Value::from(u64::from(options.interval))),
            (
                "max_daily".into(),
                Value::from(u64::from(options.max_daily)),
            ),
            (
                "cost_ceiling_cents".into(),
                Value::from(u64::from(options.cost_ceiling)),
            ),
        ])));
        let audit = format!(
            "marketing-loop-created:{}",
            crate::ids::Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated()
        );
        one(&mut c,"WITH added AS (INSERT INTO autonomous_decisions(id,tenant_id,user_id,source,decision_type,description,decision_data,outcome,created_at) VALUES($5,$1,$2,'marketing_loop','loop_created','Marketing strategist loop created',$3::jsonb,'success',$4::timestamptz) RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(&tenant),Some(&actor),Some(&data),Some(&time),Some(&audit)])?.ok_or(Error::Unavailable)?;
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(created)
}
