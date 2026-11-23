use codetether_api::{
    forgejo::{client::Client, merge_observation::Observation, publisher::Error},
    http,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PR: &str = r#"{"number":9,"state":"open","merged":false,"mergeable":true,"head":{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","ref":"codetether/issue-3","repo":{"full_name":"org/repo"}},"base":{"ref":"main","sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}"#;
fn replies() -> Vec<(String, String)> {
    vec![
        ("/pulls/9".into(),PR.into()),
        ("".into(),r#"{"full_name":"org/repo","default_branch":"main","allow_merge_commits":true}"#.into()),
        (format!("/commits/{SHA}/status?page=1&limit=50"),format!(r#"{{"sha":"{SHA}","total_count":1,"statuses":[{{"id":1,"context":"CI","status":"success","description":"ok"}}]}}"#)),
        (format!("/commits/{SHA}/status?page=2&limit=50"),format!(r#"{{"sha":"{SHA}","total_count":1,"statuses":[]}}"#)),
        ("/agent/tasks/7".into(),r#"{"id":7,"issue_index":3,"operation":"fix","status":"completed","branch":"codetether/issue-3"}"#.into()),
        ("/pulls/9/reviews?page=1&limit=50".into(),r#"[{"id":2,"state":"APPROVED","user":{"id":4}}]"#.into()),
        ("/pulls/9/reviews?page=2&limit=50".into(),"[]".into()),
        ("/pulls/9".into(),PR.into()),
    ]
}
fn server(replies: Vec<(String, String)>) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "synthetic", "org/repo", 7).unwrap();
    let handle = thread::spawn(move || {
        for (path, body) in replies {
            let deadline = Instant::now() + Duration::from_secs(5);
            let socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing {path}");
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
            assert_eq!(request.method, "GET");
            assert_eq!(request.target, format!("/api/v1/repos/org/repo{path}"));
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, handle)
}
#[test]
fn observes_complete_status_and_review_scans_without_writing() {
    let (client, handle) = server(replies());
    let mut checks = 0;
    let result = client
        .observe_merge(9, 3, &["CI".into()], true, || {
            checks += 1;
            Ok(())
        })
        .unwrap();
    handle.join().unwrap();
    assert_eq!(checks, 8);
    let Observation::Eligible(plan) = result else {
        panic!()
    };
    assert_eq!(plan.head, SHA);
}
#[test]
fn refuses_head_base_and_mergeability_changes_during_observation() {
    for end in [
        PR.replace(SHA, &"c".repeat(40)),
        PR.replace(&"b".repeat(40), &"d".repeat(40)),
        PR.replace("\"mergeable\":true", "\"mergeable\":false"),
    ] {
        let mut rows = replies();
        rows[7].1 = end;
        let (client, handle) = server(rows);
        assert_eq!(
            client
                .observe_merge(9, 3, &["CI".into()], true, || Ok(()))
                .unwrap(),
            Observation::Ineligible("pr-changed")
        );
        handle.join().unwrap();
    }
}
#[test]
fn rejects_duplicate_reviews_and_rechecks_authorization_before_paging() {
    let mut rows = replies();
    rows[6].1 = rows[5].1.clone();
    rows.truncate(7);
    let (client, handle) = server(rows);
    assert!(matches!(
        client.observe_merge(9, 3, &["CI".into()], true, || Ok(())),
        Err(Error::Unavailable)
    ));
    handle.join().unwrap();
    let mut rows = replies();
    rows.truncate(5);
    let (client, handle) = server(rows);
    let mut checks = 0;
    assert!(matches!(
        client.observe_merge(9, 3, &["CI".into()], true, || {
            checks += 1;
            if checks == 6 {
                Err(Error::Unavailable)
            } else {
                Ok(())
            }
        }),
        Err(Error::Unavailable)
    ));
    handle.join().unwrap();
    assert_eq!(checks, 6);
}
