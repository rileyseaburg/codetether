//! Read-only Rudder reconciliation through the fixed GitHub gateway. No writes
//! are made here; callers must fence and reauthorize a resulting publication.
use super::{
    client::{self, Client},
    incident::{self, Incident, Plan},
};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Incomplete,
    Plan(incident::Error),
}
impl Client {
    /// Search is deliberately bounded to one full 100-item page. Truncated or
    /// timed-out results must not turn into permission to create a new issue.
    /// The callback must check the incident installation as well as repository
    /// ownership; Client itself carries only the repository and bearer token.
    pub fn plan_incident(
        &self,
        incident: &Incident,
        now: &Timestamp,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Plan, Error> {
        let search = self.read_incident_snapshot(incident, &mut authorize)?;
        let plan = incident.plan(&search, now).map_err(Error::Plan)?;
        authorize()?;
        Ok(plan)
    }
    pub(crate) fn incident_snapshot(
        &self,
        incident: &Incident,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Object, Error> {
        let search = self.read_incident_snapshot(incident, &mut authorize)?;
        authorize()?;
        Ok(search)
    }
    fn read_incident_snapshot(
        &self,
        incident: &Incident,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Object, Error> {
        if incident.repository() != self.repository {
            return Err(Error::Invalid);
        }
        authorize()?;
        let path = format!(
            "/search/issues?q={}&per_page=100&page=1",
            client::segment(&incident.search_query())
        );
        let response = self
            .http
            .get_github_json(&path)
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let Value::Object(search) = crate::json::parse(
            std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?,
        )
        .map_err(|_| Error::Unavailable)?
        else {
            return Err(Error::Unavailable);
        };
        match search.get("incomplete_results") {
            Some(Value::Bool(false)) => {}
            Some(Value::Bool(true)) => return Err(Error::Incomplete),
            _ => return Err(Error::Unavailable),
        }
        let total = match search.get("total_count") {
            Some(Value::Number(n)) => n
                .as_str()
                .parse::<usize>()
                .map_err(|_| Error::Unavailable)?,
            _ => return Err(Error::Unavailable),
        };
        let Some(Value::Array(items)) = search.get("items") else {
            return Err(Error::Unavailable);
        };
        if total > 100 || total != items.len() {
            return Err(Error::Incomplete);
        }
        Ok(search)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    use std::{
        io::{BufRead, BufReader, Write},
        net::{SocketAddr, TcpListener},
        thread,
        time::Duration,
    };
    fn incident(repo: &str) -> Incident {
        let Value::Object(o)=json::parse(&format!(r#"{{"repo":"{repo}","installation_id":7,"fingerprint":"sha256:abc","namespace":"prod","message":"pod failed"}}"#)).unwrap() else {panic!()};
        Incident::parse(&o).unwrap()
    }
    fn now() -> Timestamp {
        Timestamp::from_epoch_seconds(1000.0).unwrap()
    }
    fn server(status: u16, body: &str) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let body = body.to_owned();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(
                line,
                "GET /search/issues?q=repo%3Aowner%2Frepo%20is%3Aissue%20is%3Aopen%20%22rudder-log-fingerprint%3A%20sha256%3Aabc%22&per_page=100&page=1 HTTP/1.1\r\n"
            );
            let mut headers = String::new();
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            assert!(headers.contains("Authorization: Bearer synthetic-installation-token\r\n"));
            assert!(headers.contains("X-GitHub-Api-Version: 2026-03-10\r\n"));
            assert!(headers.contains("Accept: application/vnd.github+json\r\n"));
            write!(stream,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err());
        });
        (address, handle)
    }
    #[test]
    fn encodes_search_and_rechecks_identity_before_returning_plan() {
        for revoke in [false, true] {
            let (address, server) = server(
                200,
                r#"{"incomplete_results":false,"total_count":1,"items":[{"state":"open","repository_url":"https://api.github.com/repos/owner/repo","html_url":"https://github.com/owner/repo/issues/42","number":42,"body":"<!-- rudder-log-fingerprint: sha256:abc -->"}]}"#,
            );
            let client =
                Client::new(address, "synthetic-installation-token", "owner/repo").unwrap();
            let mut checks = 0;
            let result = client.plan_incident(&incident("owner/repo"), &now(), || {
                checks += 1;
                if revoke && checks == 2 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            });
            assert_eq!(checks, 2);
            if revoke {
                assert_eq!(result, Err(Error::Forbidden));
            } else {
                assert_eq!(
                    result.unwrap().action,
                    incident::Action::Comment { number: 42 }
                );
            }
            server.join().unwrap();
        }
    }
    #[test]
    fn complete_empty_search_drafts_without_writing() {
        let (address, server) = server(
            200,
            r#"{"incomplete_results":false,"total_count":0,"items":[]}"#,
        );
        let client = Client::new(address, "synthetic-installation-token", "owner/repo").unwrap();
        assert_eq!(
            client
                .plan_incident(&incident("owner/repo"), &now(), || Ok(()))
                .unwrap()
                .action,
            incident::Action::Draft
        );
        server.join().unwrap();
    }
    #[test]
    fn incomplete_failed_and_malformed_searches_never_produce_plan() {
        for (status, body, expected) in [
            (
                200,
                r#"{"incomplete_results":true,"total_count":0,"items":[]}"#,
                Error::Incomplete,
            ),
            (
                200,
                r#"{"incomplete_results":false,"total_count":101,"items":[]}"#,
                Error::Incomplete,
            ),
            (
                200,
                r#"{"incomplete_results":false,"total_count":1,"items":[]}"#,
                Error::Incomplete,
            ),
            (200, r#"{"total_count":0,"items":[]}"#, Error::Unavailable),
            (
                200,
                r#"{"incomplete_results":false,"total_count":"0","items":[]}"#,
                Error::Unavailable,
            ),
            (200, "[]", Error::Unavailable),
            (200, "not json", Error::Unavailable),
            (302, "{}", Error::Unavailable),
            (403, "{}", Error::Unavailable),
            (422, "{}", Error::Unavailable),
            (429, "{}", Error::Unavailable),
            (500, "{}", Error::Unavailable),
        ] {
            let (address, server) = server(status, body);
            let client =
                Client::new(address, "synthetic-installation-token", "owner/repo").unwrap();
            assert_eq!(
                client.plan_incident(&incident("owner/repo"), &now(), || Ok(())),
                Err(expected)
            );
            server.join().unwrap();
        }
    }
    #[test]
    fn wrong_repository_and_denied_identity_do_not_connect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::new(
            listener.local_addr().unwrap(),
            "synthetic-installation-token",
            "owner/repo",
        )
        .unwrap();
        assert_eq!(
            client.plan_incident(&incident("other/repo"), &now(), || panic!()),
            Err(Error::Invalid)
        );
        assert_eq!(
            client.plan_incident(&incident("owner/repo"), &now(), || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }
}
