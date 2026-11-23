//! Pin the first valid incident plan before any outbound write. Subsequent
//! attempts reuse its action and rendered content, even if search has changed.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    usage::Config,
};
use crate::{
    github::{
        incident::{Action, Incident, Plan},
        issue_create::Issue,
    },
    json::{self, Object, Value},
    timestamp::Timestamp,
};
fn encode(plan: &Plan) -> Value {
    let (action, number) = match plan.action {
        Action::Draft => ("draft", Value::Null),
        Action::Create => ("create", Value::Null),
        Action::Comment { number } => ("comment", Value::from(number)),
    };
    Value::Object(
        [
            ("action".into(), Value::String(action.into())),
            ("number".into(), number),
            ("title".into(), Value::String(plan.title.clone())),
            ("body".into(), Value::String(plan.body.clone())),
            (
                "labels".into(),
                Value::Array(plan.labels.iter().cloned().map(Value::String).collect()),
            ),
            (
                "existing_issue_url".into(),
                plan.existing_issue_url
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            ),
        ]
        .into(),
    )
}
fn decode(value: &Value, repo: &str) -> Result<Plan, Error> {
    let Value::Object(o) = value else {
        return Err(Error::Invalid);
    };
    let field = |key| text(o, key)?.map(str::to_owned).ok_or(Error::Invalid);
    let action = match (text(o, "action")?, o.get("number")) {
        (Some("draft"), Some(Value::Null)) => Action::Draft,
        (Some("create"), Some(Value::Null)) => Action::Create,
        (Some("comment"), Some(Value::Number(n))) => Action::Comment {
            number: n
                .as_str()
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0 && *n <= i64::MAX as u64)
                .ok_or(Error::Invalid)?,
        },
        _ => return Err(Error::Invalid),
    };
    let labels = match o.get("labels") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| match v {
                Value::String(s) => Ok(s.clone()),
                _ => Err(Error::Invalid),
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(Error::Invalid),
    };
    let plan = Plan {
        action,
        title: field("title")?,
        body: field("body")?,
        labels,
        existing_issue_url: text(o, "existing_issue_url")?.map(str::to_owned),
    };
    Issue {
        title: &plan.title,
        body: &plan.body,
        labels: &plan.labels,
    }
    .payload()
    .map_err(|_| Error::Invalid)?;
    if let Some(url) = &plan.existing_issue_url {
        let prefix = format!("https://github.com/{repo}/issues/");
        let n = url
            .strip_prefix(&prefix)
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Invalid)?;
        if *url != format!("{prefix}{n}") {
            return Err(Error::Invalid);
        }
    }
    if let Action::Comment { number } = plan.action
        && (plan.body.len() > 60_000
            || plan.existing_issue_url.as_deref()
                != Some(&format!("https://github.com/{repo}/issues/{number}")))
    {
        return Err(Error::Invalid);
    }
    Ok(plan)
}
/// With no snapshot, read the pinned plan (or None). With a snapshot, select
/// the first valid plan atomically. Snapshots must come from authenticated
/// GitHub reads, not caller-supplied HTTP content. An existing plan always wins.
pub fn resolve(
    config: &Config,
    binding: &Binding<'_>,
    report_id: &str,
    snapshot: Option<&Object>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Plan>, Error> {
    if report_id.len() != 32 || !report_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let row=one(&mut c,"SELECT to_jsonb(r) FROM github_incident_reports r WHERE tenant_id=$1 AND report_id=$2 FOR UPDATE",&[Some(binding.tenant),Some(report_id)])?.ok_or(Error::Forbidden)?;
    if text(&row, "repository")? != Some(binding.repository)
        || row.get("installation_id") != Some(&Value::from(binding.installation))
        || text(&row, "workspace_id")? != Some(binding.workspace)
        || text(&row, "worker")? != Some(binding.worker)
        || text(&row, "model")? != Some(binding.model)
    {
        return Err(Error::Forbidden);
    }
    let result = match row.get("plan") {
        Some(Value::Null) => match snapshot {
            None => None,
            Some(snapshot) => {
                if json::encode(&Value::Object(snapshot.clone())).len() > 2 * 1024 * 1024 {
                    return Err(Error::Invalid);
                }
                if snapshot.get("incomplete_results") != Some(&Value::Bool(false)) {
                    return Err(Error::Invalid);
                }
                let Some(Value::Object(request)) = row.get("request") else {
                    return Err(Error::Invalid);
                };
                let incident = Incident::parse(request).map_err(|_| Error::Invalid)?;
                if incident.repository() != binding.repository
                    || incident.installation() != binding.installation
                {
                    return Err(Error::Forbidden);
                }
                let now = Timestamp::from_value(row.get("reported_at").ok_or(Error::Invalid)?)
                    .map_err(|_| Error::Invalid)?;
                let value = encode(&incident.plan(snapshot, &now).map_err(|_| Error::Invalid)?);
                let plan = decode(&value, binding.repository)?;
                one(&mut c,"WITH updated AS (UPDATE github_incident_reports SET plan=$3::jsonb WHERE tenant_id=$1 AND report_id=$2 RETURNING report_id) SELECT to_jsonb(updated) FROM updated",&[Some(binding.tenant),Some(report_id),Some(&json::encode(&value))])?.ok_or(Error::Unavailable)?;
                Some(plan)
            }
        },
        Some(value) => Some(decode(value, binding.repository)?),
        None => return Err(Error::Invalid),
    };
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
