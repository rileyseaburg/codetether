//! Idempotent admission of Rudder incident reports. A caller-selected request
//! key identifies a report; the server assigns its stable publication identity
//! and reporting time. Admission alone never searches GitHub or publishes.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    usage::Config,
};
use crate::{
    github::incident::Incident,
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug)]
pub struct Admitted {
    pub report_id: String,
    pub reported_at: Timestamp,
    pub incident: Incident,
}
pub fn admit(
    config: &Config,
    binding: &Binding<'_>,
    request_id: &str,
    request: &Object,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admitted, Error> {
    if [
        binding.tenant,
        binding.workspace,
        binding.worker,
        binding.model,
        request_id,
    ]
    .iter()
    .any(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    let incident = Incident::parse(request).map_err(|_| Error::Invalid)?;
    if incident.repository() != binding.repository
        || incident.installation() != binding.installation
    {
        return Err(Error::Forbidden);
    }
    let value = Value::Object(request.clone());
    let encoded = json::encode(&value);
    if encoded.len() > 256 * 1024 {
        return Err(Error::Invalid);
    }
    let report_id = Uuid::generate().map_err(|_| Error::Unavailable)?.simple();
    let installation = binding.installation.to_string();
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
    one(
        &mut c,
        "WITH inserted AS (INSERT INTO github_incident_reports(tenant_id,installation_id,repository,request_id,workspace_id,worker,model,report_id,request) VALUES($1,$2::bigint,$3,$4,$5,$6,$7,$8,$9::jsonb) ON CONFLICT(tenant_id,installation_id,repository,request_id) DO NOTHING RETURNING report_id) SELECT to_jsonb(inserted) FROM inserted",
        &[
            Some(binding.tenant),
            Some(&installation),
            Some(binding.repository),
            Some(request_id),
            Some(binding.workspace),
            Some(binding.worker),
            Some(binding.model),
            Some(&report_id),
            Some(&encoded),
        ],
    )?;
    let row=one(&mut c,"SELECT to_jsonb(r) FROM github_incident_reports r WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND request_id=$4 FOR SHARE",&[Some(binding.tenant),Some(&installation),Some(binding.repository),Some(request_id)])?.ok_or(Error::Unavailable)?;
    if text(&row, "workspace_id")? != Some(binding.workspace)
        || text(&row, "worker")? != Some(binding.worker)
        || text(&row, "model")? != Some(binding.model)
        || row.get("request") != Some(&value)
    {
        return Err(Error::Conflict);
    }
    let report_id = text(&row, "report_id")?
        .ok_or(Error::Unavailable)?
        .to_owned();
    let reported_at = Timestamp::from_value(row.get("reported_at").ok_or(Error::Unavailable)?)
        .map_err(|_| Error::Unavailable)?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Admitted {
        report_id,
        reported_at,
        incident,
    })
}
