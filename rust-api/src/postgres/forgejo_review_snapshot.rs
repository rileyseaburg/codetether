//! Atomic immutable snapshots, transferred one bounded chunk at a time.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    forgejo::review_evidence::{self, Chunk},
    json::{self, Object, Value},
};
pub struct Scope<'a> {
    pub tenant: &'a str,
    pub owner: &'a str,
    pub repository: &'a str,
    pub number: u64,
    pub head: &'a str,
}
pub struct Snapshot {
    pub context: Object,
    pub chunks: Vec<Chunk>,
}
fn number(o: &Object, key: &str) -> Result<u64, Error> {
    match o.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Invalid),
        Some(Value::String(s)) => s.parse().map_err(|_| Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
fn validate(scope: &Scope<'_>, snapshot: &Snapshot) -> Result<(), Error> {
    let c = &snapshot.context;
    if scope.number == 0
        || scope.number > i64::MAX as u64
        || scope.tenant.is_empty()
        || scope.owner.is_empty()
        || text(c, "repo")? != Some(scope.repository)
        || number(c, "pr")? != scope.number
        || text(c, "head")? != Some(scope.head)
        || !matches!(scope.head.len(), 40 | 64)
        || !scope.head.bytes().all(|b| b.is_ascii_hexdigit())
        || snapshot.chunks.is_empty()
        || snapshot.chunks.len() > review_evidence::MAX_CHUNKS
        || json::encode(&Value::Object(c.clone())).len() > 1024 * 1024
    {
        return Err(Error::Invalid);
    }
    let mut data = Vec::new();
    for (index, chunk) in snapshot.chunks.iter().enumerate() {
        if chunk.index != index + 1
            || chunk.text.is_empty()
            || chunk.text.len() > review_evidence::CHUNK_BYTES
            || review_evidence::digest(chunk.text.as_bytes()) != chunk.sha256
            || data.len() + chunk.text.len() > review_evidence::MAX_DIFF
        {
            return Err(Error::Invalid);
        }
        data.extend_from_slice(chunk.text.as_bytes());
    }
    if number(c, "complete_diff_bytes")? != data.len() as u64
        || text(c, "complete_diff_sha256")? != Some(review_evidence::digest(&data).as_str())
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
pub(super) fn owner(c: &mut Session, s: &Scope<'_>) -> Result<Object, Error> {
    let t = one(
        c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(s.owner), Some(s.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let Some(Value::Object(m)) = t.get("metadata") else {
        return Err(Error::Invalid);
    };
    if text(m, "source")? != Some("forgejo-review-owner")
        || m.get("review_owner") != Some(&Value::Bool(true))
        || text(m, "repo")? != Some(s.repository)
        || text(m, "pr_head_sha")? != Some(s.head)
        || number(m, "pr_number")? != s.number
    {
        return Err(Error::Forbidden);
    }
    Ok(t)
}
fn chunk_value(c: &Chunk) -> Value {
    Value::Object(Object::from([
        ("index".into(), (c.index as u64).into()),
        ("sha256".into(), Value::String(c.sha256.clone())),
        ("bytes".into(), (c.text.len() as u64).into()),
        ("text".into(), Value::String(c.text.clone())),
    ]))
}
pub(super) fn stored(c: &mut Session, s: &Scope<'_>) -> Result<Option<Snapshot>, Error> {
    let Some(header) = one(
        c,
        "SELECT jsonb_build_object('tenant',tenant_id,'context',context,'count',jsonb_array_length(chunks)) FROM forgejo_review_snapshots WHERE owner_task_id=$1",
        &[Some(s.owner)],
    )?
    else {
        return Ok(None);
    };
    if text(&header, "tenant")? != Some(s.tenant) {
        return Err(Error::Forbidden);
    }
    let Some(Value::Object(context)) = header.get("context") else {
        return Err(Error::Invalid);
    };
    let count = number(&header, "count")?;
    if count == 0 || count > review_evidence::MAX_CHUNKS as u64 {
        return Err(Error::Invalid);
    }
    let mut chunks = Vec::new();
    for index in 0..count {
        let row=one(c,"SELECT chunks->$3::integer FROM forgejo_review_snapshots WHERE owner_task_id=$1 AND tenant_id=$2",&[Some(s.owner),Some(s.tenant),Some(&index.to_string())])?.ok_or(Error::Unavailable)?;
        let content = text(&row, "text")?.ok_or(Error::Invalid)?.to_owned();
        if number(&row, "bytes")? != content.len() as u64 {
            return Err(Error::Invalid);
        }
        chunks.push(Chunk {
            index: number(&row, "index")?
                .try_into()
                .map_err(|_| Error::Invalid)?,
            sha256: text(&row, "sha256")?.ok_or(Error::Invalid)?.into(),
            text: content,
        });
    }
    let snapshot = Snapshot {
        context: context.clone(),
        chunks,
    };
    validate(s, &snapshot)?;
    Ok(Some(snapshot))
}
pub fn load(
    config: &Config,
    scope: &Scope<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Snapshot>, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let task = owner(&mut c, scope)?;
    authorize(&task)?;
    let snapshot = stored(&mut c, scope)?;
    authorize(&task)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(snapshot)
}
/// Returns true only for a newly committed snapshot. Existing content must match
/// exactly; callers refresh CI in owner metadata rather than mutate this input.
pub fn save(
    config: &Config,
    scope: &Scope<'_>,
    snapshot: &Snapshot,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    validate(scope, snapshot)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let task = owner(&mut c, scope)?;
    authorize(&task)?;
    if let Some(old) = stored(&mut c, scope)? {
        if old.context != snapshot.context
            || old.chunks.len() != snapshot.chunks.len()
            || old
                .chunks
                .iter()
                .zip(&snapshot.chunks)
                .any(|(a, b)| a.index != b.index || a.sha256 != b.sha256 || a.text != b.text)
        {
            return Err(Error::Conflict);
        }
        authorize(&task)?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(false);
    }
    if !matches!(
        text(&task, "status")?,
        Some("working" | "pending" | "running")
    ) {
        return Err(Error::Conflict);
    }
    c.query("INSERT INTO forgejo_review_snapshots(owner_task_id,tenant_id,context,chunks) VALUES($1,$2,$3::jsonb,'[]'::jsonb)",&[Some(scope.owner),Some(scope.tenant),Some(&json::encode(&Value::Object(snapshot.context.clone())))]).map_err(|_|Error::Unavailable)?;
    for chunk in &snapshot.chunks {
        c.query("UPDATE forgejo_review_snapshots SET chunks=chunks || jsonb_build_array($3::jsonb) WHERE owner_task_id=$1 AND tenant_id=$2",&[Some(scope.owner),Some(scope.tenant),Some(&json::encode(&chunk_value(chunk)))]).map_err(|_|Error::Unavailable)?;
    }
    authorize(&task)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(true)
}
