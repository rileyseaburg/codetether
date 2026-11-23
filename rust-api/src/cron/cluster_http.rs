//! Kubernetes batch/v1 adapter for an explicitly configured local API gateway.
//! The gateway must authenticate the cluster and enforce TLS upstream. No ambient
//! kubeconfig, remote plaintext, retries, or redirects are used here.
use super::{Cluster, ClusterError};
use crate::{
    http::client::LocalClient,
    json::{self, Value},
};
use std::collections::BTreeSet;

pub struct LocalCluster {
    client: LocalClient,
    namespaces: BTreeSet<String>,
}
impl LocalCluster {
    /// Namespaces must come from trusted, authorized deployment configuration.
    pub fn new(client: LocalClient, namespaces: BTreeSet<String>) -> Result<Self, ClusterError> {
        if namespaces.is_empty() || namespaces.iter().any(|s| !label(s, 63)) {
            return Err(ClusterError::Forbidden);
        }
        Ok(Self { client, namespaces })
    }
    fn collection(&self, namespace: &str) -> Result<String, ClusterError> {
        if !self.namespaces.contains(namespace) {
            return Err(ClusterError::Forbidden);
        }
        Ok(format!("/apis/batch/v1/namespaces/{namespace}/cronjobs"))
    }
    fn resource(&self, namespace: &str, name: &str) -> Result<String, ClusterError> {
        if !label(name, 52) {
            return Err(ClusterError::Forbidden);
        }
        Ok(format!("{}/{name}", self.collection(namespace)?))
    }
    fn body(
        &self,
        namespace: &str,
        name: Option<&str>,
        body: &Value,
    ) -> Result<Vec<u8>, ClusterError> {
        self.collection(namespace)?;
        let Value::Object(object) = body else {
            return Err(ClusterError::Forbidden);
        };
        let Some(Value::Object(metadata)) = object.get("metadata") else {
            return Err(ClusterError::Forbidden);
        };
        let Some(Value::String(actual)) = metadata.get("name") else {
            return Err(ClusterError::Forbidden);
        };
        if !label(actual, 52)
            || name.is_some_and(|n| n != actual)
            || metadata.get("namespace") != Some(&Value::String(namespace.into()))
            || object.get("apiVersion") != Some(&Value::String("batch/v1".into()))
            || object.get("kind") != Some(&Value::String("CronJob".into()))
        {
            return Err(ClusterError::Forbidden);
        }
        Ok(json::encode(body).into_bytes())
    }
}
fn label(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
}
fn result(
    response: Result<crate::http::client::ClientResponse, crate::http::Error>,
    mutation: bool,
) -> Result<(), ClusterError> {
    let unknown = if mutation {
        ClusterError::OutcomeUnknown
    } else {
        ClusterError::Unavailable
    };
    let response = response.map_err(|_| unknown)?;
    match response.status {
        200..=202 => Ok(()),
        401 | 403 => Err(ClusterError::Forbidden),
        404 => Err(ClusterError::NotFound),
        409 => Err(ClusterError::Conflict),
        500..=599 => Err(unknown),
        _ => Err(ClusterError::Unavailable),
    }
}
impl Cluster for LocalCluster {
    fn ready(&self) -> bool {
        true
    }
    fn namespace_exists(&mut self, namespace: &str) -> Result<(), ClusterError> {
        self.collection(namespace)?;
        result(
            self.client
                .get_json(&format!("/api/v1/namespaces/{namespace}")),
            false,
        )
    }
    fn cronjob_exists(&mut self, namespace: &str, name: &str) -> Result<(), ClusterError> {
        result(
            self.client.get_json(&self.resource(namespace, name)?),
            false,
        )
    }
    fn patch(&mut self, namespace: &str, name: &str, body: &Value) -> Result<(), ClusterError> {
        let body = self.body(namespace, Some(name), body)?;
        result(
            self.client
                .merge_patch_json(&self.resource(namespace, name)?, &body),
            true,
        )
    }
    fn create(&mut self, namespace: &str, body: &Value) -> Result<(), ClusterError> {
        let body = self.body(namespace, None, body)?;
        result(
            self.client.post_json(&self.collection(namespace)?, &body),
            true,
        )
    }
    fn delete(&mut self, namespace: &str, name: &str) -> Result<(), ClusterError> {
        result(
            self.client.delete_json(
                &self.resource(namespace, name)?,
                br#"{"apiVersion":"v1","kind":"DeleteOptions","propagationPolicy":"Background"}"#,
            ),
            true,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        time::Duration,
    };
    #[test]
    fn uses_batch_v1_scoped_paths_merge_patch_and_uncertain_write_semantics() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for status in [200, 404, 201, 200, 500] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut headers = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.strip_prefix("Content-Length: ") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                    headers.push_str(&line);
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                requests.push((headers, body));
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                )
                .unwrap();
            }
            requests
        });
        let client = LocalClient::new(address, Duration::from_secs(5))
            .unwrap()
            .with_bearer("test-token")
            .unwrap();
        let mut cluster = LocalCluster::new(client, ["tenant-a".into()].into()).unwrap();
        assert_eq!(
            cluster.namespace_exists("tenant-b"),
            Err(ClusterError::Forbidden)
        );
        assert_eq!(
            cluster.cronjob_exists("tenant-a", "../escape"),
            Err(ClusterError::Forbidden)
        );
        let body = json::parse(r#"{"apiVersion":"batch/v1","kind":"CronJob","metadata":{"name":"ct-cron-test","namespace":"tenant-a"},"spec":{"schedule":"* * * * *"}}"#).unwrap();
        assert_eq!(
            cluster.patch("tenant-a", "different", &body),
            Err(ClusterError::Forbidden)
        );
        cluster.namespace_exists("tenant-a").unwrap();
        assert_eq!(
            cluster.cronjob_exists("tenant-a", "ct-cron-test"),
            Err(ClusterError::NotFound)
        );
        cluster.create("tenant-a", &body).unwrap();
        cluster.patch("tenant-a", "ct-cron-test", &body).unwrap();
        assert_eq!(
            cluster.delete("tenant-a", "ct-cron-test"),
            Err(ClusterError::OutcomeUnknown)
        );
        let requests = server.join().unwrap();
        for ((headers, _), path) in requests.iter().zip([
            "GET /api/v1/namespaces/tenant-a ",
            "GET /apis/batch/v1/namespaces/tenant-a/cronjobs/ct-cron-test ",
            "POST /apis/batch/v1/namespaces/tenant-a/cronjobs ",
            "PATCH /apis/batch/v1/namespaces/tenant-a/cronjobs/ct-cron-test ",
            "DELETE /apis/batch/v1/namespaces/tenant-a/cronjobs/ct-cron-test ",
        ]) {
            assert!(headers.starts_with(path));
            assert!(headers.contains("Authorization: Bearer test-token\r\n"));
        }
        assert!(
            requests[3]
                .0
                .contains("Content-Type: application/merge-patch+json\r\n")
        );
        assert_eq!(requests[3].1, json::encode(&body).as_bytes());
        assert!(String::from_utf8_lossy(&requests[4].1).contains("Background"));
    }
    #[test]
    fn maps_denials_conflicts_redirects_and_transport_errors_without_retry() {
        use crate::http::client::ClientResponse;
        for (status, error) in [
            (401, ClusterError::Forbidden),
            (403, ClusterError::Forbidden),
            (404, ClusterError::NotFound),
            (409, ClusterError::Conflict),
            (302, ClusterError::Unavailable),
            (503, ClusterError::OutcomeUnknown),
        ] {
            assert_eq!(
                result(
                    Ok(ClientResponse {
                        status,
                        body: vec![]
                    }),
                    true
                ),
                Err(error)
            );
        }
        assert_eq!(
            result(Err(crate::http::Error::BadRequest), true),
            Err(ClusterError::OutcomeUnknown)
        );
        assert_eq!(
            result(Err(crate::http::Error::BadRequest), false),
            Err(ClusterError::Unavailable)
        );
    }
}
