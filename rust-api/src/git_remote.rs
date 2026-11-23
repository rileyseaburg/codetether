//! Validated HTTPS repository identities for clone admission and credential scope.
//! Parsing a remote does not authorize access to it or resolve its DNS address.
use crate::json::{Object, Value};

#[derive(Debug, PartialEq, Eq)]
pub struct Invalid;

pub struct Remote<'a> {
    host: &'a str,
    path: &'a str,
}
impl<'a> Remote<'a> {
    pub fn parse(url: &'a str) -> Result<Self, Invalid> {
        let (host, path) = url
            .strip_prefix("https://")
            .and_then(|value| value.split_once('/'))
            .ok_or(Invalid)?;
        if url.len() > 4096
            || !crate::object_storage::authority(host)
            || path.is_empty()
            || !path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.~/".contains(&b))
            || path
                .split('/')
                .any(|part| part.is_empty() || matches!(part, "." | ".."))
        {
            return Err(Invalid);
        }
        Ok(Self { host, path })
    }
    /// All four fields are required. Missing query scope is not a wildcard.
    /// The caller must separately verify workload identity and workspace access.
    pub fn matches_credential_request(&self, body: &Object) -> Result<(), Invalid> {
        if body.len() != 4 {
            return Err(Invalid);
        }
        let field = |name: &str| match body.get(name) {
            Some(Value::String(value)) => Some(value.as_str()),
            _ => None,
        };
        if field("operation") != Some("get")
            || field("protocol") != Some("https")
            || field("path") != Some(self.path)
            || !field("host").is_some_and(|host| host.eq_ignore_ascii_case(self.host))
        {
            return Err(Invalid);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> Object {
        let Value::Object(body) = crate::json::parse(r#"{"operation":"get","protocol":"https","host":"forgejo.example:8443","path":"owner/repo.git"}"#).unwrap() else { panic!() };
        body
    }
    #[test]
    fn credential_scope_requires_exact_repository_and_operation() {
        let remote = Remote::parse("https://forgejo.example:8443/owner/repo.git").unwrap();
        assert!(remote.matches_credential_request(&request()).is_ok());
        let mut upper = request();
        upper.insert("host".into(), Value::String("FORGEJO.EXAMPLE:8443".into()));
        assert!(remote.matches_credential_request(&upper).is_ok());
        for (key, value) in [
            ("operation", "store"),
            ("operation", "erase"),
            ("protocol", "http"),
            ("host", "forgejo.example"),
            ("host", "evil.example:8443"),
            ("path", "owner/other.git"),
            ("path", "owner/repo"),
            ("path", "Owner/repo.git"),
            ("path", "/owner/repo.git"),
            ("path", "owner/%72epo.git"),
        ] {
            let mut body = request();
            body.insert(key.into(), Value::String(value.into()));
            assert!(remote.matches_credential_request(&body).is_err());
        }
        for key in ["operation", "protocol", "host", "path"] {
            let mut body = request();
            body.remove(key);
            assert!(remote.matches_credential_request(&body).is_err());
            body.insert(key.into(), Value::Null);
            assert!(remote.matches_credential_request(&body).is_err());
        }
        let mut extra = request();
        extra.insert("token".into(), Value::String("ignored".into()));
        assert!(remote.matches_credential_request(&extra).is_err());
    }
    #[test]
    fn remote_rejects_ambiguous_or_credential_bearing_urls() {
        for url in [
            "http://example.test/a.git",
            "ssh://example.test/a.git",
            "https://user:secret@example.test/a.git",
            "https://example.test/a.git?token=secret",
            "https://example.test/a.git#fragment",
            "https://example.test/a%2fb.git",
            "https://example.test/a/../b.git",
            "https://example.test/a//b.git",
            "https://example.test/a.git/",
            "https://example.test/",
            "https://example.test:0/a.git",
            "https://example.test/a.git\npassword=secret",
        ] {
            assert!(Remote::parse(url).is_err(), "accepted ambiguous remote");
        }
        assert!(Remote::parse("https://example.test/team/repo.git").is_ok());
    }
}
