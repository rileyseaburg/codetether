use codetether_api::{
    forgejo::{
        client::Client,
        publisher::Error,
        review_capture::{Capture, Evidence},
    },
    http,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
};
const HEAD: &str = "1234567890123456789012345678901234567890";
const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
fn pr(head: &str, base: &str, extra: &str) -> String {
    format!(
        r#"{{"number":9,"state":"open","head":{{"sha":"{head}","ref":"work"}},"base":{{"sha":"{base}"}},"title":"Change","body":"Details","html_url":"https://forgejo.example/pr/9"{extra}}}"#
    )
}
fn capture(responses: Vec<(&str, String)>) -> Result<Capture, Error> {
    request(responses, false).map(|e| e.capture)
}
fn request(responses: Vec<(&str, String)>, complete: bool) -> Result<Evidence, Error> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "owner/repo", 7).unwrap();
    let responses: Vec<_> = responses
        .into_iter()
        .map(|(p, b)| (p.to_owned(), b))
        .collect();
    let server = thread::spawn(move || {
        for (path, body) in responses {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(request.target, path);
            assert_eq!(
                request.header_values("authorization").next(),
                Some(b"token synthetic".as_slice())
            );
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let result = if complete {
        client.capture_review_evidence(9, HEAD, || Ok(()))
    } else {
        client
            .capture_review_diff(9, HEAD, || Ok(()))
            .map(|capture| Evidence {
                capture,
                checks: vec![],
            })
    };
    server.join().unwrap();
    result
}
const PR: &str = "/api/v1/repos/owner/repo/pulls/9";
const DIFF: &str = "/api/v1/repos/owner/repo/pulls/9.diff";
#[test]
fn captures_large_diff_with_exact_coverage_and_head_binding() {
    let diff = "+安全 café\n".repeat(100000);
    assert!(diff.len() > 1024 * 1024);
    let c = capture(vec![
        (PR, pr(HEAD, BASE, "")),
        (DIFF, diff.clone()),
        (PR, pr(HEAD, BASE, "")),
    ])
    .unwrap();
    assert_eq!(c.diff_bytes, diff.len());
    assert_eq!(c.base_sha, BASE);
    assert_eq!(c.pull_request.head_sha, HEAD);
    assert_eq!(
        c.chunks.iter().map(|c| c.text.as_str()).collect::<String>(),
        diff
    );
    assert_eq!(
        c.diff_sha256,
        codetether_api::forgejo::review_evidence::digest(diff.as_bytes())
    );
}
#[test]
fn rejects_changed_head_or_base_after_download() {
    for (head, base) in [(BASE, BASE), (HEAD, HEAD)] {
        assert!(
            capture(vec![
                (PR, pr(HEAD, BASE, "")),
                (DIFF, "+change\n".into()),
                (PR, pr(head, base, ""))
            ])
            .is_err()
        );
    }
}
#[test]
fn refuses_drafts_and_stale_heads_before_download() {
    for row in [
        pr(HEAD, BASE, ",\"draft\":true"),
        pr(HEAD, BASE, ",\"work_in_progress\":true"),
        pr(BASE, BASE, ""),
        pr(HEAD, BASE, "").replace("Change", "WIP: Change"),
        pr(HEAD, BASE, "").replace("open", "closed"),
    ] {
        assert!(capture(vec![(PR, row)]).is_err());
    }
    let client = Client::new("127.0.0.1:1".parse().unwrap(), "synthetic", "owner/repo", 7).unwrap();
    assert!(matches!(
        client.capture_review_diff(9, HEAD, || Err(Error::Invalid)),
        Err(Error::Invalid)
    ));
}

#[test]
fn full_evidence_includes_ci_and_rechecks_head_after_status_capture() {
    let path = format!("/api/v1/repos/owner/repo/commits/{HEAD}/status?page=1&limit=50");
    for advanced in [false, true] {
        let result = request(
            vec![
                (PR, pr(HEAD, BASE, "")),
                (DIFF, "+change\n".into()),
                (PR, pr(HEAD, BASE, "")),
                (&path, r#"{"total_count":0,"sha":"","statuses":[]}"#.into()),
                (PR, pr(if advanced { BASE } else { HEAD }, BASE, "")),
            ],
            true,
        );
        if advanced {
            assert!(result.is_err());
        } else {
            let evidence = result.unwrap();
            let context = evidence.context("owner/repo");
            assert_eq!(
                context["head"],
                codetether_api::json::Value::String(HEAD.into())
            );
            assert_eq!(context["ci"], codetether_api::json::Value::Array(vec![]));
            assert_eq!(context["complete_diff_bytes"], 8u64.into());
        }
    }
}
