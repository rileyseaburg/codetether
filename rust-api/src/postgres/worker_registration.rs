//! Atomic registration for a verified worker. Advertisements never assign
//! workspace ownership; the authoritative worker/tenant keys are server inputs.
use super::{Transaction, usage::Config};
use crate::{
    conversations::worker_sync::WorkerIdentity,
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    OutcomeUnknown,
}
pub struct Registration {
    pub name: String,
    pub capabilities: Vec<String>,
    pub hostname: Option<String>,
    pub models: Vec<Object>,
    pub global_workspace_id: Option<String>,
    pub workspaces: Vec<String>,
    pub agents: Vec<Object>,
}
fn valid(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}
impl Registration {
    fn prepare(&self) -> Result<(String, String), Error> {
        if !valid(&self.name, 512)
            || self.capabilities.len() > 4096
            || self.models.len() > 4096
            || self.workspaces.len() > 4096
            || self.agents.len() > 4096
        {
            return Err(Error::Invalid);
        }
        for value in self
            .hostname
            .iter()
            .chain(self.global_workspace_id.iter())
            .chain(self.workspaces.iter())
        {
            if !valid(value, 4096) {
                return Err(Error::Invalid);
            }
        }
        let mut seen = BTreeSet::new();
        let mut caps = Vec::new();
        let mut add = |value: &str| -> Result<(), Error> {
            let value = value.trim();
            if value.is_empty() {
                return Ok(());
            }
            if !valid(value, 512) {
                return Err(Error::Invalid);
            }
            if seen.insert(value.to_owned()) {
                caps.push(Value::String(value.into()));
            }
            Ok(())
        };
        for capability in &self.capabilities {
            add(capability)?;
        }
        let name = self.name.trim().to_lowercase();
        if name.starts_with("harvester") || name.contains("-harvester-") {
            for cap in [
                "harvester",
                "persistent-workspace",
                "persistent_workspace",
                "git-clone",
                "repo-cache",
            ] {
                add(cap)?;
            }
        }
        let optional =
            |value: &Option<String>| value.clone().map(Value::String).unwrap_or(Value::Null);
        let worker = json::encode(&Value::Object(Object::from([
            ("name".into(), Value::String(self.name.clone())),
            ("capabilities".into(), Value::Array(caps)),
            ("hostname".into(), optional(&self.hostname)),
            (
                "models".into(),
                Value::Array(self.models.iter().cloned().map(Value::Object).collect()),
            ),
            (
                "global_workspace_id".into(),
                optional(&self.global_workspace_id),
            ),
            (
                "workspaces".into(),
                Value::Array(self.workspaces.iter().cloned().map(Value::String).collect()),
            ),
        ])));
        let mut names = BTreeSet::new();
        let mut agents = Vec::new();
        for source in &self.agents {
            let Some(Value::String(name)) = source.get("name") else {
                return Err(Error::Invalid);
            };
            if !valid(name, 512) || !names.insert(name) {
                return Err(Error::Invalid);
            }
            let mut agent = source.clone();
            match agent.get("id") {
                None | Some(Value::Null) => {
                    agent.insert(
                        "id".into(),
                        Value::String(
                            Uuid::generate()
                                .map_err(|_| Error::Unavailable)?
                                .hyphenated(),
                        ),
                    );
                }
                Some(Value::String(id)) if valid(id, 512) => (),
                _ => return Err(Error::Invalid),
            }
            for key in ["description", "mode", "model", "system_prompt"] {
                if !matches!(agent.get(key), None | Some(Value::Null | Value::String(_))) {
                    return Err(Error::Invalid);
                }
            }
            for key in ["native", "hidden"] {
                if !matches!(agent.get(key), None | Some(Value::Null | Value::Bool(_))) {
                    return Err(Error::Invalid);
                }
            }
            for key in ["temperature", "top_p", "max_steps"] {
                if !matches!(agent.get(key), None | Some(Value::Null | Value::Number(_))) {
                    return Err(Error::Invalid);
                }
            }
            agents.push(Value::Object(agent));
        }
        let agents = json::encode(&Value::Array(agents));
        if worker.len() + agents.len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        Ok((worker, agents))
    }
}
pub fn register(
    config: &Config,
    identity: &WorkerIdentity,
    registration: &Registration,
    now: &Timestamp,
) -> Result<Object, Error> {
    if !valid(&identity.id, 512) || !valid(&identity.tenant, 512) {
        return Err(Error::Forbidden);
    }
    let (worker, agents) = registration.prepare()?;
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    let begun = connection
        .query("BEGIN", &[])
        .map_err(|_| Error::Unavailable)?;
    if begun.command != "BEGIN" || begun.transaction != Transaction::InTransaction {
        return Err(Error::Unavailable);
    }
    let now = now.isoformat();
    let row = connection
        .query(
            include_str!("../../sql/register_worker.sql"),
            &[
                Some(&identity.id),
                Some(&identity.tenant),
                Some(&worker),
                Some(&now),
            ],
        )
        .map_err(|_| Error::Unavailable)?;
    if row.transaction != Transaction::InTransaction
        || row.columns.len() != 1
        || !row.command.starts_with("SELECT ")
    {
        return Err(Error::Unavailable);
    }
    if row.rows.is_empty() {
        return Err(Error::Forbidden);
    }
    let [record] = row.rows.as_slice() else {
        return Err(Error::Unavailable);
    };
    let [Some(record)] = record.as_slice() else {
        return Err(Error::Unavailable);
    };
    let Value::Object(record) = json::parse(record).map_err(|_| Error::Unavailable)? else {
        return Err(Error::Unavailable);
    };
    if record.get("worker_id") != Some(&Value::String(identity.id.clone())) {
        return Err(Error::Unavailable);
    }
    let saved = connection
        .query(
            include_str!("../../sql/register_worker_agents.sql"),
            &[
                Some(&identity.id),
                Some(&identity.tenant),
                Some(&agents),
                Some(&now),
            ],
        )
        .map_err(|_| Error::Unavailable)?;
    if saved.transaction != Transaction::InTransaction
        || saved.columns.len() != 1
        || !saved.command.starts_with("INSERT ")
    {
        return Err(Error::Unavailable);
    }
    if saved.rows.len() != registration.agents.len() {
        return Err(Error::Forbidden);
    }
    let committed = connection
        .query("COMMIT", &[])
        .map_err(|_| Error::OutcomeUnknown)?;
    if committed.command != "COMMIT" || committed.transaction != Transaction::Idle {
        return Err(Error::OutcomeUnknown);
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capability_normalization_preserves_worker_roles() {
        let capabilities = |name: &str, caps: &[&str]| {
            let r = Registration {
                name: name.into(),
                capabilities: caps.iter().map(|c| (*c).into()).collect(),
                hostname: None,
                models: vec![],
                global_workspace_id: None,
                workspaces: vec![],
                agents: vec![],
            };
            let (worker, _) = r.prepare().unwrap();
            let Value::Object(mut worker) = json::parse(&worker).unwrap() else {
                panic!()
            };
            worker.remove("capabilities").unwrap()
        };
        assert_eq!(
            capabilities(
                "harvester-a2a-server-harvester-0",
                &["ralph", "a2a", "ralph"]
            ),
            Value::Array(
                [
                    "ralph",
                    "a2a",
                    "harvester",
                    "persistent-workspace",
                    "persistent_workspace",
                    "git-clone",
                    "repo-cache"
                ]
                .into_iter()
                .map(|s| Value::String(s.into()))
                .collect()
            )
        );
        assert_eq!(
            capabilities("knative-worker", &["ralph", "knative"]),
            Value::Array(vec![
                Value::String("ralph".into()),
                Value::String("knative".into())
            ])
        );
    }
}
