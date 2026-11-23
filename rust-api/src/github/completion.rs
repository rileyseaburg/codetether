//! Remote evidence for a completed build. Inputs come from the admitted plan;
//! worker result text is never accepted as proof of a branch push or PR.
use super::{
    checkout,
    client::{Client, Error as RemoteError, segment},
};
use crate::json::Value;
pub struct Expected<'a> {
    pub number: u64,
    pub pull_request: bool,
    pub branch: &'a str,
    pub base_branch: &'a str,
    pub original_head: &'a str,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Remote(RemoteError),
    MissingPullRequest,
    NoChanges,
    Mismatch,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Proof {
    pub number: u64,
    pub url: String,
    pub head: String,
    pub base_head: String,
    pub branch: String,
    pub base_branch: String,
}
impl Client {
    /// Current same-repository open PR snapshot, including both commit IDs.
    pub fn pull_request_proof(
        &self,
        number: u64,
        mut authorize: impl FnMut() -> Result<(), RemoteError>,
    ) -> Result<Proof, Error> {
        if number == 0 || number > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        let snapshot = self
            .read(&format!("{}/pulls/{number}", self.path), &mut authorize)
            .map_err(Error::Remote)?;
        let pr = checkout::Checkout::pull_request(&self.repository, number, &snapshot)
            .map_err(|e| Error::Remote(RemoteError::Snapshot(e)))?;
        let Some(Value::Object(base)) = snapshot.get("base") else {
            return Err(Error::Mismatch);
        };
        let Some(Value::String(base_head)) = base.get("sha") else {
            return Err(Error::Mismatch);
        };
        let base_head = checkout::sha(base_head).map_err(|_| Error::Mismatch)?;
        authorize().map_err(Error::Remote)?;
        Ok(Proof {
            number,
            url: format!("https://github.com/{}/pull/{number}", self.repository),
            head: pr.head_sha,
            base_head,
            branch: pr.work_branch,
            base_branch: pr.base_branch,
        })
    }
    pub fn verify_completion(
        &self,
        expected: &Expected<'_>,
        mut authorize: impl FnMut() -> Result<(), RemoteError>,
    ) -> Result<Proof, Error> {
        if expected.number == 0 || expected.number > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        checkout::branch(expected.branch).map_err(|_| Error::Invalid)?;
        checkout::branch(expected.base_branch).map_err(|_| Error::Invalid)?;
        let original = checkout::sha(expected.original_head).map_err(|_| Error::Invalid)?;
        if !expected.pull_request
            && expected.branch != format!("codetether/issue-{}", expected.number)
        {
            return Err(Error::Invalid);
        }
        let number = if expected.pull_request {
            expected.number
        } else {
            self.existing_issue_pull_request(expected.number, &mut authorize)
                .map_err(Error::Remote)?
                .ok_or(Error::MissingPullRequest)?
        };
        let snapshot = self
            .read(&format!("{}/pulls/{number}", self.path), &mut authorize)
            .map_err(Error::Remote)?;
        let pr = checkout::Checkout::pull_request(&self.repository, number, &snapshot)
            .map_err(|e| Error::Remote(RemoteError::Snapshot(e)))?;
        let Some(Value::Object(base)) = snapshot.get("base") else {
            return Err(Error::Mismatch);
        };
        let Some(Value::String(base_head)) = base.get("sha") else {
            return Err(Error::Mismatch);
        };
        let base_head = checkout::sha(base_head).map_err(|_| Error::Mismatch)?;
        authorize().map_err(Error::Remote)?;
        if pr.work_branch != expected.branch || pr.base_branch != expected.base_branch {
            return Err(Error::Mismatch);
        }
        if pr.head_sha == original {
            return Err(Error::NoChanges);
        }
        let reference = self
            .read(
                &format!("{}/git/ref/heads/{}", self.path, segment(expected.branch)),
                &mut authorize,
            )
            .map_err(Error::Remote)?;
        let Some(Value::Object(commit)) = reference.get("object") else {
            return Err(Error::Mismatch);
        };
        let Some(Value::String(sha)) = commit.get("sha") else {
            return Err(Error::Mismatch);
        };
        if reference.get("ref") != Some(&Value::String(format!("refs/heads/{}", expected.branch)))
            || commit.get("type") != Some(&Value::String("commit".into()))
            || checkout::sha(sha).map_err(|_| Error::Mismatch)? != pr.head_sha
        {
            return Err(Error::Mismatch);
        }
        authorize().map_err(Error::Remote)?;
        Ok(Proof {
            number,
            url: format!("https://github.com/{}/pull/{number}", self.repository),
            head: pr.head_sha,
            base_head,
            branch: pr.work_branch,
            base_branch: pr.base_branch,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::{SocketAddr, TcpListener},
        thread,
        time::Duration,
    };
    fn server(replies: Vec<(String, String)>) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for (path, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (address, handle)
    }
    fn pr(branch: &str) -> String {
        format!(
            r#"{{"number":55,"title":"Fix","state":"open","merged":false,"head":{{"ref":"{branch}","sha":"{}","repo":{{"full_name":"owner/repo"}}}},"base":{{"ref":"main","sha":"cccccccccccccccccccccccccccccccccccccccc","repo":{{"full_name":"owner/repo"}}}}}}"#,
            "b".repeat(40)
        )
    }
    fn reference(branch: &str) -> String {
        format!(
            r#"{{"ref":"refs/heads/{branch}","object":{{"type":"commit","sha":"{}"}}}}"#,
            "b".repeat(40)
        )
    }
    #[test]
    fn proves_issue_branch_and_matching_open_pr() {
        let branch = "codetether/issue-42";
        let (address, server) = server(vec![
            (
                "/repos/owner/repo/pulls?head=owner%3Acodetether%2Fissue-42&state=open&per_page=1"
                    .into(),
                format!(
                    r#"[{{"number":55,"state":"open","head":{{"ref":"{branch}","repo":{{"full_name":"owner/repo"}}}}}}]"#
                ),
            ),
            ("/repos/owner/repo/pulls/55".into(), pr(branch)),
            (
                "/repos/owner/repo/git/ref/heads/codetether%2Fissue-42".into(),
                reference(branch),
            ),
        ]);
        let client = Client::new(address, "synthetic", "owner/repo").unwrap();
        let original = "a".repeat(40);
        let expected = Expected {
            number: 42,
            pull_request: false,
            branch,
            base_branch: "main",
            original_head: &original,
        };
        let proof = client.verify_completion(&expected, || Ok(())).unwrap();
        assert_eq!(proof.number, 55);
        assert_eq!(proof.url, "https://github.com/owner/repo/pull/55");
        assert_eq!(proof.head, "b".repeat(40));
        server.join().unwrap();
    }
    #[test]
    fn rejects_unchanged_foreign_or_retargeted_pr() {
        let original = "a".repeat(40);
        for (snapshot, error) in [
            (
                pr("fix/one").replace(&"b".repeat(40), &original),
                Error::NoChanges,
            ),
            (pr("fix/other"), Error::Mismatch),
            (pr("fix/one").replace("main", "other"), Error::Mismatch),
            (
                pr("fix/one").replace("owner/repo", "foreign/repo"),
                Error::Remote(RemoteError::Snapshot(checkout::Error::Invalid)),
            ),
        ] {
            let (address, server) = server(vec![("/repos/owner/repo/pulls/55".into(), snapshot)]);
            let client = Client::new(address, "synthetic", "owner/repo").unwrap();
            assert_eq!(
                client.verify_completion(
                    &Expected {
                        number: 55,
                        pull_request: true,
                        branch: "fix/one",
                        base_branch: "main",
                        original_head: &original
                    },
                    || Ok(())
                ),
                Err(error)
            );
            server.join().unwrap();
        }
    }
    #[test]
    fn checks_ref_consistency_and_revocation_after_reads() {
        let original = "a".repeat(40);
        for case in 0..3 {
            let reference = if case == 0 {
                reference("fix/one").replace(&"b".repeat(40), &"c".repeat(40))
            } else {
                reference("fix/one")
            };
            let (address, server) = server(vec![
                ("/repos/owner/repo/pulls/55".into(), pr("fix/one")),
                (
                    "/repos/owner/repo/git/ref/heads/fix%2Fone".into(),
                    reference,
                ),
            ]);
            let client = Client::new(address, "synthetic", "owner/repo").unwrap();
            let mut checks = 0;
            let result = client.verify_completion(
                &Expected {
                    number: 55,
                    pull_request: true,
                    branch: "fix/one",
                    base_branch: "main",
                    original_head: &original,
                },
                || {
                    checks += 1;
                    if case == 1 && checks == 4 {
                        Err(RemoteError::Forbidden)
                    } else {
                        Ok(())
                    }
                },
            );
            match case {
                0 => assert_eq!(result, Err(Error::Mismatch)),
                1 => assert_eq!(result, Err(Error::Remote(RemoteError::Forbidden))),
                _ => assert_eq!(result.unwrap().number, 55),
            };
            server.join().unwrap();
        }
    }
    #[test]
    fn missing_issue_pr_and_invalid_input_never_prove_completion() {
        let (address, server) = server(vec![(
            "/repos/owner/repo/pulls?head=owner%3Acodetether%2Fissue-42&state=open&per_page=1"
                .into(),
            "[]".into(),
        )]);
        let client = Client::new(address, "synthetic", "owner/repo").unwrap();
        let original = "a".repeat(40);
        let expected = Expected {
            number: 42,
            pull_request: false,
            branch: "codetether/issue-42",
            base_branch: "main",
            original_head: &original,
        };
        assert_eq!(
            client.verify_completion(&expected, || Ok(())),
            Err(Error::MissingPullRequest)
        );
        server.join().unwrap();
        assert_eq!(
            client.verify_completion(
                &Expected {
                    original_head: "bad",
                    ..expected
                },
                || panic!("invalid proof request")
            ),
            Err(Error::Invalid)
        );
    }
}
