//! Compose the current dispatcher with durable task reads/cancellation and the
//! existing resource policy. Request authentication and submission are explicit
//! dependencies: this adapter does not invent either a default user or executor.
use super::{
    CancelTaskRequest, GetTaskRequest, SendMessageRequest, Task,
    dispatch::{Error, Sent, Services},
};
use crate::{
    http::Request,
    protocol::rpc::tasks::{AccessError, TaskAccess},
    tasks::{self, Repository, TaskService},
    timestamp::Timestamp,
};
pub type RequestAuthorization<'a> =
    dyn FnMut(&Request, &str, Option<&str>) -> Result<(), Error> + 'a;
pub type Submission<'a> = dyn FnMut(&SendMessageRequest) -> Result<Sent, Error> + 'a;
pub struct StoredServices<'a, R: Repository, A: TaskAccess> {
    pub tasks: &'a TaskService<R>,
    pub access: &'a A,
    pub now: &'a Timestamp,
    pub authorize_request: &'a mut RequestAuthorization<'a>,
    pub submit: &'a mut Submission<'a>,
}
impl<R: Repository, A: TaskAccess> Services for StoredServices<'_, R, A> {
    fn list(
        &mut self,
        request: &super::ListTasksRequest,
    ) -> Result<super::ListTasksResponse, Error> {
        let records = self.tasks.list(None).map_err(storage_error)?;
        let mut tasks = Vec::new();
        for record in records {
            match self.access.check("tasks:read", &record.id) {
                Ok(()) => tasks.push(Task::try_from(&record).map_err(|_| Error::InvalidResponse)?),
                Err(AccessError::Forbidden) => continue,
                Err(error) => return Err(access_error(error)),
            }
        }
        super::list_page::page(tasks, request)
    }
    fn authorize(
        &mut self,
        request: &Request,
        method: &str,
        tenant: Option<&str>,
    ) -> Result<(), Error> {
        (self.authorize_request)(request, method, tenant)
    }
    fn send(&mut self, request: &SendMessageRequest) -> Result<Sent, Error> {
        (self.submit)(request)
    }
    fn get(&mut self, request: &GetTaskRequest) -> Result<Task, Error> {
        self.access
            .check("tasks:read", &request.id)
            .map_err(access_error)?;
        let task = self
            .tasks
            .get(&request.id)
            .map_err(storage_error)?
            .ok_or(Error::NotFound)?;
        Task::try_from(&task).map_err(|_| Error::InvalidResponse)
    }
    fn cancel(&mut self, request: &CancelTaskRequest) -> Result<Task, Error> {
        // Cancellation context must not overwrite durable task metadata or
        // participate in resource authorization.
        let id = &request.id;
        self.access.check("tasks:write", id).map_err(access_error)?;
        let task = self
            .tasks
            .cancel(id, self.now)
            .map_err(storage_error)?
            .ok_or(Error::NotFound)?;
        Task::try_from(&task).map_err(|_| Error::InvalidResponse)
    }
}
fn access_error(error: AccessError) -> Error {
    match error {
        AccessError::Unauthenticated => Error::Unauthorized,
        AccessError::Forbidden => Error::Forbidden,
        AccessError::Unavailable => Error::Unavailable,
    }
}
fn storage_error(error: tasks::Error) -> Error {
    match error {
        tasks::Error::NotCancelable => Error::NotCancelable,
        _ => Error::Unavailable,
    }
}
