//! Bounded, dependency-free sanitizing for GitHub check output. This is a
//! defense in depth filter; schema construction must still omit private fields.
use crate::json::{Object, Value};
use std::collections::BTreeSet;
pub const REDACTED: &str = "[REDACTED]";
pub const TRUNCATED: &str = "\n\n… truncated for GitHub Checks output";
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Limit,
}
const MAX_TEXT: usize = 1_048_576;
fn sensitive(key: &str) -> bool {
    matches!(
        key,
        "authorization"
            | "password"
            | "passwd"
            | "secret"
            | "token"
            | "access_token"
            | "refresh_token"
            | "api_key"
            | "apikey"
            | "github_token"
            | "private_key"
            | "prompt"
            | "raw_prompt"
            | "private_prompt"
            | "args"
            | "arguments"
            | "result"
            | "results"
            | "stdout"
            | "stderr"
            | "output"
            | "raw"
            | "body"
            | "headers"
    )
}
pub fn redact(input: &str) -> Result<String, Error> {
    if input.len() > MAX_TEXT {
        return Err(Error::Limit);
    }
    let urls = scan(input, |s| {
        let scheme = if s
            .get(..8)
            .is_some_and(|v| v.eq_ignore_ascii_case("https://"))
        {
            8
        } else if s
            .get(..7)
            .is_some_and(|v| v.eq_ignore_ascii_case("http://"))
        {
            7
        } else {
            return None;
        };
        let end = s
            .find(|c: char| c.is_whitespace() || "`<>\"')".contains(c))
            .unwrap_or(s.len());
        Some((
            end,
            safe_url(&s[..end], scheme).unwrap_or_else(|| REDACTED.into()),
        ))
    });
    let keys = scan(&urls, |s| {
        let after = s.strip_prefix("-----BEGIN ")?;
        let end = after.find("-----")?;
        let label = &after[..end];
        if label.len() > 80 || !label.ends_with("PRIVATE KEY") {
            return None;
        }
        let footer = format!("-----END {label}-----");
        let consumed = s.find(&footer).map_or(s.len(), |i| i + footer.len());
        Some((consumed, REDACTED.into()))
    });
    let tokens = scan(&keys, |s| {
        let prefix = if s.starts_with("github_pat_") {
            11
        } else {
            let bytes = s.as_bytes();
            if bytes.len() < 4
                || &bytes[..2] != b"gh"
                || !b"opsru".contains(&bytes[2])
                || bytes[3] != b'_'
            {
                return None;
            }
            4
        };
        let len = s[prefix..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || b"_-.".contains(b))
            .count();
        (len >= 20).then(|| (prefix + len, REDACTED.into()))
    });
    Ok(scan(&tokens, |s| {
        let name = [
            "authorization",
            "password",
            "api_key",
            "api-key",
            "apikey",
            "secret",
            "token",
        ]
        .into_iter()
        .find(|name| {
            s.get(..name.len())
                .is_some_and(|v| v.eq_ignore_ascii_case(name))
        })?;
        let rest = s[name.len()..].trim_start();
        let rest = rest.strip_prefix([':', '='])?.trim_start();
        if rest.is_empty() {
            return None;
        }
        let offset = s.len() - rest.len();
        let quote = rest.chars().next()?;
        let length = if quote == '\'' || quote == '"' {
            rest[1..].find(quote).map_or(rest.len(), |i| i + 2)
        } else {
            let first = rest.find(char::is_whitespace).unwrap_or(rest.len());
            if name == "authorization"
                && (rest[..first].eq_ignore_ascii_case("bearer")
                    || rest[..first].eq_ignore_ascii_case("basic"))
            {
                let token = rest[first..].trim_start();
                rest.len() - token.len() + token.find(char::is_whitespace).unwrap_or(token.len())
            } else {
                first
            }
        };
        Some((offset + length, format!("{}={REDACTED}", &s[..name.len()])))
    }))
}
fn scan(input: &str, mut replace: impl FnMut(&str) -> Option<(usize, String)>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut offset = 0;
    while offset < input.len() {
        if let Some((count, value)) = replace(&input[offset..]) {
            out.push_str(&value);
            offset += count;
        } else {
            let c = input[offset..].chars().next().expect("valid boundary");
            out.push(c);
            offset += c.len_utf8();
        }
    }
    out
}
fn safe_url(raw: &str, scheme: usize) -> Option<String> {
    let tail = &raw[scheme..];
    let authority_end = tail.find(['/', '?', '#']).unwrap_or(tail.len());
    let authority = &tail[..authority_end];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() {
        return None;
    }
    let mut out = raw[..scheme].to_owned();
    if authority.contains('@') {
        out.push_str(REDACTED);
        out.push('@');
    }
    out.push_str(host);
    let tail = &tail[authority_end..];
    let (path, query) = tail
        .split_once('?')
        .map_or((tail, None), |(a, b)| (a, Some(b)));
    out.push_str(path);
    if let Some(query) = query {
        let (query, fragment) = query
            .split_once('#')
            .map_or((query, None), |(a, b)| (a, Some(b)));
        out.push('?');
        for (i, pair) in query.split('&').enumerate() {
            if i > 0 {
                out.push('&');
            }
            let (key, value) = pair
                .split_once('=')
                .map_or((pair, None), |(a, b)| (a, Some(b)));
            let decoded = decode_key(key)?.to_ascii_lowercase();
            out.push_str(key);
            if let Some(value) = value {
                out.push('=');
                out.push_str(
                    if matches!(
                        decoded.as_str(),
                        "token"
                            | "access_token"
                            | "refresh_token"
                            | "api_key"
                            | "apikey"
                            | "password"
                            | "secret"
                            | "signature"
                    ) {
                        REDACTED
                    } else {
                        value
                    },
                );
            }
        }
        if let Some(fragment) = fragment {
            out.push('#');
            out.push_str(fragment);
        }
    }
    Some(out)
}
fn decode_key(key: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut bytes = key.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'%' => {
                let a = (bytes.next()? as char).to_digit(16)?;
                let b = (bytes.next()? as char).to_digit(16)?;
                out.push((a * 16 + b) as u8);
            }
            b'+' => out.push(b' '),
            _ => out.push(b),
        }
    }
    String::from_utf8(out).ok()
}
pub fn truncate(input: &str, limit: usize) -> String {
    if input.len() <= limit {
        return input.into();
    }
    let prefix = limit.saturating_sub(TRUNCATED.len());
    let mut end = prefix;
    while !input.is_char_boundary(end) {
        end -= 1;
    }
    if limit < TRUNCATED.len() {
        return TRUNCATED
            .chars()
            .scan(0, |size, c| {
                *size += c.len_utf8();
                (*size <= limit).then_some(c)
            })
            .collect();
    }
    format!("{}{TRUNCATED}", input[..end].trim_end())
}
pub fn markdown(input: &str, limit: usize) -> Result<String, Error> {
    let text = redact(input)?.replace("\r\n", "\n").replace('\r', "\n");
    Ok(truncate(
        &text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;"),
        limit,
    ))
}
pub fn recursive(value: &Value, redactions: &mut BTreeSet<String>) -> Result<Value, Error> {
    let mut nodes = 10_000;
    let mut bytes = MAX_TEXT;
    walk(value, redactions, 0, &mut nodes, &mut bytes)
}
fn walk(
    value: &Value,
    redactions: &mut BTreeSet<String>,
    depth: usize,
    budget: &mut usize,
    bytes: &mut usize,
) -> Result<Value, Error> {
    if depth > 32 || *budget == 0 {
        return Err(Error::Limit);
    }
    *budget -= 1;
    Ok(match value {
        Value::Object(fields) => {
            let mut out = Object::new();
            for (key, value) in fields.iter() {
                if *budget == 0 {
                    return Err(Error::Limit);
                }
                *budget -= 1;
                *bytes = bytes.checked_sub(key.len()).ok_or(Error::Limit)?;
                let lower = key.to_ascii_lowercase();
                let cleaned = if sensitive(&lower) {
                    redactions.insert(lower);
                    Value::String(REDACTED.into())
                } else {
                    walk(value, redactions, depth + 1, budget, bytes)?
                };
                let cleaned_key = redact(key)?;
                if cleaned_key != *key {
                    redactions.insert("secret_pattern".into());
                }
                out.insert(cleaned_key, cleaned);
            }
            Value::Object(out)
        }
        Value::Array(values) => Value::Array(
            values
                .iter()
                .take(50)
                .map(|v| walk(v, redactions, depth + 1, budget, bytes))
                .collect::<Result<_, _>>()?,
        ),
        Value::String(text) => {
            *bytes = bytes.checked_sub(text.len()).ok_or(Error::Limit)?;
            let cleaned = redact(text)?;
            if cleaned != *text {
                redactions.insert("secret_pattern".into());
            }
            Value::String(cleaned)
        }
        other => other.clone(),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strips_tokens_credentials_and_private_keys() {
        for input in [
            "Authorization: Bearer super-secret-value",
            "PASSWORD = 'private value with spaces'",
            "token=private-token",
            "https://user:private@example.test/report?%74oken=secret&ok=1",
            "ghs_abcdefghijklmnopqrstuvwxyz123456",
            "github_pat_abcdefghijklmnopqrstuvwxyz",
            "-----BEGIN RSA PRIVATE KEY-----\nprivate\n-----END RSA PRIVATE KEY-----",
            "-----BEGIN PRIVATE KEY-----\nprivate without footer",
        ] {
            let clean = redact(input).unwrap();
            assert!(clean.contains(REDACTED), "{input}");
            for secret in [
                "super-secret-value",
                "private",
                "secret&",
                "abcdefghijklmnopqrstuvwxyz",
            ] {
                assert!(!clean.contains(secret), "{clean}");
            }
        }
        assert_eq!(
            redact("https://user:pass@example.test/a?signature=hidden&ok=1").unwrap(),
            "https://[REDACTED]@example.test/a?signature=[REDACTED]&ok=1"
        );
        assert_eq!(
            redact("ordinary café 🦀 text").unwrap(),
            "ordinary café 🦀 text"
        );
    }
    #[test]
    fn recursively_filters_details_and_bounds_markdown() {
        let input=crate::json::parse(r#"{"safe":"ok","Args":{"command":"hidden"},"nested":[{"password":"hidden","note":"secret=hidden"}]}"#).unwrap();
        let mut fields = BTreeSet::new();
        let output = crate::json::encode(&recursive(&input, &mut fields).unwrap());
        assert!(!output.contains("hidden"));
        assert!(
            fields.contains("args")
                && fields.contains("password")
                && fields.contains("secret_pattern")
        );
        assert_eq!(
            markdown("<build>\r\n& done", 100).unwrap(),
            "&lt;build&gt;\n&amp; done"
        );
        let long = "🦀".repeat(100);
        let limited = markdown(&long, 80).unwrap();
        assert!(limited.len() <= 80 && limited.ends_with(TRUNCATED));
        for limit in 0..80 {
            assert!(truncate(&long, limit).len() <= limit);
        }
        assert!(redact(&"x".repeat(MAX_TEXT + 1)).is_err());
        let mut deep = Value::Null;
        for _ in 0..34 {
            deep = Value::Array(vec![deep]);
        }
        assert!(recursive(&deep, &mut BTreeSet::new()).is_err());
        let oversized = Value::Array(vec![Value::String("x".repeat(MAX_TEXT / 2 + 1)); 2]);
        assert!(recursive(&oversized, &mut BTreeSet::new()).is_err());
    }
}
