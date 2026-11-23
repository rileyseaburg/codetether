//! Bounded UTF-8 text-only multipart/form-data (RFC 7578). File uploads, duplicate
//! fields, transfer encodings, preambles and epilogues are explicitly rejected.
use std::collections::BTreeMap;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Malformed,
    TooLarge,
    Unsupported,
}
pub fn decode(content_type: &str, body: &[u8]) -> Result<BTreeMap<String, String>, Error> {
    if body.len() > super::MAX_BODY || content_type.len() > 1024 {
        return Err(Error::TooLarge);
    }
    let mut parameters = content_type.split(';');
    if !parameters
        .next()
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case("multipart/form-data")
    {
        return Err(Error::Unsupported);
    }
    let mut boundary = None;
    for parameter in parameters {
        let (key, value) = parameter.trim().split_once('=').ok_or(Error::Malformed)?;
        if !key.trim().eq_ignore_ascii_case("boundary") || boundary.is_some() {
            return Err(Error::Malformed);
        }
        boundary = Some(unquote(value.trim())?);
    }
    let boundary = boundary.ok_or(Error::Malformed)?;
    if boundary.is_empty()
        || boundary.len() > 70
        || boundary.ends_with(' ')
        || !boundary
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(&b))
    {
        return Err(Error::Malformed);
    }
    let body = std::str::from_utf8(body).map_err(|_| Error::Unsupported)?;
    let marker = format!("--{boundary}");
    let mut rest = body.strip_prefix(&marker).ok_or(Error::Malformed)?;
    let delimiter = format!("\r\n{marker}");
    let mut fields = BTreeMap::new();
    loop {
        if let Some(tail) = rest.strip_prefix("--") {
            if !tail.is_empty() && tail != "\r\n" {
                return Err(Error::Malformed);
            }
            return Ok(fields);
        }
        if fields.len() >= 32 {
            return Err(Error::TooLarge);
        }
        rest = rest.strip_prefix("\r\n").ok_or(Error::Malformed)?;
        let end = rest.find("\r\n\r\n").ok_or(Error::Malformed)?;
        if end > 8192 {
            return Err(Error::TooLarge);
        }
        let name = part_headers(&rest[..end])?;
        rest = &rest[end + 4..];
        let end = rest
            .match_indices(&delimiter)
            .find_map(|(i, _)| {
                let tail = &rest[i + delimiter.len()..];
                (tail.starts_with("\r\n") || tail.starts_with("--")).then_some(i)
            })
            .ok_or(Error::Malformed)?;
        if fields.insert(name, rest[..end].to_owned()).is_some() {
            return Err(Error::Malformed);
        }
        rest = &rest[end + delimiter.len()..];
    }
}
fn unquote(value: &str) -> Result<&str, Error> {
    if value.starts_with('"') {
        let value = value
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .ok_or(Error::Malformed)?;
        if value.contains(['"', '\\']) {
            return Err(Error::Malformed);
        }
        Ok(value)
    } else if value.is_empty() || !value.bytes().all(super::fields::token) {
        Err(Error::Malformed)
    } else {
        Ok(value)
    }
}
fn part_headers(headers: &str) -> Result<String, Error> {
    let mut name = None;
    let mut has_type = false;
    for (count, line) in headers.split("\r\n").enumerate() {
        if count >= 8 {
            return Err(Error::TooLarge);
        }
        let (header, value) = line.split_once(':').ok_or(Error::Malformed)?;
        if header.is_empty()
            || !header.bytes().all(super::fields::token)
            || value.chars().any(|c| c.is_control() && c != '\t')
        {
            return Err(Error::Malformed);
        }
        if header.eq_ignore_ascii_case("content-disposition") {
            if name.is_some() {
                return Err(Error::Malformed);
            }
            let mut parts = value.trim().split(';');
            if !parts
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("form-data")
            {
                return Err(Error::Malformed);
            }
            for parameter in parts {
                let (key, value) = parameter.trim().split_once('=').ok_or(Error::Malformed)?;
                if !key.trim().eq_ignore_ascii_case("name") {
                    return Err(Error::Unsupported);
                }
                if name.is_some() {
                    return Err(Error::Malformed);
                }
                let value = unquote(value.trim())?;
                if value.is_empty() || value.len() > 128 || !value.bytes().all(super::fields::token)
                {
                    return Err(Error::Malformed);
                }
                name = Some(value.to_owned());
            }
            if name.is_none() {
                return Err(Error::Malformed);
            }
        } else if header.eq_ignore_ascii_case("content-type") {
            if has_type {
                return Err(Error::Malformed);
            }
            has_type = true;
            let mut parts = value.trim().split(';');
            if !parts
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("text/plain")
            {
                return Err(Error::Unsupported);
            }
            let mut charset = false;
            for parameter in parts {
                let (key, value) = parameter.trim().split_once('=').ok_or(Error::Malformed)?;
                if charset || !key.trim().eq_ignore_ascii_case("charset") {
                    return Err(Error::Unsupported);
                }
                charset = true;
                if !unquote(value.trim())?.eq_ignore_ascii_case("utf-8") {
                    return Err(Error::Unsupported);
                }
            }
        } else {
            return Err(Error::Unsupported);
        }
    }
    name.ok_or(Error::Malformed)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn part(name: &str, value: &str) -> String {
        format!("--boundary\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
    }
    #[test]
    fn decodes_quoted_boundary_unicode_and_preserves_false_delimiters() {
        let body = format!(
            "{}{}--boundary--\r\n",
            part("subject", "Résumé"),
            part("text", "yes\r\n--boundary-extra\r\ncontinue")
        );
        let fields = decode(
            "multipart/form-data; boundary=\"boundary\"",
            body.as_bytes(),
        )
        .unwrap();
        assert_eq!(fields["subject"], "Résumé");
        assert_eq!(fields["text"], "yes\r\n--boundary-extra\r\ncontinue");
    }
    #[test]
    fn rejects_ambiguous_or_unsupported_parts() {
        let good = format!("{}--boundary--", part("text", "yes"));
        for body in [
            good.replace("--boundary--", ""),
            good.replace("name=\"text\"", "name=\"text\"; filename=\"x\""),
            good.replace("\r\n\r\n", "\r\nContent-Transfer-Encoding: base64\r\n\r\n"),
            good.replace(
                "\r\n\r\n",
                "\r\nContent-Type: text/plain; charset=latin1\r\n\r\n",
            ),
            format!("{}{}--boundary--", part("text", "yes"), part("text", "no")),
            format!("{good}epilogue"),
        ] {
            assert!(decode("multipart/form-data; boundary=boundary", body.as_bytes()).is_err());
        }
        assert!(
            decode(
                "multipart/form-data; boundary=a; boundary=b",
                good.as_bytes()
            )
            .is_err()
        );
        assert_eq!(
            decode(
                "multipart/form-data; boundary=a",
                &vec![b'x'; super::super::MAX_BODY + 1]
            ),
            Err(Error::TooLarge)
        );
        let many = format!(
            "{}--boundary--",
            (0..33)
                .map(|i| part(&format!("f{i}"), "v"))
                .collect::<String>()
        );
        assert_eq!(
            decode("multipart/form-data; boundary=boundary", many.as_bytes()),
            Err(Error::TooLarge)
        );
    }
}
