//! Cluster reconciliation sequencing. Transport implementations must enforce
//! configured credentials, namespace authorization, and bounded request deadlines.
use super::{Config, Driver, Job, Runtime, resource_name};
use crate::json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterError {
    NotFound,
    Forbidden,
    Conflict,
    Unavailable,
    OutcomeUnknown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconcileError {
    Inactive,
    Cluster(ClusterError),
}
impl From<ClusterError> for ReconcileError {
    fn from(value: ClusterError) -> Self {
        Self::Cluster(value)
    }
}
/// No method may retry an uncertain mutation. The resource body contains the
/// trigger credential, so adapters must not log it or include it in errors.
pub trait Cluster {
    fn ready(&self) -> bool;
    fn namespace_exists(&mut self, namespace: &str) -> Result<(), ClusterError>;
    fn cronjob_exists(&mut self, namespace: &str, name: &str) -> Result<(), ClusterError>;
    fn patch(&mut self, namespace: &str, name: &str, body: &Value) -> Result<(), ClusterError>;
    fn create(&mut self, namespace: &str, body: &Value) -> Result<(), ClusterError>;
    fn delete(&mut self, namespace: &str, name: &str) -> Result<(), ClusterError>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Created,
    Updated,
    Deleted,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconciled {
    pub job_id: String,
    pub action: Action,
    pub namespace: String,
    pub resource_name: String,
}
/// Job namespace must come from authorized resolution, never a request override.
/// A returned result means the cluster acknowledged the mutation, not that a
/// scheduler metadata row was committed or that the job has executed.
pub fn reconcile(
    runtime: &Runtime,
    config: &Config,
    job: Job<'_>,
    cluster: &mut impl Cluster,
) -> Result<Reconciled, ReconcileError> {
    if runtime.active(true, cluster.ready()) != Ok(Driver::Knative) {
        return Err(ReconcileError::Inactive);
    }
    cluster.namespace_exists(job.namespace)?;
    let name = resource_name(job.id);
    let job_id = job.id.to_owned();
    let namespace = job.namespace.to_owned();
    let body = config.resource(job);
    let existing = match cluster.cronjob_exists(&namespace, &name) {
        Ok(()) => cluster.patch(&namespace, &name, &body),
        Err(error) => Err(error),
    };
    let action = match existing {
        Ok(()) => Action::Updated,
        // Includes disappearance between the successful read and patch.
        Err(ClusterError::NotFound) => {
            cluster.create(&namespace, &body)?;
            Action::Created
        }
        Err(error) => return Err(error.into()),
    };
    Ok(Reconciled {
        job_id,
        action,
        namespace,
        resource_name: name,
    })
}
/// Deletion is idempotent for a missing object. The caller must authorize the
/// namespace, including a namespace loaded from persisted scheduler metadata.
pub fn delete(
    runtime: &Runtime,
    job_id: &str,
    namespace: &str,
    cluster: &mut impl Cluster,
) -> Result<bool, ReconcileError> {
    if runtime.active(true, cluster.ready()) != Ok(Driver::Knative) {
        return Ok(false);
    }
    match cluster.delete(namespace, &resource_name(job_id)) {
        Ok(()) | Err(ClusterError::NotFound) => Ok(true),
        Err(error) => Err(error.into()),
    }
}
