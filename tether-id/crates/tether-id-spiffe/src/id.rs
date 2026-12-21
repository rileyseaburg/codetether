//! Strict SPIFFE ID parsing and validation (`spiffe://<trust-domain>/<path>`).

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Error;

/// A validated SPIFFE ID (e.g. `spiffe://codetether.io/ns/default/sa/worker`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SpiffeId {
    uri: String,
    trust_domain_end: usize,
}

impl SpiffeId {
    /// Parse and strictly validate a SPIFFE URI per the SPIFFE specification.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        const PREFIX: &str = "spiffe://";
        if raw.len() > 2048 || !raw.starts_with(PREFIX) {
            return Err(Error::InvalidSpiffeId(raw.to_string()));
        }
        let rest = &raw[PREFIX.len()..];
        let (domain, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if !is_valid_trust_domain(domain) {
            return Err(Error::InvalidSpiffeId(raw.to_string()));
        }
        if !path.is_empty() && !is_valid_workload_path(path) {
            return Err(Error::InvalidSpiffeId(raw.to_string()));
        }
        Ok(Self {
            uri: raw.to_string(),
            trust_domain_end: PREFIX.len() + domain.len(),
        })
    }

    /// Construct a Kubernetes ServiceAccount SPIFFE ID.
    pub fn k8s_service_account(
        trust_domain: &str,
        namespace: &str,
        service_account: &str,
    ) -> Result<Self, Error> {
        Self::parse(&format!(
            "spiffe://{trust_domain}/ns/{namespace}/sa/{service_account}"
        ))
    }

    /// Full canonical SPIFFE URI.
    pub fn uri(&self) -> &str {
        &self.uri
    }

    /// Trust domain component (e.g. `codetether.io`).
    pub fn trust_domain(&self) -> &str {
        &self.uri["spiffe://".len()..self.trust_domain_end]
    }

    /// Workload path component (empty or starting with `/`).
    pub fn path(&self) -> &str {
        &self.uri[self.trust_domain_end..]
    }
}

fn is_valid_trust_domain(domain: &str) -> bool {
    !domain.is_empty()
        && domain.len() <= 255
        && domain
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_'))
}

fn is_valid_workload_path(path: &str) -> bool {
    if !path.starts_with('/') || path.ends_with('/') {
        return false;
    }
    for segment in path[1..].split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return false;
        }
        if !segment.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')
        }) {
            return false;
        }
    }
    true
}

impl fmt::Display for SpiffeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.uri)
    }
}

impl Serialize for SpiffeId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.uri)
    }
}

impl<'de> Deserialize<'de> for SpiffeId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        SpiffeId::parse(&raw).map_err(serde::de::Error::custom)
    }
}
