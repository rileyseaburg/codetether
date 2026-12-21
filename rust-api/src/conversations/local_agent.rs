//! Loopback agent resume transport. Endpoint selection must come from the
//! authorized workspace's running-agent registry, never a request-supplied URL.
use super::access::{SessionBinding, WorkspaceBinding};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidEndpoint,
    Forbidden,
    Unavailable,
    InvalidHistory,
    OutcomeUnknown,
    Status(u16),
}
#[derive(Debug, PartialEq)]
pub enum Resumed {
    Initialized,
    Message(Value),
}
mod native;
pub struct LocalAgent {
    pub(crate) prompts: Option<std::sync::Weak<()>>,
    native: bool,
    client: LocalClient,
}
impl LocalAgent {
    pub fn with_native_protocol(mut self) -> Self {
        self.native = true;
        self
    }
    pub fn with_bearer(mut self, token: &str) -> Result<Self, Error> {
        self.client = self
            .client
            .with_bearer(token)
            .map_err(|_| Error::InvalidEndpoint)?;
        Ok(self)
    }
    pub fn details(&self, session: &SessionBinding<'_>) -> Result<Object, Error> {
        if !session.may_read() {
            return Err(Error::Forbidden);
        }
        let row = self.details_at(session.id(), session.workspace().path())?;
        super::session_cache::validate(session.workspace(), &row)
            .map_err(|_| Error::InvalidHistory)?;
        Ok(row)
    }
    fn details_at(&self, id: &str, directory: &str) -> Result<Object, Error> {
        if self.native {
            return self.native_details(id, directory);
        }
        let response = self
            .client
            .get_json(&format!(
                "/session/{}?directory={}",
                component(id),
                component(directory)
            ))
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Status(response.status));
        }
        let Value::Object(row) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::InvalidHistory)?)
                .map_err(|_| Error::InvalidHistory)?
        else {
            return Err(Error::InvalidHistory);
        };
        if row.get("id") != Some(&Value::String(id.into())) {
            return Err(Error::InvalidHistory);
        }
        if let Some(messages) = row.get("messages").filter(|value| **value != Value::Null) {
            let Value::Array(messages) = messages else {
                return Err(Error::InvalidHistory);
            };
            if messages.len() > 4096 {
                return Err(Error::InvalidHistory);
            }
            for message in messages {
                super::history::check_message(message, id).map_err(|_| Error::InvalidHistory)?;
            }
        }
        Ok(row)
    }
    pub fn sessions(&self, workspace: &WorkspaceBinding) -> Result<Vec<Object>, Error> {
        if !workspace.may_read() {
            return Err(Error::Forbidden);
        }
        let sessions = self.sessions_at(workspace.path())?;
        for session in &sessions {
            super::session_cache::validate(workspace, session)
                .map_err(|_| Error::InvalidHistory)?;
        }
        Ok(sessions)
    }
    fn sessions_at(&self, directory: &str) -> Result<Vec<Object>, Error> {
        if self.native {
            return self.native_sessions(directory);
        }
        let response = self
            .client
            .get_json(&format!("/session?directory={}", component(directory)))
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Status(response.status));
        }
        let value =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::InvalidHistory)?)
                .map_err(|_| Error::InvalidHistory)?;
        let Value::Array(rows) = value else {
            return Err(Error::InvalidHistory);
        };
        if rows.len() > 4096 {
            return Err(Error::InvalidHistory);
        }
        rows.into_iter()
            .map(|row| {
                let Value::Object(row) = row else {
                    return Err(Error::InvalidHistory);
                };
                if !matches!(row.get("id"),Some(Value::String(id)) if !id.is_empty()) {
                    return Err(Error::InvalidHistory);
                }
                Ok(row)
            })
            .collect()
    }
    pub fn new(address: SocketAddr, timeout: Duration) -> Result<Self, Error> {
        Ok(Self {
            prompts: None,
            native: false,
            client: LocalClient::new(address, timeout).map_err(|_| Error::InvalidEndpoint)?,
        })
    }
    /// Fetch history without initializing or otherwise changing the session.
    /// Reject malformed or mixed-session responses instead of exposing them.
    pub fn history(&self, session: &SessionBinding<'_>, limit: usize) -> Result<Vec<Value>, Error> {
        if !session.may_read() {
            return Err(Error::Forbidden);
        }
        self.history_at(session.id(), session.workspace().path(), limit)
    }
    fn history_at(&self, id: &str, directory: &str, limit: usize) -> Result<Vec<Value>, Error> {
        if self.native {
            if !(1..=4096).contains(&limit) {
                return Err(Error::InvalidHistory);
            }
            let mut row = self.native_details(id, directory)?;
            let Some(Value::Array(mut messages)) = row.remove("messages") else {
                return Err(Error::InvalidHistory);
            };
            if messages.len() > limit {
                messages.drain(..messages.len() - limit);
            }
            return Ok(messages);
        }
        let path = format!(
            "/session/{}/message?directory={}&limit={limit}",
            component(id),
            component(directory)
        );
        let response = self
            .client
            .get_json(&path)
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Status(response.status));
        }
        let value =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::InvalidHistory)?)
                .map_err(|_| Error::InvalidHistory)?;
        let Value::Array(messages) = value else {
            return Err(Error::InvalidHistory);
        };
        for message in &messages {
            super::history::check_message(message, id).map_err(|_| Error::InvalidHistory)?;
        }
        Ok(messages)
    }
    /// Initialize first, then optionally send the already-prepared prompt.
    /// Caller updates the active session only after a successful result.
    /// A 422 with a model field retries once without it for legacy agents.
    /// Other failures never trigger an automatic retry or a replacement agent.
    pub fn resume(
        &self,
        session: &SessionBinding<'_>,
        payload: Option<&Object>,
    ) -> Result<Resumed, Error> {
        if !session.may_write() {
            return Err(Error::Forbidden);
        }
        self.resume_at(session.id(), session.workspace().path(), payload)
    }
    fn resume_at(
        &self,
        id: &str,
        directory: &str,
        payload: Option<&Object>,
    ) -> Result<Resumed, Error> {
        if self.native {
            return self.native_resume(id, directory, payload);
        }
        let base = format!("/session/{}", component(id));
        let query = format!("directory={}", component(directory));
        let init = self
            .client
            .post_json(&format!("{base}/init?{query}"), b"")
            .map_err(|_| Error::OutcomeUnknown)?;
        if init.status != 200 {
            return Err(Error::Status(init.status));
        }
        let Some(payload) = payload else {
            return Ok(Resumed::Initialized);
        };
        let path = format!("{base}/message?{query}");
        let send = |payload: &Object| {
            self.client
                .post_json(
                    &path,
                    json::encode(&Value::Object(payload.clone())).as_bytes(),
                )
                .map_err(|_| Error::OutcomeUnknown)
        };
        let mut response = send(payload)?;
        if response.status == 422
            && matches!(payload.get("model"), Some(Value::String(model)) if !model.is_empty())
        {
            let mut legacy = payload.clone();
            legacy.remove("model");
            response = send(&legacy)?;
        }
        if response.status != 200 {
            return Err(Error::Status(response.status));
        }
        // Legacy successful agents may send an empty or non-JSON body.
        let value = std::str::from_utf8(&response.body)
            .ok()
            .and_then(|s| json::parse(s).ok())
            .unwrap_or(Value::Null);
        Ok(Resumed::Message(value))
    }
}
impl super::session_listing::Reader for LocalAgent {
    fn read(
        &self,
        workspace: &WorkspaceBinding,
    ) -> Result<Option<Vec<Object>>, super::session_listing::Unavailable> {
        self.sessions(workspace)
            .map(Some)
            .map_err(|_| super::session_listing::Unavailable)
    }
}
fn component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            output.push(byte as char);
        } else {
            output.push('%');
            output.push(HEX[(byte >> 4) as usize] as char);
            output.push(HEX[(byte & 15) as usize] as char);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        thread,
        time::Instant,
    };
    fn server(
        responses: Vec<Option<(u16, &'static str)>>,
    ) -> (LocalAgent, thread::JoinHandle<Vec<crate::http::Request>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let agent =
            LocalAgent::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
        let handle = thread::spawn(move || {
            let mut requests = vec![];
            for response in responses {
                let deadline = Instant::now() + Duration::from_secs(3);
                let mut socket = loop {
                    match listener.accept() {
                        Ok((s, _)) => break s,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline);
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(e) => panic!("{e}"),
                    }
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                requests.push(
                    crate::http::read_request(&mut BufReader::new(socket.try_clone().unwrap()))
                        .unwrap(),
                );
                if let Some((status, body)) = response {
                    write!(socket,"HTTP/1.1 {status} Result\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
                }
            }
            requests
        });
        (agent, handle)
    }
    fn payload() -> Object {
        let Value::Object(o) =
            json::parse(r#"{"content":"hello","agent":"build","model":"p/model"}"#).unwrap()
        else {
            panic!()
        };
        o
    }
    #[test]
    fn details_use_encoded_read_only_request_and_validate_session() {
        let (agent, server) = server(vec![Some((200, r#"{"id":"s/1","title":"continued"}"#))]);
        let row = agent.details_at("s/1", "/work space").unwrap();
        assert_eq!(row.get("title"), Some(&Value::String("continued".into())));
        let requests = server.join().unwrap();
        assert_eq!(requests[0].method, "GET");
        assert_eq!(
            requests[0].target,
            "/session/s%2F1?directory=%2Fwork%20space"
        );
        assert!(requests[0].body.is_empty());
        for body in [
            "[]",
            "{}",
            "invalid",
            r#"{"id":"other"}"#,
            r#"{"id":"s","messages":[{"sessionID":"other"}]}"#,
        ] {
            let (agent, server) = self::server(vec![Some((200, body))]);
            assert_eq!(agent.details_at("s", "/work"), Err(Error::InvalidHistory));
            server.join().unwrap();
        }
        let (agent, server) = self::server(vec![Some((404, "private"))]);
        assert_eq!(agent.details_at("s", "/work"), Err(Error::Status(404)));
        server.join().unwrap();
    }
    #[test]
    fn session_listing_uses_encoded_directory_and_get_only() {
        let (agent, server) = server(vec![Some((200, r#"[{"id":"session","title":"Title"}]"#))]);
        assert_eq!(agent.sessions_at("/work space&x").unwrap().len(), 1);
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].target, "/session?directory=%2Fwork%20space%26x");
        assert!(requests[0].body.is_empty());
    }
    #[test]
    fn session_listing_preserves_empty_and_rejects_malformed_responses() {
        for body in ["bad", "{}", "null", "[null]", "[{}]", r#"[{"id":""}]"#] {
            let (agent, server) = server(vec![Some((200, body))]);
            assert_eq!(agent.sessions_at("/work"), Err(Error::InvalidHistory));
            server.join().unwrap();
        }
        let (agent, server) = server(vec![Some((200, "[]"))]);
        assert!(agent.sessions_at("/work").unwrap().is_empty());
        server.join().unwrap();
        let (agent, server) = self::server(vec![Some((503, "private message"))]);
        assert_eq!(agent.sessions_at("/work"), Err(Error::Status(503)));
        server.join().unwrap();
    }
    #[test]
    fn history_uses_encoded_get_without_session_initialization() {
        let (agent, server) = server(vec![Some((
            200,
            r#"[{"id":"m","sessionID":"s/?","content":"hello"}]"#,
        ))]);
        assert_eq!(agent.history_at("s/?", "/a b&x", 25).unwrap().len(), 1);
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert!(requests[0].body.is_empty());
        assert_eq!(
            requests[0].target,
            "/session/s%2F%3F/message?directory=%2Fa%20b%26x&limit=25"
        );
    }
    #[test]
    fn invalid_or_foreign_history_and_failed_reads_are_not_returned_as_empty_success() {
        for body in [
            "bad-json",
            "{}",
            "null",
            r#"[{"sessionID":"foreign"}]"#,
            r#"[{"parts":[{"sessionID":"foreign"}]}]"#,
        ] {
            let (agent, server) = server(vec![Some((200, body))]);
            assert_eq!(agent.history_at("s", "/d", 5), Err(Error::InvalidHistory));
            assert_eq!(server.join().unwrap().len(), 1);
        }
        let (agent, server) = server(vec![Some((403, "private-detail"))]);
        assert_eq!(agent.history_at("s", "/d", 5), Err(Error::Status(403)));
        server.join().unwrap();
        let (agent, server) = self::server(vec![None]);
        assert_eq!(agent.history_at("s", "/d", 5), Err(Error::Unavailable));
        server.join().unwrap();
    }
    #[test]
    fn encoded_resume_retries_only_model_validation_once() {
        let (agent, server) = server(vec![
            Some((200, "")),
            Some((422, "unsupported model")),
            Some((200, r#"{"ok":true}"#)),
        ]);
        let result = agent
            .resume_at("s/?#🌍", "/space dir/&?", Some(&payload()))
            .unwrap();
        assert_eq!(
            result,
            Resumed::Message(json::parse(r#"{"ok":true}"#).unwrap())
        );
        let requests = server.join().unwrap();
        assert_eq!(
            requests[0].target,
            "/session/s%2F%3F%23%F0%9F%8C%8D/init?directory=%2Fspace%20dir%2F%26%3F"
        );
        assert_eq!(
            requests[1].target,
            requests[0].target.replace("/init?", "/message?")
        );
        let Value::Object(mut expected) =
            json::parse(std::str::from_utf8(&requests[1].body).unwrap()).unwrap()
        else {
            panic!()
        };
        expected.remove("model");
        assert_eq!(
            json::parse(std::str::from_utf8(&requests[2].body).unwrap()).unwrap(),
            Value::Object(expected)
        );
    }
    #[test]
    fn initialization_failure_and_uncertain_message_are_not_retried() {
        let (agent, server) = server(vec![Some((403, "private detail"))]);
        assert_eq!(
            agent.resume_at("s", "/d", Some(&payload())),
            Err(Error::Status(403))
        );
        assert_eq!(server.join().unwrap().len(), 1);
        let (agent, server) = self::server(vec![Some((200, "")), None]);
        assert_eq!(
            agent.resume_at("s", "/d", Some(&payload())),
            Err(Error::OutcomeUnknown)
        );
        assert_eq!(server.join().unwrap().len(), 2);
    }
    #[test]
    fn absent_model_and_repeated_validation_failure_do_not_loop() {
        let mut request = payload();
        request.remove("model");
        let (agent, server) = server(vec![Some((200, "")), Some((422, "invalid prompt"))]);
        assert_eq!(
            agent.resume_at("s", "/d", Some(&request)),
            Err(Error::Status(422))
        );
        assert_eq!(server.join().unwrap().len(), 2);
        let (agent, server) = self::server(vec![
            Some((200, "")),
            Some((422, "unsupported")),
            Some((422, "invalid prompt")),
        ]);
        assert_eq!(
            agent.resume_at("s", "/d", Some(&payload())),
            Err(Error::Status(422))
        );
        assert_eq!(server.join().unwrap().len(), 3);
    }
    #[test]
    fn no_prompt_only_initializes_and_successful_text_body_maps_to_null() {
        let (agent, server) = server(vec![Some((200, ""))]);
        assert_eq!(agent.resume_at("s", "/d", None), Ok(Resumed::Initialized));
        assert_eq!(server.join().unwrap().len(), 1);
        let (agent, server) = self::server(vec![Some((200, "")), Some((200, "not json"))]);
        assert_eq!(
            agent.resume_at("s", "/d", Some(&payload())),
            Ok(Resumed::Message(Value::Null))
        );
        server.join().unwrap();
        assert!(
            LocalAgent::new("192.168.50.1:8000".parse().unwrap(), Duration::from_secs(2)).is_err()
        );
    }

    const NATIVE_SESSION: &str = r#"{"id":"s1","agent":"build","metadata":{"directory":"/workspace","model":null},"messages":[]}"#;
    #[test]
    fn native_resume_uses_current_routes_and_message_shape() {
        let (agent, server) = server(vec![
            Some((200, NATIVE_SESSION)),
            Some((
                200,
                r#"{"session_id":"s1","text":"done","budget_exhausted":false}"#,
            )),
        ]);
        let agent = agent.with_native_protocol();
        let payload = Object::from([
            ("content".into(), Value::String("Do work".into())),
            ("agent".into(), Value::String("build".into())),
        ]);
        assert!(matches!(
            agent.resume_at("s1", "/workspace", Some(&payload)),
            Ok(Resumed::Message(_))
        ));
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].target, "/api/session/s1");
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[1].target, "/api/session/s1/prompt");
        assert_eq!(requests[1].method, "POST");
        assert_eq!(
            std::str::from_utf8(&requests[1].body).unwrap(),
            r#"{"message":"Do work"}"#
        );
    }
    #[test]
    fn native_resume_checks_workspace_and_does_not_drop_overrides() {
        let (agent, server) = server(vec![Some((200, NATIVE_SESSION))]);
        assert_eq!(
            agent.with_native_protocol().resume_at("s1", "/other", None),
            Err(Error::Forbidden)
        );
        server.join().unwrap();
        let (agent, server) = self::server(vec![Some((200, NATIVE_SESSION))]);
        let payload = Object::from([
            ("content".into(), Value::String("Do work".into())),
            ("model".into(), Value::String("other/model".into())),
        ]);
        assert_eq!(
            agent
                .with_native_protocol()
                .resume_at("s1", "/workspace", Some(&payload)),
            Err(Error::InvalidHistory)
        );
        assert_eq!(server.join().unwrap().len(), 1);
    }
    #[test]
    fn native_uncertain_prompt_does_not_retry_or_fallback() {
        let (agent, server) = server(vec![Some((200, NATIVE_SESSION)), None]);
        let payload = Object::from([("content".into(), Value::String("Do work".into()))]);
        assert_eq!(
            agent
                .with_native_protocol()
                .resume_at("s1", "/workspace", Some(&payload)),
            Err(Error::OutcomeUnknown)
        );
        assert_eq!(server.join().unwrap().len(), 2);
    }
}
