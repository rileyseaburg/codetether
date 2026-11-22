use super::{
    Change, Error, Repository,
    codec::{self, Hash},
};
use crate::{
    protocol::models::{OperationalStatus, Task},
    redis::{Client, Reply},
    timestamp::Timestamp,
};

/// Repository using the existing task:{id}, tasks:all and status-set key layout.
/// Native mutations compare the whole hash and update indexes atomically.
pub struct RedisTaskStore {
    client: Client,
}
impl RedisTaskStore {
    /// Bind an explicitly configured Redis client; no memory fallback exists.
    pub fn new(client: Client) -> Self {
        Self { client }
    }
    /// Check connection, authentication and database selection.
    pub fn ping(&self) -> Result<(), Error> {
        self.client.ping().map_err(Error::from)
    }
    fn snapshot(&self, id: &str) -> Result<Hash, Error> {
        codec::hash(
            self.client
                .command(&[b"HGETALL", format!("task:{id}").as_bytes()])?,
        )
    }
    fn commit(&self, id: &str, old: Option<&Hash>, new: Option<&Task>) -> Result<Reply, Error> {
        let old_status = old
            .and_then(|h| h.get("status"))
            .map(String::as_str)
            .unwrap_or("pending");
        let new_status = new.map(|t| t.status.as_str()).unwrap_or(old_status);
        let mut args = vec![
            "EVAL".into(),
            include_str!("commit.lua").into(),
            "4".into(),
            format!("task:{id}"),
            "tasks:all".into(),
            format!("tasks:status:{old_status}"),
            format!("tasks:status:{new_status}"),
            if new.is_some() {
                "save".into()
            } else {
                "delete".into()
            },
            id.into(),
            old.map(|h| h.len().to_string())
                .unwrap_or_else(|| "-1".into()),
        ];
        if let Some(old) = old {
            for (key, value) in old {
                args.extend([key.clone(), value.clone()]);
            }
        }
        if let Some(new) = new {
            let fields = codec::encode(new);
            args.push(fields.len().to_string());
            for (key, value) in fields {
                args.extend([key, value]);
            }
        }
        self.client
            .command(&args.iter().map(|s| s.as_bytes()).collect::<Vec<_>>())
            .map_err(Error::from)
    }
}
impl Repository for RedisTaskStore {
    fn insert(&self, task: &Task) -> Result<Task, Error> {
        let result = self.commit(&task.id, None, Some(task))?;
        if result == Reply::Integer(0) {
            return Err(Error::Conflict);
        }
        // Preserve the create response; subsequent reads normalize the legacy
        // persisted progress default (None is stored as 0.0 by Python as well).
        codec::hash(result)?;
        Ok(task.clone())
    }
    fn get(&self, id: &str) -> Result<Option<Task>, Error> {
        let fields = self.snapshot(id)?;
        if fields.is_empty() {
            Ok(None)
        } else {
            codec::decode(&fields).map(Some)
        }
    }
    fn list(&self, status: Option<OperationalStatus>) -> Result<Vec<Task>, Error> {
        let key = status
            .map(|s| format!("tasks:status:{}", s.as_str()))
            .unwrap_or_else(|| "tasks:all".into());
        let Reply::Array(Some(ids)) = self.client.command(&[b"SMEMBERS", key.as_bytes()])? else {
            return Err(Error::InvalidRecord);
        };
        let mut ids = ids
            .into_iter()
            .map(codec::text)
            .collect::<Result<Vec<_>, _>>()?;
        ids.sort();
        let mut tasks = Vec::new();
        for id in ids {
            if let Some(task) = self.get(&id)?
                && status.is_none_or(|s| task.status == s)
            {
                tasks.push(task);
            }
        }
        Ok(tasks)
    }
    fn change(&self, id: &str, change: &Change, now: &Timestamp) -> Result<Option<Task>, Error> {
        for _ in 0..8 {
            let old = self.snapshot(id)?;
            if old.is_empty() {
                return Ok(None);
            }
            let mut task = codec::decode(&old)?;
            if !change.apply(&mut task, now) {
                if matches!(change, Change::Cancel) {
                    return Err(Error::NotCancelable);
                }
                return Ok(None);
            }
            let result = self.commit(id, Some(&old), Some(&task))?;
            if result == Reply::Integer(0) {
                continue;
            }
            return codec::decode(&codec::hash(result)?).map(Some);
        }
        Err(Error::Conflict)
    }
    fn delete(&self, id: &str) -> Result<bool, Error> {
        for _ in 0..8 {
            let old = self.snapshot(id)?;
            if old.is_empty() {
                return Ok(false);
            }
            codec::decode(&old)?;
            match self.commit(id, Some(&old), None)? {
                Reply::Integer(1) => return Ok(true),
                Reply::Integer(0) => continue,
                _ => return Err(Error::InvalidRecord),
            }
        }
        Err(Error::Conflict)
    }
}
