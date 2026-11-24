use super::*;
use crate::{
    github::mention::Mentions,
    hash,
    http::{Header, Request},
};
use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
    time::Instant,
};
const HEAD: &str = "0123456789012345678901234567890123456789";
fn event() -> Event {
    let body = format!(
        r#"{{"state":"failure","sha":"{HEAD}","repository":{{"full_name":"owner/repo"}}}}"#
    );
    let signature: String = hash::hmac(b"secret", body.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    super::super::status_event::verify(
        &Request {
            method: "POST".into(),
            target: "/v1/webhooks/forgejo".into(),
            headers: vec![
                Header {
                    name: "X-Forgejo-Event".into(),
                    value: b"status".to_vec(),
                },
                Header {
                    name: "X-Forgejo-Signature".into(),
                    value: signature.into_bytes(),
                },
            ],
            trailers: vec![],
            body: body.into_bytes(),
        },
        b"secret",
        &Mentions::new("codetether", ""),
    )
    .unwrap()
    .unwrap()
}
fn row(number: u64, head: &str) -> String {
    format!(
        r#"{{"number":{number},"state":"open","merged":false,"mergeable":true,"head":{{"sha":"{head}","ref":"fix/tests"}},"url":"https://untrusted.invalid/never-fetch"}}"#
    )
}
fn peer(pages: Vec<String>) -> (Client, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(
        listener.local_addr().unwrap(),
        "owner/repo",
        "synthetic-token",
    )
    .unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for body in pages {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing request");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut block = [0; 1024];
                let n = socket.read(&mut block).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&block[..n]);
            }
            requests.push(String::from_utf8(bytes).unwrap());
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        requests
    });
    (client, handle)
}
#[test]
fn searches_later_pages_then_rechecks_current_head_on_fixed_endpoint() {
    let first = format!(
        "[{}]",
        (1..=50)
            .map(|n| row(n, &"f".repeat(40)))
            .collect::<Vec<_>>()
            .join(",")
    );
    let target = row(91, HEAD);
    let (client, peer) = peer(vec![first, format!("[{target}]"), target]);
    let mut calls = 0;
    assert_eq!(
        client
            .resolve(&event(), || {
                calls += 1;
                Ok(())
            })
            .unwrap(),
        Some(Target {
            number: 91,
            head: HEAD.into(),
            branch: "fix/tests".into()
        })
    );
    assert_eq!(calls, 6);
    let requests = peer.join().unwrap();
    for (request, path) in requests.iter().zip([
        "/api/v1/repos/owner/repo/pulls?state=open&limit=50&page=1",
        "/api/v1/repos/owner/repo/pulls?state=open&limit=50&page=2",
        "/api/v1/repos/owner/repo/pulls/91",
    ]) {
        assert!(request.starts_with(&format!("GET {path} HTTP/1.1")));
        assert!(
            request
                .to_lowercase()
                .contains("authorization: token synthetic-token")
        );
        assert!(!request.contains("untrusted.invalid"));
    }
}
#[test]
fn rejects_multiple_matches_and_moved_closed_or_unmergeable_prs() {
    let (client, handle) = peer(vec![format!("[{},{}]", row(1, HEAD), row(2, HEAD))]);
    assert_eq!(client.resolve(&event(), || Ok(())), Err(Error::Ambiguous));
    handle.join().unwrap();
    for current in [
        row(1, &"f".repeat(40)),
        row(1, HEAD).replace("\"open\"", "\"closed\""),
        row(1, HEAD).replace("\"mergeable\":true", "\"mergeable\":false"),
        row(2, HEAD),
    ] {
        let (client, handle) = peer(vec![format!("[{}]", row(1, HEAD)), current]);
        assert_eq!(client.resolve(&event(), || Ok(())), Err(Error::Changed));
        handle.join().unwrap();
    }
}
#[test]
fn rejects_revocation_after_read_and_returns_none_for_complete_empty_search() {
    let (client, handle) = peer(vec!["[]".into()]);
    let mut calls = 0;
    assert_eq!(
        client.resolve(&event(), || {
            calls += 1;
            if calls == 2 {
                Err(Error::Forbidden)
            } else {
                Ok(())
            }
        }),
        Err(Error::Forbidden)
    );
    handle.join().unwrap();
    let (client, handle) = peer(vec!["[]".into()]);
    assert_eq!(client.resolve(&event(), || Ok(())), Ok(None));
    handle.join().unwrap();
    assert_eq!(
        client.resolve(&event(), || Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
}
#[test]
fn does_not_accept_an_incomplete_or_repeated_page_as_unique() {
    let full = format!(
        "[{}]",
        (1..=50)
            .map(|n| row(
                n,
                if n == 1 {
                    HEAD
                } else {
                    "ffffffffffffffffffffffffffffffffffffffff"
                }
            ))
            .collect::<Vec<_>>()
            .join(",")
    );
    let (client, handle) = peer(vec![full.clone(), full]);
    assert_eq!(client.resolve(&event(), || Ok(())), Err(Error::Changed));
    handle.join().unwrap();
}

#[test]
fn full_page_budget_does_not_return_an_early_candidate() {
    let pages = (0..20)
        .map(|page| {
            let rows = (1..=50)
                .map(|offset| {
                    let number = page * 50 + offset;
                    row(
                        number,
                        if number == 1 {
                            HEAD
                        } else {
                            "ffffffffffffffffffffffffffffffffffffffff"
                        },
                    )
                })
                .collect::<Vec<_>>();
            format!("[{}]", rows.join(","))
        })
        .collect();
    let (client, handle) = peer(pages);
    assert_eq!(client.resolve(&event(), || Ok(())), Err(Error::Limit));
    assert_eq!(handle.join().unwrap().len(), 20);
}

#[test]
fn repository_mismatch_is_rejected_before_authorization_or_network() {
    let client = Client::new("127.0.0.1:1".parse().unwrap(), "other/repo", "token").unwrap();
    assert_eq!(
        client.resolve(&event(), || panic!("unexpected authorization")),
        Err(Error::Forbidden)
    );
}

#[test]
fn stored_heads_are_validated_before_network_access() {
    let client = Client::new("127.0.0.1:1".parse().unwrap(), "owner/repo", "token").unwrap();
    for head in ["", "not-a-head", "gggggggggggggggggggggggggggggggggggggggg"] {
        assert_eq!(
            client.resolve_head("owner/repo", head, || panic!("unexpected authorization")),
            Err(Error::Invalid)
        );
    }
}
