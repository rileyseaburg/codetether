use codetether_api::{
    forgejo::related_pr::{Candidate, Client, Error},
    http,
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
const TITLE: &str = "[ERROR] app: renderer cache invalidation loses pending updates";
fn candidate(number: u64, issue: u64) -> String {
    format!(
        r#"{{"number":{number},"title":"Fix #{issue}: {TITLE}","head":{{"ref":"codetether/issue-{issue}","sha":"{}"}}}}"#,
        "a".repeat(40)
    )
}
fn full_page() -> String {
    format!(
        "[{}]",
        vec![r#"{"head":{"ref":"human/manual"}}"#; 50].join(",")
    )
}
fn run(pages: Vec<(u16, String)>) -> Result<Option<Candidate>, Error> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(listener.local_addr().unwrap(), "owner/repo", "synthetic").unwrap();
    let expected = pages.len() * 2;
    let server = thread::spawn(move || {
        for (index, (status, body)) in pages.into_iter().enumerate() {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(
                request.target,
                format!(
                    "/api/v1/repos/owner/repo/pulls?state=open&limit=50&page={}",
                    index + 1
                )
            );
            assert_eq!(
                request.header_values("authorization").next(),
                Some(b"token synthetic".as_slice())
            );
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut checks = 0;
    let result = client.find(99, TITLE, || {
        checks += 1;
        Ok(())
    });
    server.join().unwrap();
    assert_eq!(checks, expected);
    result
}
#[test]
fn searches_complete_pages_and_selects_oldest_matching_automation_pr() {
    let found = run(vec![
        (200, full_page()),
        (200, format!("[{},{}]", candidate(12, 11), candidate(7, 6))),
    ])
    .unwrap()
    .unwrap();
    assert_eq!(found.number, 7);
    assert_eq!(found.issue, 6);
    assert_eq!(found.branch, "codetether/issue-6");
    assert_eq!(found.head_sha, "a".repeat(40));
    assert_eq!(
        run(vec![(
            200,
            format!("[{},{}]", candidate(7, 6), candidate(100, 99))
        )]),
        Ok(None)
    );
}
#[test]
fn incomplete_listing_never_selects_a_partial_winner() {
    assert_eq!(
        run(vec![(200, r#"[{"state":"unknown"}]"#.into())]),
        Err(Error::Invalid)
    );
    assert_eq!(
        run(vec![(200, r#"[{"merged":"false"}]"#.into())]),
        Err(Error::Invalid)
    );

    let mut rows = vec![candidate(7, 6)];
    rows.extend(vec![r#"{"head":{"ref":"human/manual"}}"#.into(); 49]);
    let first = format!("[{}]", rows.join(","));
    assert_eq!(
        run(vec![(200, first.clone()), (503, "{}".into())]),
        Err(Error::Unavailable)
    );
    let mut pages = vec![(200, first)];
    pages.extend(vec![(200, full_page()); 19]);
    assert_eq!(run(pages), Err(Error::Limit));
    assert_eq!(run(vec![(200, "{}".into())]), Err(Error::Unavailable));
    assert_eq!(
        run(vec![(
            200,
            format!("[{}]", candidate(7, 6).replace(&"a".repeat(40), "HEAD"))
        )]),
        Err(Error::Invalid)
    );
}
#[test]
fn generic_titles_and_denied_access_do_not_connect() {
    let client = Client::new("127.0.0.1:1".parse().unwrap(), "owner/repo", "synthetic").unwrap();
    assert_eq!(
        client.find(99, "error warning timestamp", || panic!()),
        Ok(None)
    );
    assert_eq!(
        client.find(99, TITLE, || Err(Error::Forbidden)),
        Err(Error::Forbidden)
    );
    assert_eq!(client.find(0, TITLE, || panic!()), Err(Error::Invalid));
    assert!(Client::new("192.0.2.1:80".parse().unwrap(), "owner/repo", "synthetic").is_err());
}
