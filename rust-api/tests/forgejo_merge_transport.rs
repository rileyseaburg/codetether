use codetether_api::{
    forgejo::{client::Client, merge_transport::State, publisher::Error},
    http,
    json::{self, Value},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MERGED: &str = r#"{"number":9,"state":"closed","merged":true,"head":{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","repo":{"full_name":"org/repo"}},"merge_commit_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","html_url":"https://forgejo.example/org/repo/pulls/9"}"#;
fn server(replies: Vec<(&'static str, u16, String)>) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "org/repo", 7).unwrap();
    let handle = thread::spawn(move || {
        for (method, status, body) in replies {
            let deadline = Instant::now() + Duration::from_secs(5);
            let socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing {method}");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, method);
            assert_eq!(
                request.target,
                if method == "POST" {
                    "/api/v1/repos/org/repo/pulls/9/merge"
                } else {
                    "/api/v1/repos/org/repo/pulls/9"
                }
            );
            if method == "POST" {
                let Value::Object(body) =
                    json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
                else {
                    panic!()
                };
                assert_eq!(body.len(), 5);
                assert_eq!(
                    body.get("head_commit_id"),
                    Some(&Value::String(HEAD.into()))
                );
                assert_eq!(body.get("Do"), Some(&Value::String("merge".into())));
                for key in [
                    "force_merge",
                    "merge_when_checks_succeed",
                    "delete_branch_after_merge",
                ] {
                    assert_eq!(body.get(key), Some(&Value::Bool(false)));
                }
            }
            if status != 0 {
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        }
    });
    (client, handle)
}
#[test]
fn merge_requires_exact_head_readback_after_one_guarded_post() {
    let (client, handle) = server(vec![
        ("POST", 200, String::new()),
        ("GET", 200, MERGED.into()),
    ]);
    let mut checks = 0;
    let receipt = client
        .submit_merge(9, HEAD, || {
            checks += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(receipt.head, HEAD);
    assert_eq!(receipt.merge_commit, "b".repeat(40));
    assert_eq!(checks, 2);
    handle.join().unwrap();
}
#[test]
fn ambiguous_responses_never_trigger_a_second_post() {
    for status in [0, 409, 500, 201] {
        let (client, handle) = server(vec![("POST", status, String::new())]);
        assert!(matches!(
            client.submit_merge(9, HEAD, || Ok(())),
            Err(Error::OutcomeUnknown)
        ));
        handle.join().unwrap();
    }
    for body in [
        MERGED.replace(HEAD, &"c".repeat(40)),
        MERGED.replace("org/repo", "fork/repo"),
        MERGED.replace("\"merged\":true", "\"merged\":false"),
        MERGED.replace(&"b".repeat(40), "bad"),
    ] {
        let (client, handle) = server(vec![("POST", 200, String::new()), ("GET", 200, body)]);
        assert!(matches!(
            client.submit_merge(9, HEAD, || Ok(())),
            Err(Error::OutcomeUnknown)
        ));
        handle.join().unwrap();
    }
    let (client, handle) = server(vec![("POST", 200, String::new())]);
    let mut calls = 0;
    assert!(matches!(
        client.submit_merge(9, HEAD, || {
            calls += 1;
            if calls == 2 {
                Err(Error::Unavailable)
            } else {
                Ok(())
            }
        }),
        Err(Error::OutcomeUnknown)
    ));
    handle.join().unwrap();
}
#[test]
fn reconciliation_reads_do_not_submit_and_distinguish_open_and_closed() {
    for (body, expected) in [
        (
            MERGED.replace("\"merged\":true", "\"merged\":false"),
            State::Closed,
        ),
        (
            MERGED
                .replace("\"merged\":true", "\"merged\":false")
                .replace("\"closed\"", "\"open\""),
            State::Open,
        ),
    ] {
        let (client, handle) = server(vec![("GET", 200, body)]);
        assert_eq!(
            client.observe_merge_result(9, HEAD, || Ok(())).unwrap(),
            expected
        );
        handle.join().unwrap();
    }
    let (client, handle) = server(vec![]);
    assert!(matches!(
        client.submit_merge(9, HEAD, || Err(Error::Unavailable)),
        Err(Error::Unavailable)
    ));
    handle.join().unwrap();
}
