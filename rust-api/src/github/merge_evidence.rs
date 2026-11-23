//! Read merge evidence through the fixed GitHub gateway. Never performs a merge.
use super::{
    checkout,
    client::{Client, Error},
    merge_gates::{self, Method},
};
use crate::json::{self, Object, Value};
const QUERY: &str = "query CodeTetherMergeEvidence($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){nameWithOwner pullRequest(number:$number){number headRefOid state isDraft reviewDecision reviewThreads(first:100){pageInfo{hasNextPage} nodes{isResolved isOutdated}}}}}";
#[derive(Debug, PartialEq, Eq)]
pub struct Evidence {
    pub number: u64,
    pub head: String,
    pub method: Option<Method>,
    pub blockers: Vec<String>,
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(Error::Unavailable),
    }
}
fn array<'a>(row: &'a Object, key: &str) -> Result<&'a [Value], Error> {
    match row.get(key) {
        Some(Value::Array(v)) => Ok(v),
        _ => Err(Error::Unavailable),
    }
}
fn text<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(v)) => Ok(v),
        _ => Err(Error::Unavailable),
    }
}
fn count(row: &Object, key: &str) -> Result<u64, Error> {
    match row.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Unavailable),
        _ => Err(Error::Unavailable),
    }
}
impl Client {
    pub fn merge_evidence(
        &self,
        number: u64,
        head: &str,
        requested: Option<&str>,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Evidence, Error> {
        // GraphQL Int is signed 32-bit.
        if number == 0
            || number > i32::MAX as u64
            || requested.is_some_and(|m| !matches!(m, "squash" | "rebase" | "merge"))
        {
            return Err(Error::Invalid);
        }
        let head = checkout::sha(head).map_err(|_| Error::Invalid)?;
        let (owner, name) = self.repository.split_once('/').ok_or(Error::Invalid)?;
        let payload = json::encode(&Value::Object(
            [
                ("query".into(), Value::String(QUERY.into())),
                (
                    "variables".into(),
                    Value::Object(
                        [
                            ("owner".into(), Value::String(owner.into())),
                            ("name".into(), Value::String(name.into())),
                            ("number".into(), Value::from(number)),
                        ]
                        .into(),
                    ),
                ),
            ]
            .into(),
        ));
        authorize()?;
        let response = self
            .http
            .post_github_json("/graphql", payload.as_bytes())
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let Value::Object(root) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?)
                .map_err(|_| Error::Unavailable)?
        else {
            return Err(Error::Unavailable);
        };
        if root
            .get("errors")
            .is_some_and(|v| !matches!(v,Value::Array(a) if a.is_empty()))
        {
            return Err(Error::Unavailable);
        }
        let repo = object(object(&root, "data")?, "repository")?;
        let pr = object(repo, "pullRequest")?;
        if text(repo, "nameWithOwner")? != self.repository
            || count(pr, "number")? != number
            || text(pr, "headRefOid")? != head
        {
            return Err(Error::Unavailable);
        }
        authorize()?;
        let mut blockers = merge_gates::feedback(pr);
        let status = self.read(
            &format!("{}/commits/{head}/status?per_page=100", self.path),
            &mut authorize,
        )?;
        if text(&status, "sha")? != head
            || text(object(&status, "repository")?, "full_name")? != self.repository
        {
            return Err(Error::Unavailable);
        }
        authorize()?;
        let runs = self.read(
            &format!(
                "{}/commits/{head}/check-runs?filter=latest&per_page=100",
                self.path
            ),
            &mut authorize,
        )?;
        authorize()?;
        let statuses = array(&status, "statuses")?;
        let checks = array(&runs, "check_runs")?;
        let complete = statuses.len() <= 100
            && checks.len() <= 100
            && count(&status, "total_count")? == statuses.len() as u64
            && count(&runs, "total_count")? == checks.len() as u64;
        blockers.extend(merge_gates::checks(&head, statuses, checks, complete));
        let repo = self.read(&self.path, &mut authorize)?;
        if text(&repo, "full_name")? != self.repository {
            return Err(Error::Unavailable);
        }
        authorize()?;
        let method = merge_gates::method(&repo, requested);
        if method.is_none() {
            blockers.push("No permitted repository merge method".into());
        }
        Ok(Evidence {
            number,
            head,
            method,
            blockers,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };
    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    fn responses() -> Vec<String> {
        vec![
            format!(
                r#"{{"data":{{"repository":{{"nameWithOwner":"owner/repo","pullRequest":{{"number":55,"headRefOid":"{HEAD}","state":"OPEN","isDraft":false,"reviewDecision":"APPROVED","reviewThreads":{{"pageInfo":{{"hasNextPage":false}},"nodes":[]}}}}}}}}}}"#
            ),
            format!(
                r#"{{"sha":"{HEAD}","repository":{{"full_name":"owner/repo"}},"total_count":1,"statuses":[{{"context":"ci","state":"success"}}]}}"#
            ),
            format!(
                r#"{{"total_count":1,"check_runs":[{{"name":"tests","head_sha":"{HEAD}","status":"completed","conclusion":"success"}}]}}"#
            ),
            r#"{"full_name":"owner/repo","allow_squash_merge":true}"#.into(),
        ]
    }
    fn run(responses: Vec<String>, deny: Option<usize>) -> Result<Evidence, Error> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let paths = [
                "POST /graphql".into(),
                format!("GET /repos/owner/repo/commits/{HEAD}/status?per_page=100"),
                format!(
                    "GET /repos/owner/repo/commits/{HEAD}/check-runs?filter=latest&per_page=100"
                ),
                "GET /repos/owner/repo".into(),
            ];
            for (index, body) in responses.into_iter().enumerate() {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line, format!("{} HTTP/1.1\r\n", paths[index]));
                let mut length = 0;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.strip_prefix("Content-Length: ") {
                        length = n.trim().parse::<usize>().unwrap();
                    }
                }
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                if index == 0 {
                    let Value::Object(payload) =
                        json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap()
                    else {
                        panic!()
                    };
                    assert_eq!(text(&payload, "query").unwrap(), QUERY);
                    let variables = object(&payload, "variables").unwrap();
                    assert_eq!(text(variables, "owner").unwrap(), "owner");
                    assert_eq!(count(variables, "number").unwrap(), 55);
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let mut calls = 0;
        let result = Client::new(address, "synthetic-token", "owner/repo")
            .unwrap()
            .merge_evidence(55, HEAD, None, || {
                calls += 1;
                if deny == Some(calls) {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            });
        server.join().unwrap();
        result
    }
    #[test]
    fn reads_bound_complete_evidence() {
        let evidence = run(responses(), None).unwrap();
        assert!(evidence.blockers.is_empty());
        assert_eq!(evidence.method, Some(Method::Squash));
        assert_eq!(evidence.head, HEAD);
    }
    #[test]
    fn incomplete_and_failed_evidence_blocks() {
        let mut r = responses();
        r[1] = r[1].replace("\"total_count\":1", "\"total_count\":2");
        assert!(!run(r, None).unwrap().blockers.is_empty());
        let mut r = responses();
        r[2] = r[2].replace("success", "failure");
        assert!(!run(r, None).unwrap().blockers.is_empty());
    }
    #[test]
    fn mismatches_graphql_errors_and_revocation_fail_closed() {
        let r = responses();
        assert!(matches!(
            run(vec![r[0].replace(HEAD, &"b".repeat(40))], None),
            Err(Error::Unavailable)
        ));
        assert!(matches!(
            run(
                vec![r#"{"errors":[{"message":"denied"}],"data":null}"#.into()],
                None
            ),
            Err(Error::Unavailable)
        ));
        assert!(matches!(
            run(vec![r[0].clone()], Some(2)),
            Err(Error::Forbidden)
        ));
        assert!(matches!(
            run(
                vec![r[0].clone(), r[1].replace("owner/repo", "other/repo")],
                None
            ),
            Err(Error::Unavailable)
        ));
    }
}
