//! Deliberately bounded PostgreSQL URI support for the current local transport.
//! Errors contain no source URI, username, password, or decoded field values.
use super::{
    Error,
    usage::{Config, Endpoint, Password},
};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

impl Config {
    /// Parse one explicit local endpoint. No DNS, multi-host failover, ambient
    /// libpq settings, or ignored TLS requirements. A literal `localhost` is
    /// mapped to IPv4 loopback. User and database must both be explicit.
    pub fn from_url(url: &str, timeout: Duration) -> Result<Self, Error> {
        if url.len() > 16_384
            || !url.is_ascii()
            || url.bytes().any(|b| b <= 32 || b == 127 || b == b'#')
            || timeout.is_zero()
            || timeout > Duration::from_secs(60)
        {
            return Err(Error::InvalidInput);
        }
        let rest = url
            .strip_prefix("postgresql://")
            .or_else(|| url.strip_prefix("postgres://"))
            .ok_or(Error::InvalidInput)?;
        let (authority, path) = rest.split_once('/').ok_or(Error::InvalidInput)?;
        if authority.contains('?') {
            return Err(Error::InvalidInput);
        }
        let (database, query) = path
            .split_once('?')
            .map_or((path, None), |(p, q)| (p, Some(q)));
        if database.contains('/') {
            return Err(Error::InvalidInput);
        }
        if let Some(query) = query {
            let (key, value) = query.split_once('=').ok_or(Error::InvalidInput)?;
            if decode(key)? != "sslmode" || decode(value)? != "disable" {
                return Err(Error::InvalidInput);
            }
        }
        let (userinfo, host) = authority.split_once('@').ok_or(Error::InvalidInput)?;
        if host.contains('@') {
            return Err(Error::InvalidInput);
        }
        let (user, password) = userinfo
            .split_once(':')
            .map_or((userinfo, None), |(u, p)| (u, Some(p)));
        let user = decode(user)?;
        let database = decode(database)?;
        if user.is_empty() || database.is_empty() || user.len() > 1024 || database.len() > 1024 {
            return Err(Error::InvalidInput);
        }
        let password = password
            .map(|p| decode(p).and_then(Password::new))
            .transpose()?;
        let endpoint = if let Some(bracketed) = host.strip_prefix('[') {
            let (ip, tail) = bracketed.split_once(']').ok_or(Error::InvalidInput)?;
            let ip: std::net::Ipv6Addr = ip.parse().map_err(|_| Error::InvalidInput)?;
            let port = if tail.is_empty() {
                5432
            } else {
                port(tail.strip_prefix(':').ok_or(Error::InvalidInput)?)?
            };
            Endpoint::Tcp(SocketAddr::new(IpAddr::V6(ip), port))
        } else {
            let (host, p) = host
                .split_once(':')
                .map_or((host, None), |(h, p)| (h, Some(p)));
            let host = decode(host)?;
            let port = p.map(port).transpose()?.unwrap_or(5432);
            if host.starts_with('/') {
                if host.len() > 4096 {
                    return Err(Error::InvalidInput);
                }
                Endpoint::Unix(std::path::Path::new(&host).join(format!(".s.PGSQL.{port}")))
            } else {
                let ip = if host.eq_ignore_ascii_case("localhost") {
                    IpAddr::V4(Ipv4Addr::LOCALHOST)
                } else {
                    host.parse::<std::net::Ipv4Addr>()
                        .map(IpAddr::V4)
                        .map_err(|_| Error::InvalidInput)?
                };
                Endpoint::Tcp(SocketAddr::new(ip, port))
            }
        };
        if !endpoint.is_valid() {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            endpoint,
            password,
            user,
            database,
            timeout,
        })
    }

    /// Match the application's existing precedence: first nonempty DATABASE_URL,
    /// then A2A_DATABASE_URL. An invalid selected value never falls back silently.
    pub fn from_database_environment(timeout: Duration) -> Result<Self, Error> {
        for name in ["DATABASE_URL", "A2A_DATABASE_URL"] {
            if let Some(value) = std::env::var_os(name) {
                if value.is_empty() {
                    continue;
                }
                return Self::from_url(value.to_str().ok_or(Error::InvalidInput)?, timeout);
            }
        }
        Err(Error::InvalidInput)
    }
}
fn port(value: &str) -> Result<u16, Error> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::InvalidInput);
    }
    value
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or(Error::InvalidInput)
}
fn decode(value: &str) -> Result<String, Error> {
    let mut bytes = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let high = bytes.next().and_then(hex).ok_or(Error::InvalidInput)?;
            let low = bytes.next().and_then(hex).ok_or(Error::InvalidInput)?;
            high * 16 + low
        } else {
            byte
        };
        decoded.push(byte);
    }
    let decoded = String::from_utf8(decoded).map_err(|_| Error::InvalidInput)?;
    if decoded.chars().any(char::is_control) {
        return Err(Error::InvalidInput);
    }
    Ok(decoded)
}
fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_names_without_form_encoding_or_double_decoding() {
        let config = Config::from_url(
            "postgresql://user%40name:p%3Ass%20%2B@localhost/db%2Fname%2520+plus?sslmode=disable",
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(config.user, "user@name");
        assert_eq!(config.database, "db/name%20+plus");
        assert!(config.password.is_some());
        assert_eq!(
            config.endpoint,
            Endpoint::Tcp("127.0.0.1:5432".parse().unwrap())
        );
        let ipv6 = Config::from_url(
            "postgres://u@[::1]:5433/%E6%95%B0%E6%8D%AE",
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(ipv6.database, "数据");
        assert!(ipv6.password.is_none());
        assert_eq!(ipv6.endpoint, Endpoint::Tcp("[::1]:5433".parse().unwrap()));
    }
    #[test]
    fn rejects_ambiguous_remote_and_unsupported_urls() {
        for url in [
            "postgres://u:p@192.0.2.1/d",
            "postgres://u@database.example/d",
            "postgres://u@[::ffff:127.0.0.1]/d",
            "postgres://u@127.1/d",
            "postgres://u@localhost:0/d",
            "postgres://u@localhost:65536/d",
            "postgres://u@localhost:+5432/d",
            "postgres://u@localhost:/d",
            "postgres://u@localhost,localhost/d",
            "postgres://u@localhost/d?sslmode=require",
            "postgres://u@localhost/d?sslmode=verify-full",
            "postgres://u@localhost/d?sslmode=prefer",
            "postgres://u@localhost/d?sslmode=disable&sslmode=disable",
            "postgres://u@localhost/d?host=192.0.2.1",
            "postgres://u@localhost/d#fragment",
            "postgres://u@localhost/d?",
            "postgres://u@localhost/a/b",
            "postgres://u@localhost/",
            "postgres://@localhost/d",
            "postgres://u:@localhost/d",
            "postgres://u:p@ss@localhost/d",
            "postgres://u:p?x@localhost/d",
            "postgres://u:p%0A@localhost/d",
            "postgres://u:p%FF@localhost/d",
            "postgres://u:p%xx@localhost/d",
            "postgres://u:p%@localhost/d",
            "postgres://u:p%C3%A4ss@localhost/d",
            "postgres://u@localhost/%00",
            "postgres://u@localhost/has space",
            "postgresql+asyncpg://u@localhost/d",
        ] {
            assert!(
                Config::from_url(url, Duration::from_secs(1)).is_err(),
                "{url}"
            );
        }
    }

    #[test]
    fn encoded_socket_directory_uses_explicit_or_default_port() {
        for (url, path) in [
            (
                "postgresql://u@%2Fvar%2Frun%2Fpostgresql/db",
                "/var/run/postgresql/.s.PGSQL.5432",
            ),
            (
                "postgresql://u@%2Ftmp%2Fpg:5433/db",
                "/tmp/pg/.s.PGSQL.5433",
            ),
        ] {
            let config = Config::from_url(url, Duration::from_secs(1)).unwrap();
            assert_eq!(config.endpoint, Endpoint::Unix(path.into()));
        }
    }
}
