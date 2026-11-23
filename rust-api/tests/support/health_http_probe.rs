use super::*;
use codetether_api::{
    health_probe::Targets,
    postgres::{execution_claim::Error, health_queue, usage},
};
pub fn exercise() {
    let db = Database::start_transport(true);
    let config = usage::Config {
        endpoint: db.endpoint(),
        password: None,
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    codetether_api::migrations::run(
        codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),
        &codetether_api::migrations::bundled(),
    )
    .unwrap();
    let mut connection = db.connect();
    connection
        .batch(
            r#"INSERT INTO tenants(id,realm_name) VALUES ('http-a','http-a'),('http-b','http-b');
        INSERT INTO health_checks(id,tenant_id,name,check_type,check_config,interval_seconds) VALUES
        ('http-ok','http-a','ok','http','{"url":"https://service.invalid/health"}',30),
        ('http-foreign','http-b','foreign','http','{"url":"https://service.invalid/health"}',30),
        ('http-no-target','http-a','blocked','http','{"url":"https://other.invalid/health"}',30);"#,
        )
        .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        }
    });
    let targets=Targets::parse(&format!(r#"[{{"tenant_id":"http-a","url":"https://service.invalid/health","address":"{address}","path":"/health"}}]"#)).unwrap();
    let now = codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
    let events = std::cell::RefCell::new(Vec::new());
    // Revocation after both evaluations must roll back every persisted status.
    let checks = std::cell::Cell::new(0);
    assert_eq!(
        health_queue::sweep_with_http(
            &config,
            "http-a",
            &now,
            10,
            Some(&targets),
            || {
                checks.set(checks.get() + 1);
                if checks.get() == 4 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            },
            |event| {
                events.borrow_mut().push(event.clone());
                Ok::<_, ()>(())
            }
        ),
        Err(Error::Forbidden)
    );
    assert!(events.borrow().is_empty());
    assert_eq!(
        connection
            .query(
                "SELECT count(*)::text FROM health_checks WHERE last_checked_at IS NOT NULL",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    let report = health_queue::sweep_with_http(
        &config,
        "http-a",
        &now,
        10,
        Some(&targets),
        || Ok(()),
        |event| {
            events.borrow_mut().push(event.clone());
            Ok::<_, ()>(())
        },
    )
    .unwrap();
    assert_eq!((report.healthy, report.failed), (1, 1));
    assert_eq!(events.borrow().len(), 2);
    assert_eq!(connection.query("SELECT count(*)::text FROM health_checks WHERE tenant_id='http-b' AND last_checked_at IS NOT NULL", &[]).unwrap().rows, vec![vec![Some("0".into())]]);
    assert_eq!(
        health_queue::sweep_with_http(
            &config,
            "http-a",
            &now,
            10,
            Some(&targets),
            || Ok(()),
            |_| Ok::<_, ()>(())
        )
        .unwrap(),
        health_queue::Report::default()
    );
    server.join().unwrap();
}
