//! Read GitHub snapshots through a fixed, TLS-verifying loopback gateway.
use super::checkout::{self, Checkout};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Snapshot(checkout::Error),
}
pub struct Client {
    http: LocalClient,
    repository: String,
    path: String,
}
impl Client {
    /// Token is an installation token, supplied explicitly by the integration.
    pub fn new(address: SocketAddr, token: &str, repository: &str) -> Result<Self, Error> {
        checkout::repository(repository).map_err(|_| Error::Invalid)?;
        let http = LocalClient::new(address, Duration::from_secs(30))
            .map_err(|_| Error::Invalid)?
            .with_bearer(token)
            .map_err(|_| Error::Invalid)?;
        Ok(Self {
            http,
            repository: repository.into(),
            path: format!("/repos/{repository}"),
        })
    }
    fn read(
        &self,
        path: &str,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Object, Error> {
        authorize()?;
        let response = self
            .http
            .get_github_json(path)
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let Value::Object(row) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?)
                .map_err(|_| Error::Unavailable)?
        else {
            return Err(Error::Unavailable);
        };
        Ok(row)
    }
    pub fn pull_request(
        &self,
        number: u64,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Checkout, Error> {
        valid_number(number)?;
        let row = self.read(&format!("{}/pulls/{number}", self.path), &mut authorize)?;
        let checkout =
            Checkout::pull_request(&self.repository, number, &row).map_err(Error::Snapshot)?;
        authorize()?;
        Ok(checkout)
    }
    pub fn issue(
        &self,
        number: u64,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Checkout, Error> {
        valid_number(number)?;
        let repo = self.read(&self.path, &mut authorize)?;
        if repo.get("full_name") != Some(&Value::String(self.repository.clone())) {
            return Err(Error::Invalid);
        };
        let Some(Value::String(branch)) = repo.get("default_branch") else {
            return Err(Error::Invalid);
        };
        checkout::branch(branch).map_err(|_| Error::Invalid)?;
        let reference = self.read(
            &format!("{}/git/ref/heads/{}", self.path, segment(branch)),
            &mut authorize,
        )?;
        let issue = self.read(&format!("{}/issues/{number}", self.path), &mut authorize)?;
        let checkout = Checkout::issue(&self.repository, number, &repo, &issue, &reference)
            .map_err(Error::Snapshot)?;
        authorize()?;
        Ok(checkout)
    }
}
fn valid_number(number: u64) -> Result<(), Error> {
    if number == 0 || number > i64::MAX as u64 {
        Err(Error::Invalid)
    } else {
        Ok(())
    }
}
fn segment(value: &str) -> String {
    let mut encoded = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            encoded.push(b as char)
        } else {
            encoded.push_str(&format!("%{b:02X}"))
        }
    }
    encoded
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };
    fn server(responses: Vec<(&'static str, u16, String)>) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for (path, status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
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
                assert!(headers.contains("User-Agent: CodeTether\r\n"));
                write!(stream,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        (address, handle)
    }
    #[test]
    fn issue_fetches_fixed_paths_and_rechecks_authorization() {
        let (address,server)=server(vec![
            ("/repos/owner/repo",200,r#"{"full_name":"owner/repo","default_branch":"release/v1"}"#.into()),
            ("/repos/owner/repo/git/ref/heads/release%2Fv1",200,r#"{"ref":"refs/heads/release/v1","object":{"type":"commit","sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}"#.into()),
            ("/repos/owner/repo/issues/42",200,r#"{"number":42,"state":"open"}"#.into()),
        ]);
        let client = Client::new(address, "synthetic-installation-token", "owner/repo").unwrap();
        let mut checks = 0;
        let checkout = client
            .issue(42, || {
                checks += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(checks, 4);
        assert_eq!(checkout.work_branch, "codetether/issue-42");
        server.join().unwrap();
    }
    #[test]
    fn pr_snapshot_is_not_returned_after_revocation() {
        let body = r#"{"number":42,"state":"open","merged":false,"head":{"ref":"fix/one","sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","repo":{"full_name":"owner/repo"}},"base":{"ref":"main","repo":{"full_name":"owner/repo"}}}"#;
        for revoke in [false, true] {
            let (address, server) = server(vec![("/repos/owner/repo/pulls/42", 200, body.into())]);
            let client =
                Client::new(address, "synthetic-installation-token", "owner/repo").unwrap();
            let mut checks = 0;
            let result = client.pull_request(42, || {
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
                assert_eq!(result.unwrap().checkout_branch, "fix/one");
            }
            server.join().unwrap();
        }
    }
    #[test]
    fn refusals_never_connect_and_redirects_are_not_followed() {
        assert!(Client::new("192.0.2.1:443".parse().unwrap(), "t", "owner/repo").is_err());
        let client = Client::new("127.0.0.1:1".parse().unwrap(), "t", "owner/repo").unwrap();
        assert_eq!(
            client.pull_request(42, || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
        assert_eq!(client.issue(0, || panic!()), Err(Error::Invalid));
        let (address, server) = server(vec![("/repos/owner/repo/pulls/42", 302, "{}".into())]);
        let client = Client::new(address, "synthetic-installation-token", "owner/repo").unwrap();
        assert_eq!(client.pull_request(42, || Ok(())), Err(Error::Unavailable));
        server.join().unwrap();
    }
}
