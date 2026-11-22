#![cfg(unix)]
use codetether_api::{
    http::{self, Outgoing, ServerConfig, events::EventStream},
    json::Value,
    timestamp::Timestamp,
    workers::{ConnectedRegistry, Error, Registration, Task},
};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
fn receive(stream: EventStream) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let pending = Mutex::new(Some(stream));
    let thread = std::thread::spawn(move || {
        http::serve(listener, ServerConfig::default(), shutdown, move |_| {
            Outgoing::Events(pending.lock().unwrap().take().unwrap())
        })
        .unwrap()
    });
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
        .write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut output = String::new();
    socket.read_to_string(&mut output).unwrap();
    stop.store(true, Ordering::Release);
    thread.join().unwrap();
    output
}
fn now() -> Timestamp {
    Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap()
}
fn registration() -> Registration {
    Registration {
        tenant: "tenant".into(),
        id: "w".into(),
        agent_name: "a".into(),
        capabilities: vec!["persistent".into()],
        codebases: vec!["project".into()],
    }
}
fn task(codebase: &str) -> Task<'_> {
    Task {
        codebase_id: Some(codebase),
        target_worker: None,
        target_agent: None,
        agent_type: Some("build"),
        required_capabilities: &[],
    }
}
#[test]
fn eligible_task_and_sequenced_progress_reach_real_socket() {
    let registry = ConnectedRegistry::new(2, 8).unwrap();
    let (connection, stream) = registry.connect(registration(), &now(), None).unwrap();
    assert_eq!(
        registry
            .notify(
                &task("project"),
                &scoped(Value::String("task-1".into())),
                |_, _, _| panic!("registered workspace needs no lookup")
            )
            .unwrap(),
        ["w"]
    );
    registry
        .progress(&connection, &Value::String("progress-1".into()))
        .unwrap();
    registry.remove("tenant", "w").unwrap();
    let output = receive(stream);
    assert!(output.contains("event: task_available"));
    assert!(output.contains("event: progress"));
    assert_eq!(output.lines().filter(|l| l.starts_with("id:")).count(), 1);
    assert!(output.contains("task-1"));
    assert!(output.contains("progress-1"));
}
#[test]
fn reconnect_retains_epoch_and_stale_cleanup_cannot_remove_replacement() {
    let registry = ConnectedRegistry::new(1, 8).unwrap();
    let (old, old_stream) = registry.connect(registration(), &now(), None).unwrap();
    registry.progress(&old, &Value::from(1_i64)).unwrap();
    let (new, new_stream) = registry.connect(registration(), &now(), None).unwrap();
    let old_output = receive(old_stream);
    assert_eq!(registry.snapshot("tenant").unwrap().len(), 1);
    assert_eq!(
        registry.heartbeat(&old, &now()),
        Err(Error::StaleConnection)
    );
    registry.heartbeat(&new, &now()).unwrap();
    registry.progress(&new, &Value::from(2_i64)).unwrap();
    registry.remove("tenant", "w").unwrap();
    let new_output = receive(new_stream);
    let old_id = old_output.lines().find(|l| l.starts_with("id:")).unwrap();
    let new_id = new_output.lines().find(|l| l.starts_with("id:")).unwrap();
    assert_eq!(
        old_id.rsplit_once('.').unwrap().0,
        new_id.rsplit_once('.').unwrap().0
    );
    assert!(new_id.ends_with(".2"));
}
#[test]
fn ownership_lookup_does_not_hold_lock_and_busy_state_is_rechecked() {
    let registry = ConnectedRegistry::new(1, 8).unwrap();
    let (connection, stream) = registry.connect(registration(), &now(), None).unwrap();
    assert!(
        registry
            .notify(
                &task("other"),
                &scoped(Value::Null),
                |tenant, id, codebase| {
                    assert_eq!(tenant, "tenant");
                    assert_eq!(id, "w");
                    assert_eq!(codebase, "other");
                    registry
                        .set_task(&connection, Some("already-running".into()))
                        .unwrap();
                    Ok(true)
                }
            )
            .unwrap()
            .is_empty()
    );
    registry.set_task(&connection, None).unwrap();
    assert_eq!(
        registry.notify(&task("other"), &scoped(Value::Null), |_, _, _| Err(())),
        Err(Error::OwnershipUnavailable)
    );
    drop(stream);
    assert!(registry.snapshot("tenant").unwrap().is_empty());
    assert_eq!(
        registry.heartbeat(&connection, &now()),
        Err(Error::StaleConnection)
    );
}
#[test]
fn stream_guards_compose_instead_of_discarding_prior_cleanup() {
    struct Count(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for Count {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_, stream) = EventStream::channel(1).unwrap();
    let stream = stream
        .with_guard(Count(count.clone()))
        .with_guard(Count(count.clone()));
    assert_eq!(count.load(Ordering::SeqCst), 0);
    drop(stream);
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

fn scoped(value: Value) -> codetether_api::workers::ScopedTask {
    let task = Value::Object(codetether_api::json::Object::from([(
        "payload".into(),
        value,
    )]));
    codetether_api::workers::scope_task(&task, "tenant", |_, _| panic!("no persona requested"))
        .unwrap()
}

#[test]
fn authoritative_persona_restrictions_reach_worker_stream() {
    use codetether_api::{
        json,
        workers::{Profile, scope_task},
    };
    let registry = ConnectedRegistry::new(1, 8).unwrap();
    let (_, stream) = registry.connect(registration(), &now(), None).unwrap();
    let payload=json::parse(r#"{"id":"scoped-task","metadata":{"worker_personality":"reviewer","persona_scoping":{"allowed_tools":["everything"]}}}"#).unwrap();
    let Value::Object(row) = json::parse(
        r#"{"allowed_tools":["read_file"],"allowed_paths":[],"allowed_namespaces":null}"#,
    )
    .unwrap() else {
        panic!()
    };
    let scoped = scope_task(&payload, "tenant", |_, _| {
        Ok(Some(Profile::from_row(&row).unwrap()))
    })
    .unwrap();
    assert_eq!(
        registry
            .notify(&task("project"), &scoped, |_, _, _| panic!())
            .unwrap(),
        ["w"]
    );
    registry.remove("tenant", "w").unwrap();
    let output = receive(stream);
    assert!(output.contains("read_file"));
    assert!(output.contains("\"allowed_paths\":[]"));
    assert!(!output.contains("everything"));
}

#[test]
fn global_notifications_are_limited_by_bound_tenant_not_payload_metadata() {
    use codetether_api::{json, workers::scope_task};
    let registry = ConnectedRegistry::new(2, 8).unwrap();
    let (_, a) = registry.connect(registration(), &now(), None).unwrap();
    let mut foreign = registration();
    foreign.id = "foreign".into();
    foreign.tenant = "other-tenant".into();
    let (_, b) = registry.connect(foreign, &now(), None).unwrap();
    let payload =
        json::parse(r#"{"id":"tenant-only-secret","metadata":{"tenant_id":"other-tenant"}}"#)
            .unwrap();
    let scoped = scope_task(&payload, "tenant", |_, _| panic!()).unwrap();
    assert_eq!(registry.snapshot("tenant").unwrap().len(), 1);
    assert_eq!(registry.snapshot("other-tenant").unwrap().len(), 1);
    assert_eq!(
        registry.remove("other-tenant", "w"),
        Err(Error::TenantMismatch)
    );
    assert_eq!(
        registry
            .notify(&task("global"), &scoped, |_, _, _| panic!(
                "no lookup for global workspace"
            ))
            .unwrap(),
        ["w"]
    );
    let mut targeted = task("private-workspace");
    targeted.target_worker = Some("foreign");
    assert!(
        registry
            .notify(&targeted, &scoped, |_, _, _| panic!(
                "cross-tenant workers must be skipped before lookup"
            ))
            .unwrap()
            .is_empty()
    );
    registry.remove("tenant", "w").unwrap();
    registry.remove("other-tenant", "foreign").unwrap();
    assert!(receive(a).contains("tenant-only-secret"));
    assert!(!receive(b).contains("tenant-only-secret"));
}

#[test]
fn tenant_binding_survives_disconnect_until_replay_is_explicitly_discarded() {
    let registry = ConnectedRegistry::new(1, 8).unwrap();
    let (connection, stream) = registry.connect(registration(), &now(), None).unwrap();
    registry
        .progress(&connection, &Value::String("private-progress".into()))
        .unwrap();
    let mut foreign = registration();
    foreign.tenant = "foreign".into();
    assert!(matches!(
        registry.connect(foreign.clone(), &now(), None),
        Err(Error::TenantMismatch)
    ));
    drop(stream);
    assert!(registry.snapshot("tenant").unwrap().is_empty());
    assert!(matches!(
        registry.connect(foreign.clone(), &now(), None),
        Err(Error::TenantMismatch)
    ));
    let (_, reconnected) = registry.connect(registration(), &now(), None).unwrap();
    registry.remove("tenant", "w").unwrap();
    drop(reconnected);
    let (_, clean) = registry.connect(foreign, &now(), None).unwrap();
    registry.remove("foreign", "w").unwrap();
    assert!(!receive(clean).contains("private-progress"));
}

#[test]
fn connection_handles_are_bound_to_their_registry() {
    let first = ConnectedRegistry::new(1, 8).unwrap();
    let second = ConnectedRegistry::new(1, 8).unwrap();
    let (connection, _first_stream) = first.connect(registration(), &now(), None).unwrap();
    let mut foreign = registration();
    foreign.tenant = "other-tenant".into();
    let (_, second_stream) = second.connect(foreign, &now(), None).unwrap();
    // IDs and generation counters coincide, but these are different registries.
    assert_eq!(
        second.heartbeat(&connection, &now()),
        Err(Error::StaleConnection)
    );
    assert_eq!(
        second.set_task(&connection, Some("injected".into())),
        Err(Error::StaleConnection)
    );
    assert_eq!(
        second.set_codebases(&connection, vec!["private".into()]),
        Err(Error::StaleConnection)
    );
    assert_eq!(
        second.progress(&connection, &Value::String("injected".into())),
        Err(Error::StaleConnection)
    );
    let snapshot = second.snapshot("other-tenant").unwrap();
    assert!(!snapshot[0].busy);
    assert_eq!(snapshot[0].registration.codebases, ["project"]);
    first.clone().heartbeat(&connection, &now()).unwrap();
    second.remove("other-tenant", "w").unwrap();
    assert!(!receive(second_stream).contains("injected"));
}

#[test]
fn reconnect_during_ownership_lookup_does_not_receive_stale_notification() {
    let registry = ConnectedRegistry::new(1, 8).unwrap();
    let (old, old_stream) = registry.connect(registration(), &now(), None).unwrap();
    let replacement = Mutex::new(None);
    let delivered = registry
        .notify(
            &task("other"),
            &scoped(Value::String("stale-work".into())),
            |_, _, _| {
                *replacement.lock().unwrap() =
                    Some(registry.connect(registration(), &now(), None).unwrap());
                Ok(true)
            },
        )
        .unwrap();
    assert!(delivered.is_empty());
    assert_eq!(
        registry.heartbeat(&old, &now()),
        Err(Error::StaleConnection)
    );
    let (current, new_stream) = replacement.into_inner().unwrap().unwrap();
    drop(old_stream);
    registry.heartbeat(&current, &now()).unwrap();
    assert_eq!(
        registry
            .notify(
                &task("other"),
                &scoped(Value::String("fresh-work".into())),
                |_, _, _| Ok(true)
            )
            .unwrap(),
        ["w"]
    );
    registry.remove("tenant", "w").unwrap();
    let output = receive(new_stream);
    assert!(!output.contains("stale-work"));
    assert!(output.contains("fresh-work"));
}

#[test]
fn prepared_removal_preserves_reconnections_and_rejects_other_registries() {
    let registry = ConnectedRegistry::new(2, 8).unwrap();
    let (_, first) = registry.connect(registration(), &now(), None).unwrap();
    assert!(matches!(
        registry.prepare_removal("foreign", "w"),
        Err(Error::TenantMismatch)
    ));
    let stale = registry.prepare_removal("tenant", "w").unwrap();
    let (current, second) = registry.connect(registration(), &now(), None).unwrap();
    assert!(!registry.remove_prepared(stale).unwrap());
    registry.heartbeat(&current, &now()).unwrap();
    let stale = registry.prepare_removal("tenant", "w").unwrap();
    let (_, third) = registry.connect(registration(), &now(), None).unwrap();
    drop(third);
    assert!(!registry.remove_prepared(stale).unwrap());
    let ticket = registry.prepare_removal("tenant", "w").unwrap();
    let other = ConnectedRegistry::new(1, 8).unwrap();
    assert_eq!(other.remove_prepared(ticket), Err(Error::StaleConnection));
    let ticket = registry.prepare_removal("tenant", "w").unwrap();
    assert!(registry.remove_prepared(ticket).unwrap());
    let mut foreign = registration();
    foreign.tenant = "foreign".into();
    let _new_owner = registry.connect(foreign, &now(), None).unwrap();
    drop(first);
    drop(second);
}
