//! Durable launch intent under the legacy global finite-Job admission lock.
//! A committed new intent permits one POST. Existing intents permit reads only.
//! Keep this handle alive through capacity observation, prepare and delivery.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::json::{self, Object, Value};
use std::net::SocketAddr;

pub struct Scope<'a> {
    pub tenant: &'a str,
    pub task: &'a str,
    pub workspace: &'a str,
    pub gateway: SocketAddr,
    pub namespace: &'a str,
    pub name: &'a str,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Capacity {
    Ready,
    Busy,
    RetentionFull,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    New,
    Existing,
    Busy,
    RetentionFull,
}
pub struct Journal {
    connection: Session,
    tenant: String,
    task: String,
    workspace: String,
    gateway: String,
    namespace: String,
    name: String,
    uncertain: bool,
}
fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.as_bytes()[s.len() - 1].is_ascii_alphanumeric()
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(Error::Invalid),
    }
}
fn opaque(s: &str) -> bool {
    !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control)
}
impl Journal {
    pub fn open(
        config: &Config,
        scope: &Scope<'_>,
        mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        if !opaque(scope.tenant)
            || !opaque(scope.task)
            || !opaque(scope.workspace)
            || !scope.gateway.ip().is_loopback()
            || scope.gateway.port() == 0
            || !label(scope.namespace)
            || !label(scope.name)
            || !scope.name.starts_with("ct-task-")
        {
            return Err(Error::Invalid);
        }
        let connection = config.connect().map_err(|_| Error::Unavailable)?;
        let mut journal = Self {
            connection,
            tenant: scope.tenant.into(),
            task: scope.task.into(),
            workspace: scope.workspace.into(),
            gateway: scope.gateway.to_string(),
            namespace: scope.namespace.into(),
            name: scope.name.into(),
            uncertain: false,
        };
        journal.transaction(false,|j|{
            let task=j.task()?;authorize(&task)?;
            let locked=one(&mut j.connection,"SELECT jsonb_build_object('locked',pg_try_advisory_lock(hashtextextended('codetether-task-job-launch',0)))",&[])?.ok_or(Error::Unavailable)?;
            if locked.get("locked")!=Some(&Value::Bool(true)){return Err(Error::Conflict);}
            authorize(&task)?;
            Ok(())
        })?;
        Ok(journal)
    }
    fn transaction<T>(
        &mut self,
        commit: bool,
        action: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if self.uncertain {
            return Err(Error::OutcomeUnknown);
        }
        command(&mut self.connection, "BEGIN", Transaction::InTransaction)?;
        match action(self) {
            Ok(value) => {
                if command(
                    &mut self.connection,
                    if commit { "COMMIT" } else { "ROLLBACK" },
                    Transaction::Idle,
                )
                .is_err()
                {
                    self.uncertain = true;
                    return Err(if commit {
                        Error::OutcomeUnknown
                    } else {
                        Error::Unavailable
                    });
                }
                Ok(value)
            }
            Err(error) => {
                if command(&mut self.connection, "ROLLBACK", Transaction::Idle).is_err() {
                    self.uncertain = true;
                }
                Err(error)
            }
        }
    }
    fn task(&mut self) -> Result<Object, Error> {
        let task = one(
            &mut self.connection,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            &[Some(&self.task), Some(&self.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        if one(&mut self.connection,
            "SELECT jsonb_build_object('owned',true) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(&self.workspace),Some(&self.tenant)])?.is_none() { return Err(Error::Forbidden); }
        let meta = object(&task, "metadata")?;
        if text(&task, "workspace_id")? != Some(&self.workspace)
            || meta.get("job_execution") != Some(&Value::Bool(true))
            || text(meta, "job_name")? != Some(&self.name)
            || text(meta, "job_workspace_id")? != Some(&self.workspace)
            || text(meta, "target_agent_name")? != Some(&self.name)
        {
            return Err(Error::Conflict);
        }
        Ok(task)
    }
    fn row(&mut self) -> Result<Option<Object>, Error> {
        let row = one(
            &mut self.connection,
            "SELECT to_jsonb(j) FROM task_job_launches j WHERE tenant_id=$1 AND task_id=$2 FOR UPDATE",
            &[Some(&self.tenant), Some(&self.task)],
        )?;
        if let Some(row) = &row {
            for (key, value) in [
                ("gateway", &self.gateway),
                ("namespace", &self.namespace),
                ("job_name", &self.name),
                ("workspace_id", &self.workspace),
            ] {
                if text(row, key)? != Some(value.as_str()) {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(row)
    }
    pub fn read(
        &mut self,
        mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    ) -> Result<Option<Object>, Error> {
        self.transaction(false, |j| {
            let task = j.task()?;
            authorize(&task)?;
            let row = j.row()?;
            authorize(&task)?;
            Ok(row)
        })
    }
    fn manifest(&self, manifest: &Object, task: &Object) -> Result<(), Error> {
        if text(manifest, "apiVersion")? != Some("batch/v1")
            || text(manifest, "kind")? != Some("Job")
        {
            return Err(Error::Invalid);
        }
        let meta = object(manifest, "metadata")?;
        let annotations = object(meta, "annotations")?;
        if text(meta, "name")? != Some(&self.name)
            || meta
                .get("namespace")
                .is_some_and(|v| v != &Value::String(self.namespace.clone()))
            || text(annotations, "codetether.io/task-id")? != Some(&self.task)
            || text(annotations, "codetether.io/workspace-id")? != Some(&self.workspace)
            || text(object(meta, "labels")?, "codetether.io/task-job")? != Some("true")
            || meta.contains_key("uid")
            || meta.contains_key("resourceVersion")
            || meta.contains_key("generateName")
        {
            return Err(Error::Conflict);
        }
        let task_meta = object(task, "metadata")?;
        let readonly = match task_meta.get("job_readonly") {
            Some(Value::Bool(v)) => *v,
            _ => return Err(Error::Invalid),
        };
        if text(object(meta, "labels")?, "codetether.io/job-class")?
            != Some(if readonly { "readonly" } else { "coding" })
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
    // The global admission lock is held throughout this scan. Return only an
    // aggregate decision; do not disclose other tenants' saved manifests.
    fn capacity(
        &mut self,
        observed: &[Object],
        limits: &crate::task_jobs::Limits,
        task: &Object,
    ) -> Result<Capacity, Error> {
        let j = self;
        let readonly = match object(task, "metadata")?.get("job_readonly") {
            Some(Value::Bool(v)) => *v,
            _ => return Err(Error::Invalid),
        };
        if observed.len() > 10000 {
            return Err(Error::Unavailable);
        }
        let mut by_name = std::collections::BTreeMap::new();
        for job in observed {
            let metadata = object(job, "metadata")?;
            let name = text(metadata, "name")?.ok_or(Error::Invalid)?;
            if text(metadata, "namespace")? != Some(&j.namespace)
                || by_name.insert(name, job).is_some()
            {
                return Err(Error::Conflict);
            }
        }
        let pending = rows(
            &mut j.connection,
            "SELECT jsonb_build_object('name',job_name,'task',task_id,'workspace',workspace_id,'manifest',manifest) FROM task_job_launches WHERE gateway=$1 AND namespace=$2 AND state='posting' ORDER BY tenant_id,task_id LIMIT 10001",
            &[Some(&j.gateway), Some(&j.namespace)],
        )?;
        if pending.len() > 10000 {
            return Err(Error::Unavailable);
        }
        let mut jobs = observed.to_vec();
        for reservation in pending {
            let manifest = object(&reservation, "manifest")?;
            let metadata = object(manifest, "metadata")?;
            let annotations = object(metadata, "annotations")?;
            let name = text(&reservation, "name")?.ok_or(Error::Invalid)?;
            if text(metadata, "name")? != Some(name)
                || text(annotations, "codetether.io/task-id")? != text(&reservation, "task")?
                || text(annotations, "codetether.io/workspace-id")?
                    != text(&reservation, "workspace")?
            {
                return Err(Error::Conflict);
            }
            if let Some(actual) = by_name.get(name) {
                if !crate::task_jobs::kubernetes::includes(
                    &Value::Object((*actual).clone()),
                    &Value::Object(manifest.clone()),
                ) {
                    return Err(Error::Conflict);
                }
                continue;
            }
            // An absent uncertain launch is live for admission purposes,
            // regardless of any status field in a saved template.
            let mut reserved = manifest.clone();
            reserved.remove("status");
            jobs.push(reserved);
            if jobs.len() > 10000 {
                return Err(Error::Unavailable);
            }
        }
        let capacity = match crate::task_jobs::admit(&jobs, readonly, &j.workspace, limits) {
            Ok(crate::task_jobs::Admission::Ready) => Capacity::Ready,
            Ok(crate::task_jobs::Admission::Wait) => Capacity::Busy,
            Err(crate::task_jobs::Error::Capacity) => Capacity::RetentionFull,
            Err(_) => return Err(Error::Conflict),
        };
        Ok(capacity)
    }
    /// Only New permits a POST, after its commit is confirmed. Existing
    /// requires read-only reconciliation. Supply a complete, current list from
    /// this gateway/namespace; keep the handle alive through submission.
    pub fn admit(
        &mut self,
        manifest: &Object,
        observed: &[Object],
        limits: &crate::task_jobs::Limits,
        mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    ) -> Result<Admission, Error> {
        let encoded = json::encode(&Value::Object(manifest.clone()));
        if encoded.len() > 1_000_000 {
            return Err(Error::Invalid);
        }
        self.transaction(true,|j|{
            super::tenant_stop::admit(&mut j.connection, &j.tenant)?;
            let task=j.task()?;authorize(&task)?;j.manifest(manifest,&task)?;
            if let Some(row)=j.row()?{
                if row.get("manifest")!=Some(&Value::Object(manifest.clone())){return Err(Error::Conflict);}
                authorize(&task)?;return Ok(Admission::Existing);
            }
            if !matches!(text(&task,"status")?,Some("pending"|"queued"|"assigned"|"running"|"working"|"in_progress")){return Err(Error::Conflict);}
            match j.capacity(observed,limits,&task)? {
                Capacity::Ready => (),
                Capacity::Busy => { authorize(&task)?;return Ok(Admission::Busy); }
                Capacity::RetentionFull => { authorize(&task)?;return Ok(Admission::RetentionFull); }
            }
            j.connection.query("INSERT INTO task_job_launches(tenant_id,task_id,gateway,namespace,job_name,workspace_id,manifest,state) VALUES($1,$2,$3,$4,$5,$6,$7::jsonb,'posting')",
                &[Some(&j.tenant),Some(&j.task),Some(&j.gateway),Some(&j.namespace),Some(&j.name),Some(&j.workspace),Some(&encoded)]).map_err(|_|Error::Unavailable)?;
            authorize(&task)?;Ok(Admission::New)
        })
    }
    /// Store only an observed, matching Job. UID and source checkpoint commit
    /// atomically; later resource versions of the same UID are harmless replays.
    pub fn confirm(
        &mut self,
        observed: &Object,
        mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let meta = object(observed, "metadata")?;
        let uid = text(meta, "uid")?
            .filter(|s| opaque(s))
            .ok_or(Error::Invalid)?;
        let version = text(meta, "resourceVersion")?
            .filter(|s| opaque(s))
            .ok_or(Error::Invalid)?;
        if text(meta, "namespace")? != Some(&self.namespace) {
            return Err(Error::Conflict);
        }
        self.transaction(true,|j|{
            let task=j.task()?;authorize(&task)?;
            let row=j.row()?.ok_or(Error::Conflict)?;
            let expected=object(&row,"manifest")?;
            if !crate::task_jobs::kubernetes::includes(&Value::Object(observed.clone()),&Value::Object(expected.clone())){return Err(Error::Conflict);}
            let created=text(&row,"state")?==Some("created");
            if created&&text(&row,"job_uid")?!=Some(uid){return Err(Error::Conflict);}
            if text(object(&task,"metadata")?,"job_uid")?.is_some_and(|old|old!=uid){return Err(Error::Conflict);}
            if !created{
                j.connection.query("UPDATE task_job_launches SET state='created',job_uid=$3,observed_resource_version=$4,updated_at=NOW() WHERE tenant_id=$1 AND task_id=$2",
                    &[Some(&j.tenant),Some(&j.task),Some(uid),Some(version)]).map_err(|_|Error::Unavailable)?;
            }
            let updated=one(&mut j.connection,"WITH updated AS (UPDATE tasks SET metadata=metadata || jsonb_build_object('job_uid',$3::text,'job_created',true),updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND (metadata->>'job_uid' IS DISTINCT FROM $3 OR metadata->>'job_created' IS DISTINCT FROM 'true') RETURNING *) SELECT to_jsonb(updated) FROM updated",
                &[Some(&j.task),Some(&j.tenant),Some(uid)])?;
            authorize(updated.as_ref().unwrap_or(&task))?;
            Ok(!created)
        })
    }
}

impl Journal {
    fn confirmed_job(&mut self, task: &Object, job: &Object) -> Result<(), Error> {
        let row = self.row()?.ok_or(Error::Conflict)?;
        let meta = object(job, "metadata")?;
        let uid = text(meta, "uid")?
            .filter(|s| opaque(s))
            .ok_or(Error::Invalid)?;
        if text(meta, "namespace")? != Some(&self.namespace)
            || text(&row, "state")? != Some("created")
            || text(&row, "job_uid")? != Some(uid)
            || text(object(task, "metadata")?, "job_uid")? != Some(uid)
            || !crate::task_jobs::kubernetes::includes(
                &Value::Object(job.clone()),
                &Value::Object(object(&row, "manifest")?.clone()),
            )
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
    /// Persist evidence, any controller failure, and run termination atomically.
    /// The caller supplies a complete ownership-checked Pod snapshot. Remote
    /// audit errors abort; they can never grant cleanup eligibility.
    pub fn record_terminal(
        &mut self,
        job: &Object,
        pods: &[Object],
        remote_audit: impl FnMut(&Object) -> Result<bool, crate::task_jobs::Error>,
        mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    ) -> Result<Option<crate::task_jobs::terminal::Observation>, Error> {
        self.transaction(true, |j| {
            let task = j.task()?;
            authorize(&task)?;
            j.confirmed_job(&task, job)?;
            let observation = crate::task_jobs::terminal::observe(&task, job, pods, remote_audit).map_err(|_| Error::Unavailable)?;
            let Some(observation) = observation else { authorize(&task)?; return Ok(None) };
            let rv = text(object(job, "metadata")?, "resourceVersion")?.filter(|s| opaque(s)).ok_or(Error::Invalid)?;
            let mut metadata = Object::from([
                ("job_terminal_observed".into(), Value::Bool(true)),
                ("job_terminal_evidence".into(), Value::Array(observation.evidence.clone())),
                ("job_pods_absent".into(), Value::Bool(observation.pods_absent)),
                ("job_cleanup_eligible".into(), Value::Bool(observation.cleanup)),
                ("job_terminal_resource_version".into(), Value::String(rv.into())),
            ]);
            if observation.failure.is_some() { metadata.insert("job_controller_failed".into(), Value::Bool(true)); }
            let metadata = json::encode(&Value::Object(metadata));
            if metadata.len() > 900_000 { return Err(Error::Invalid) }
            let updated = one(&mut j.connection,
                "WITH updated AS (UPDATE tasks SET metadata=metadata || $3::jsonb, status=CASE WHEN $4::text IS NULL THEN status ELSE 'failed' END, error=CASE WHEN $4::text IS NULL THEN error ELSE $4 END, completed_at=CASE WHEN $4::text IS NULL THEN completed_at ELSE NOW() END,updated_at=NOW() WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(updated) FROM updated",
                &[Some(&j.task),Some(&j.tenant),Some(&metadata),observation.failure.as_deref()])?.ok_or(Error::Conflict)?;
            if observation.failure.is_some() {
                j.connection.query("UPDATE task_runs SET status='failed',completed_at=NOW(),lease_expires_at=NOW() WHERE task_id=$1 AND tenant_id=$2 AND status IN ('queued','running')", &[Some(&j.task),Some(&j.tenant)]).map_err(|_|Error::Unavailable)?;
            }
            authorize(&updated)?;
            Ok(Some(observation))
        })
    }
    /// Record a successful TTL patch only after a committed eligible observation.
    pub fn confirm_cleanup(
        &mut self,
        job: &Object,
        ttl: u32,
        mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.transaction(true, |j| {
            let task = j.task()?;
            authorize(&task)?;
            j.confirmed_job(&task, job)?;
            let metadata = object(&task, "metadata")?;
            if metadata.get("job_cleanup_eligible") != Some(&Value::Bool(true))
                || !matches!(text(&task,"status")?,Some("completed"|"failed"|"cancelled"))
                || object(job,"spec")?.get("ttlSecondsAfterFinished") != Some(&Value::from(u64::from(ttl))) {
                return Err(Error::Conflict)
            }
            let updated = one(&mut j.connection,
                "WITH updated AS (UPDATE tasks SET metadata=metadata || jsonb_build_object('job_cleanup_scheduled',true),updated_at=NOW() WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(updated) FROM updated",
                &[Some(&j.task),Some(&j.tenant)])?.ok_or(Error::Conflict)?;
            authorize(&updated)?;
            Ok(())
        })
    }
}

impl Journal {
    /// Adopt a gateway-observed legacy Job without issuing a creation request.
    /// The receipt and task checkpoint commit together; adoption never grants
    /// permission to POST, even if this Job subsequently disappears.
    pub fn adopt(
        &mut self,
        observed: &Object,
        mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let meta = object(observed, "metadata")?;
        let uid = text(meta, "uid")?
            .filter(|s| opaque(s))
            .ok_or(Error::Invalid)?;
        let version = text(meta, "resourceVersion")?
            .filter(|s| opaque(s))
            .ok_or(Error::Invalid)?;
        if text(meta, "namespace")? != Some(&self.namespace) {
            return Err(Error::Conflict);
        }
        let mut metadata = meta.clone();
        for key in [
            "uid",
            "resourceVersion",
            "managedFields",
            "creationTimestamp",
            "deletionTimestamp",
            "deletionGracePeriodSeconds",
            "generation",
            "selfLink",
        ] {
            metadata.remove(key);
        }
        let mut spec = object(observed, "spec")?.clone();
        spec.remove("ttlSecondsAfterFinished");
        let manifest = Object::from([
            (
                "apiVersion".into(),
                observed.get("apiVersion").cloned().ok_or(Error::Invalid)?,
            ),
            (
                "kind".into(),
                observed.get("kind").cloned().ok_or(Error::Invalid)?,
            ),
            ("metadata".into(), Value::Object(metadata)),
            ("spec".into(), Value::Object(spec)),
        ]);
        let encoded = json::encode(&Value::Object(manifest.clone()));
        if encoded.len() > 1_000_000 {
            return Err(Error::Invalid);
        }
        self.transaction(true,|j|{
            let task=j.task()?;authorize(&task)?;j.manifest(&manifest,&task)?;
            if j.row()?.is_some()||text(object(&task,"metadata")?,"job_uid")?.is_some_and(|old|old!=uid){return Err(Error::Conflict)}
            j.connection.query("INSERT INTO task_job_launches(tenant_id,task_id,gateway,namespace,job_name,workspace_id,manifest,state,job_uid,observed_resource_version) VALUES($1,$2,$3,$4,$5,$6,$7::jsonb,'created',$8,$9)",
                &[Some(&j.tenant),Some(&j.task),Some(&j.gateway),Some(&j.namespace),Some(&j.name),Some(&j.workspace),Some(&encoded),Some(uid),Some(version)]).map_err(|_|Error::Unavailable)?;
            let updated=one(&mut j.connection,"WITH updated AS (UPDATE tasks SET metadata=metadata || jsonb_build_object('job_uid',$3::text,'job_created',true,'job_legacy_adopted',true),updated_at=NOW() WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(updated) FROM updated",
                &[Some(&j.task),Some(&j.tenant),Some(uid)])?.ok_or(Error::Conflict)?;
            authorize(&updated)?;Ok(())
        })
    }
    /// A fresh scoped 404 may settle a terminal task, except while an earlier
    /// POST has an unresolved outcome. Active tasks are never marked cleaned.
    pub fn record_absent(
        &mut self,
        mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        self.transaction(true,|j|{
            let task=j.task()?;authorize(&task)?;
            let row=j.row()?;
            if !matches!(text(&task,"status")?,Some("completed"|"failed"|"cancelled"))
                || row.as_ref().is_some_and(|r|text(r,"state")!=Ok(Some("created"))) {
                authorize(&task)?;return Ok(false)
            }
            let updated=one(&mut j.connection,"WITH updated AS (UPDATE tasks SET metadata=metadata || jsonb_build_object('job_cleanup_scheduled',true,'job_absent_at_reconcile',true),updated_at=NOW() WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(updated) FROM updated",
                &[Some(&j.task),Some(&j.tenant)])?.ok_or(Error::Conflict)?;
            authorize(&updated)?;Ok(true)
        })
    }
}

impl Journal {
    /// Reject a proved obsolete binding only before a launch intent exists.
    /// Once submission is possible, reconciliation must preserve uncertainty.
    pub fn reject_launch(
        &mut self,
        reason: crate::forgejo::job_environment::Rejection,
        mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.transaction(true,|j|{
            let task=j.task()?;authorize(&task)?;
            if j.row()?.is_some()||!matches!(text(&task,"status")?,Some("pending"|"queued"|"assigned"|"running"|"working"|"in_progress")){return Err(Error::Conflict)}
            let updated=one(&mut j.connection,"WITH updated AS (UPDATE tasks SET status='failed',error=$3,completed_at=NOW(),updated_at=NOW(),metadata=metadata || jsonb_build_object('job_controller_failed',true,'job_wait_reason',$3::text) WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(updated) FROM updated",
                &[Some(&j.task),Some(&j.tenant),Some(reason.code())])?.ok_or(Error::Conflict)?;
            j.connection.query("UPDATE task_runs SET status='failed',completed_at=NOW(),lease_expires_at=NOW() WHERE task_id=$1 AND tenant_id=$2 AND status IN ('queued','running')",&[Some(&j.task),Some(&j.tenant)]).map_err(|_|Error::Unavailable)?;
            authorize(&updated)?;Ok(())
        })
    }
}
