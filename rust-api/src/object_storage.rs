//! S3 Signature Version 4 query authentication, without an SDK.
//! URLs are bearer capabilities; neither credentials nor signed URLs implement Debug.
use crate::{
    hash::{hmac, sha256},
    json::Value,
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub struct Invalid;
#[derive(Clone, Copy)]
pub enum Method {
    Get,
    Put,
    Head,
}
pub struct SignedUrl(String);
impl SignedUrl {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
pub struct Signer {
    host: String,
    region: String,
    access: String,
    secret: String,
    token: Option<String>,
}
fn component(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 128
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
pub(crate) fn authority(host: &str) -> bool {
    if host.len() > 320 || host.is_empty() {
        return false;
    }
    if host.starts_with('[') {
        return host
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|a| a.is_ipv6() && a.port() != 0);
    }
    let (name, port) = host
        .split_once(':')
        .map_or((host, None), |(a, b)| (a, Some(b)));
    if port.is_some_and(|p| p.parse::<u16>().map_or(true, |n| n == 0)) {
        return false;
    }
    name.split('.').all(|s| {
        !s.is_empty()
            && s.len() <= 63
            && !s.starts_with('-')
            && !s.ends_with('-')
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}
fn encode(value: &str, slash: bool) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || (slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn stamp_valid(stamp: &str) -> bool {
    let bytes = stamp.as_bytes();
    if bytes.len() != 16
        || bytes[8] != b'T'
        || bytes[15] != b'Z'
        || !bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 8 || i == 15 || b.is_ascii_digit())
    {
        return false;
    }
    Timestamp::from_value(&Value::String(format!(
        "{}-{}-{}T{}:{}:{}Z",
        &stamp[..4],
        &stamp[4..6],
        &stamp[6..8],
        &stamp[9..11],
        &stamp[11..13],
        &stamp[13..15]
    )))
    .is_ok()
}
impl Signer {
    pub fn new(
        origin: &str,
        region: &str,
        access: &str,
        secret: &str,
        token: Option<&str>,
    ) -> Result<Self, Invalid> {
        let host = origin.strip_prefix("https://").ok_or(Invalid)?;
        if !authority(host)
            || !component(region)
            || !component(access)
            || secret.is_empty()
            || secret.len() > 4096
            || secret.chars().any(char::is_control)
            || token
                .is_some_and(|s| s.is_empty() || s.len() > 8192 || s.chars().any(char::is_control))
        {
            return Err(Invalid);
        }
        Ok(Self {
            host: host.strip_suffix(":443").unwrap_or(host).into(),
            region: region.into(),
            access: access.into(),
            secret: secret.into(),
            token: token.map(str::to_owned),
        })
    }
    /// `bucket=None` means the origin already addresses the bucket (virtual-host
    /// style). Some(bucket) uses path style for MinIO and compatible deployments.
    /// Time is explicit UTC YYYYMMDDTHHMMSSZ. No clock, DNS, or network is consulted.
    pub fn presign(
        &self,
        method: Method,
        bucket: Option<&str>,
        key: &str,
        stamp: &str,
        expires: u32,
    ) -> Result<SignedUrl, Invalid> {
        self.presign_inner(method, bucket, key, stamp, expires, None)
    }
    /// Bind a PUT capability to an exact byte count and gzip media type.
    pub fn presign_upload(
        &self,
        bucket: &str,
        key: &str,
        stamp: &str,
        expires: u32,
        size: u64,
    ) -> Result<SignedUrl, Invalid> {
        if !(1..=524288000).contains(&size) {
            return Err(Invalid);
        }
        self.presign_inner(Method::Put, Some(bucket), key, stamp, expires, Some(size))
    }
    fn presign_inner(
        &self,
        method: Method,
        bucket: Option<&str>,
        key: &str,
        stamp: &str,
        expires: u32,
        size: Option<u64>,
    ) -> Result<SignedUrl, Invalid> {
        if !(1..=604800).contains(&expires)
            || !stamp_valid(stamp)
            || key.is_empty()
            || key.len() > 1024
            || key.chars().any(char::is_control)
            || key.split('/').any(|s| matches!(s, "." | ".."))
        {
            return Err(Invalid);
        }
        if bucket.is_some_and(|b| {
            !(3..=63).contains(&b.len())
                || !b
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-.".contains(&c))
                || !b.as_bytes()[0].is_ascii_alphanumeric()
                || !b.as_bytes()[b.len() - 1].is_ascii_alphanumeric()
        }) {
            return Err(Invalid);
        }
        let path = match bucket {
            Some(b) => format!("/{}/{}", encode(b, false), encode(key, true)),
            None => format!("/{}", encode(key, true)),
        };
        let date = &stamp[..8];
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let credential = format!("{}/{scope}", self.access);
        let signed_headers = if size.is_some() {
            "content-length;content-type;host"
        } else {
            "host"
        };
        let canonical_headers = match size {
            Some(n) => format!(
                "content-length:{n}\ncontent-type:application/gzip\nhost:{}\n",
                self.host
            ),
            None => format!("host:{}\n", self.host),
        };
        let mut query = vec![
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned()),
            ("X-Amz-Credential", credential),
            ("X-Amz-Date", stamp.to_owned()),
            ("X-Amz-Expires", expires.to_string()),
            ("X-Amz-SignedHeaders", signed_headers.to_owned()),
        ];
        if let Some(token) = &self.token {
            query.push(("X-Amz-Security-Token", token.clone()));
        }
        query.sort_by_key(|(k, _)| *k);
        let query = query
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k, false), encode(v, false)))
            .collect::<Vec<_>>()
            .join("&");
        let method = match method {
            Method::Get => "GET",
            Method::Put => "PUT",
            Method::Head => "HEAD",
        };
        let canonical = format!(
            "{method}\n{path}\n{query}\n{canonical_headers}\n{signed_headers}\nUNSIGNED-PAYLOAD"
        );
        let sign = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            hex(&sha256(canonical.as_bytes()))
        );
        let date_key = hmac(format!("AWS4{}", self.secret).as_bytes(), date.as_bytes());
        let region_key = hmac(&date_key, self.region.as_bytes());
        let service_key = hmac(&region_key, b"s3");
        let signing_key = hmac(&service_key, b"aws4_request");
        let signature = hex(&hmac(&signing_key, sign.as_bytes()));
        Ok(SignedUrl(format!(
            "https://{}{path}?{query}&X-Amz-Signature={signature}",
            self.host
        )))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn signer() -> Signer {
        Signer::new(
            "https://examplebucket.s3.amazonaws.com",
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            None,
        )
        .unwrap()
    }
    #[test]
    fn upload_signature_binds_exact_size_and_media_type() {
        // Fixture independently computed with Python hashlib/hmac and RFC3986 encoding.
        let url = signer()
            .presign_upload("bucket", "test.txt", "20130524T000000Z", 300, 123)
            .unwrap();
        assert!(
            url.as_str()
                .contains("X-Amz-SignedHeaders=content-length%3Bcontent-type%3Bhost")
        );
        assert!(url.as_str().ends_with(
            "X-Amz-Signature=c7f23789407801d4c3ca85f5f6e63382eb53f4a14289956d0c75ac5695a3523f"
        ));
        let different = signer()
            .presign_upload("bucket", "test.txt", "20130524T000000Z", 300, 124)
            .unwrap();
        assert_ne!(url.as_str(), different.as_str());
        assert!(
            signer()
                .presign_upload("bucket", "test.txt", "20130524T000000Z", 300, 0)
                .is_err()
        );
        assert!(
            signer()
                .presign_upload("bucket", "test.txt", "20130524T000000Z", 300, 524288001)
                .is_err()
        );
    }
    #[test]
    fn aws_published_query_signature() {
        // https://docs.aws.amazon.com/AmazonS3/latest/developerguide/sigv4-query-string-auth.html
        let url = signer()
            .presign(Method::Get, None, "test.txt", "20130524T000000Z", 86400)
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://examplebucket.s3.amazonaws.com/test.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }
    #[test]
    fn default_https_port_is_canonicalized_for_browser_requests() {
        let explicit = Signer::new(
            "https://examplebucket.s3.amazonaws.com:443",
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            None,
        )
        .unwrap();
        assert_eq!(
            explicit
                .presign(Method::Get, None, "test.txt", "20130524T000000Z", 86400)
                .unwrap()
                .as_str(),
            signer()
                .presign(Method::Get, None, "test.txt", "20130524T000000Z", 86400)
                .unwrap()
                .as_str()
        );
    }
    #[test]
    fn signing_validates_origin_time_and_object_paths() {
        for origin in [
            "http://store.test",
            "https://user@store.test",
            "https://store.test/path",
            "https://store.test?x=1",
            "https://store.test:0",
        ] {
            assert!(Signer::new(origin, "region", "access", "secret", None).is_err());
        }
        for stamp in [
            "20130230T000000Z",
            "20130524T240000Z",
            "20130524T000000",
            "２０２６0524T000000Z",
        ] {
            assert!(
                signer()
                    .presign(Method::Get, None, "key", stamp, 10)
                    .is_err()
            );
        }
        for key in ["", "../secret", "a/./b", "a\nb"] {
            assert!(
                signer()
                    .presign(Method::Get, None, key, "20130524T000000Z", 10)
                    .is_err()
            );
        }
        for expiry in [0, 604801] {
            assert!(
                signer()
                    .presign(Method::Get, None, "key", "20130524T000000Z", expiry)
                    .is_err()
            );
        }
    }
    #[test]
    fn paths_tokens_and_methods_are_bound() {
        let signer = Signer::new(
            "https://minio.test:9000",
            "region",
            "access",
            "secret",
            Some("token+/=&"),
        )
        .unwrap();
        let get = signer
            .presign(
                Method::Get,
                Some("bucket"),
                "tenant/café +%.tar.gz",
                "20261123T010203Z",
                60,
            )
            .unwrap();
        assert!(
            get.as_str()
                .starts_with("https://minio.test:9000/bucket/tenant/caf%C3%A9%20%2B%25.tar.gz?")
        );
        assert!(
            get.as_str()
                .contains("X-Amz-Security-Token=token%2B%2F%3D%26")
        );
        let put = signer
            .presign(
                Method::Put,
                Some("bucket"),
                "tenant/café +%.tar.gz",
                "20261123T010203Z",
                60,
            )
            .unwrap();
        assert_ne!(get.as_str(), put.as_str());
    }
}
