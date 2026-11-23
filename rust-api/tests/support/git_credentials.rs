use codetether_api::{
    git_credentials::{Binding, Error, Token},
    json::{self, Object, Value},
    timestamp::Timestamp,
    vault::{self, Store},
};
pub fn exercise(store: &Store) {
    exercise_import(store);
    exercise_forgejo_import(store);
    let now = Timestamp::from_value(&Value::String("2026-01-03T00:00:00Z".into())).unwrap();
    let url = "https://forgejo.example/owner/repo.git";
    let binding = Binding::new("tenant-a", "shared-workspace", url).unwrap();
    let other = Binding::new("tenant-b", "shared-workspace", url).unwrap();
    assert_ne!(binding.key(), other.key());
    assert!(!binding.key().contains("shared-workspace"));
    let Value::Object(request)=json::parse(r#"{"operation":"get","protocol":"https","host":"forgejo.example","path":"owner/repo.git"}"#).unwrap() else {panic!()};
    let token = |value| Token {
        value,
        kind: "pat",
        expires_at: None,
    };
    assert!(
        binding
            .read(store, &request, &now, || true)
            .unwrap()
            .is_none()
    );
    let first = binding
        .write(store, token("synthetic-first"), 0, || true)
        .unwrap();
    assert_eq!(first.number(), 1);
    assert!(matches!(
        binding.write(store, token("stale"), 0, || true),
        Err(Error::Vault(vault::Error::Rejected(400)))
    ));
    let Value::Object(material) = binding
        .read(store, &request, &now, || true)
        .unwrap()
        .unwrap()
        .into_value()
    else {
        panic!()
    };
    assert!(material.get("password") == Some(&Value::String("synthetic-first".into())));
    assert!(
        other
            .read(store, &request, &now, || true)
            .unwrap()
            .is_none()
    );
    let wrong = Binding::new(
        "tenant-a",
        "shared-workspace",
        "https://forgejo.example/other/repo.git",
    )
    .unwrap();
    let mut changed = request.clone();
    changed.insert("path".into(), Value::String("other/repo.git".into()));
    assert!(matches!(
        wrong.read(store, &changed, &now, || true),
        Err(Error::Forbidden)
    ));
    let mut calls = 0;
    assert!(
        binding
            .read(store, &request, &now, || {
                calls += 1;
                calls < 4
            })
            .is_err()
    );
    assert_eq!(calls, 4);
    // Revocation just before material delivery must also suppress the token.
    let mut calls = 0;
    assert!(matches!(
        binding.read(store, &request, &now, || {
            calls += 1;
            calls < 5
        }),
        Err(Error::Forbidden)
    ));
    assert_eq!(calls, 5);
    let second = binding
        .write(
            store,
            Token {
                value: "expired",
                kind: "oauth",
                expires_at: Some("2026-01-02T00:00:00Z"),
            },
            1,
            || true,
        )
        .unwrap();
    assert!(matches!(
        binding.read(store, &request, &now, || true),
        Err(Error::Expired)
    ));
    store.delete(&second, || true).unwrap();
    // Deleting the newest version must not expose the older still-live PAT.
    assert!(
        binding
            .read(store, &request, &now, || true)
            .unwrap()
            .is_none()
    );
    assert!(
        binding
            .write(store, token("bad\nheader"), 2, || true)
            .is_err()
    );
    assert!(binding.write(store, token("denied"), 2, || false).is_err());
    let other_version = other
        .write(store, token("other-tenant"), 0, || true)
        .unwrap();
    // Even a misplaced Vault record must pass the embedded ownership check.
    let forged = Object::from([
        ("tenant_id".into(), Value::String("tenant-a".into())),
        (
            "workspace_id".into(),
            Value::String("shared-workspace".into()),
        ),
        ("git_url".into(), Value::String(url.into())),
        ("token".into(), Value::String("misplaced".into())),
        ("token_type".into(), Value::String("pat".into())),
    ]);
    store
        .write(other.key(), &forged, other_version.number(), || true)
        .unwrap();
    assert!(matches!(
        other.read(store, &request, &now, || true),
        Err(Error::Forbidden)
    ));
}

fn exercise_import(store: &Store) {
    use codetether_api::git_credentials::import::{self, Import, Outcome};
    let url = "https://forgejo.example/owner/import.git";
    let legacy = Object::from([
        ("token".into(), Value::String("synthetic-import".into())),
        ("token_type".into(), Value::String("oauth".into())),
    ]);
    let first = store
        .write("codetether/git/import-workspace", &legacy, 0, || true)
        .unwrap();
    let source = first.reference();
    let request = |apply| Import {
        source_version: &source,
        tenant: "import-tenant",
        workspace: "import-workspace",
        git_url: url,
        apply,
    };
    let binding = Binding::new("import-tenant", "import-workspace", url).unwrap();
    assert!(import::run(store, request(true), || false).is_err());
    assert!(store.current(binding.key(), || true).unwrap().is_none());
    assert_eq!(
        import::run(store, request(false), || true).unwrap().outcome,
        Outcome::Preview
    );
    assert!(store.current(binding.key(), || true).unwrap().is_none());
    // A newer legacy record must not change the explicitly pinned import.
    let mut newer = legacy.clone();
    newer.insert("token".into(), Value::String("newer-not-imported".into()));
    store
        .write("codetether/git/import-workspace", &newer, 1, || true)
        .unwrap();
    let receipt = import::run(store, request(true), || true).unwrap();
    assert_eq!(receipt.outcome, Outcome::Imported);
    let version = store.resolve(&receipt.destination).unwrap();
    let saved = store.read(&version, || true).unwrap().unwrap();
    assert!(saved.data().get("token") == legacy.get("token"));
    assert!(saved.data().get("tenant_id") == Some(&Value::String("import-tenant".into())));
    assert_eq!(
        import::run(store, request(true), || true).unwrap().outcome,
        Outcome::AlreadyPresent
    );
    let wrong_source = store
        .version("codetether/git/other-workspace", 1)
        .unwrap()
        .reference();
    assert!(matches!(
        import::run(
            store,
            Import {
                source_version: &wrong_source,
                ..request(true)
            },
            || true
        ),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        import::run(
            store,
            Import {
                git_url: "https://forgejo.example/other/repo.git",
                ..request(true)
            },
            || true
        ),
        Err(Error::Vault(vault::Error::Rejected(409)))
    ));
    store.delete(&version, || true).unwrap();
    assert!(matches!(
        import::run(store, request(true), || true),
        Err(Error::Vault(vault::Error::Rejected(409)))
    ));
    assert!(store.read(&first, || true).unwrap().is_some());
    // Existing ownership metadata must match the explicit operator mapping.
    for (index, field) in ["tenant_id", "workspace_id", "git_url"].iter().enumerate() {
        let mut bad = legacy.clone();
        bad.insert((*field).into(), Value::String("wrong".into()));
        let v = store
            .write(
                "codetether/git/import-workspace",
                &bad,
                index as u64 + 2,
                || true,
            )
            .unwrap()
            .reference();
        assert!(matches!(
            import::run(
                store,
                Import {
                    source_version: &v,
                    ..request(false)
                },
                || true
            ),
            Err(Error::Forbidden)
        ));
    }
    for (index, kind) in ["github_app", "deploy_key"].iter().enumerate() {
        let mut bad = legacy.clone();
        bad.insert("token_type".into(), Value::String((*kind).into()));
        let v = store
            .write(
                "codetether/git/import-workspace",
                &bad,
                index as u64 + 5,
                || true,
            )
            .unwrap()
            .reference();
        assert!(matches!(
            import::run(
                store,
                Import {
                    source_version: &v,
                    ..request(false)
                },
                || true
            ),
            Err(Error::Invalid)
        ));
    }
}

fn exercise_forgejo_import(store: &Store) {
    use codetether_api::git_credentials::import::{self, Import, Outcome};
    let url = "https://forgejo.example/owner/migrated.git";
    let legacy = Object::from([
        (
            "token".into(),
            Value::String("synthetic-forgejo-token".into()),
        ),
        ("token_type".into(), Value::String("forgejo_pat".into())),
        ("git_url".into(), Value::String(url.into())),
    ]);
    let source = store
        .write("codetether/git/forgejo-import", &legacy, 0, || true)
        .unwrap()
        .reference();
    let request = |apply| Import {
        source_version: &source,
        tenant: "forgejo-tenant",
        workspace: "forgejo-import",
        git_url: url,
        apply,
    };
    let binding = Binding::new("forgejo-tenant", "forgejo-import", url).unwrap();
    assert_eq!(
        import::run(store, request(false), || true).unwrap().outcome,
        Outcome::Preview
    );
    assert!(store.current(binding.key(), || true).unwrap().is_none());
    assert!(matches!(
        import::run(
            store,
            Import {
                git_url: "https://other.example/owner/migrated.git",
                ..request(true)
            },
            || true
        ),
        Err(Error::Forbidden)
    ));
    let receipt = import::run(store, request(true), || true).unwrap();
    assert_eq!(receipt.outcome, Outcome::Imported);
    assert_eq!(
        import::run(store, request(true), || true).unwrap().outcome,
        Outcome::AlreadyPresent
    );
    let saved = store
        .read(&store.resolve(&receipt.destination).unwrap(), || true)
        .unwrap()
        .unwrap();
    assert!(saved.data().get("token_type") == Some(&Value::String("pat".into())));
    let original = store
        .read(&store.resolve(&source).unwrap(), || true)
        .unwrap()
        .unwrap();
    assert!(original.data() == &legacy);
    let Value::Object(helper) = json::parse(r#"{"operation":"get","protocol":"https","host":"forgejo.example","path":"owner/migrated.git"}"#).unwrap() else { panic!() };
    let now = Timestamp::from_value(&Value::String("2026-01-03T00:00:00Z".into())).unwrap();
    let Value::Object(material) = binding
        .read(store, &helper, &now, || true)
        .unwrap()
        .unwrap()
        .into_value()
    else {
        panic!()
    };
    assert!(material.get("password") == legacy.get("token"));
    assert!(material.get("token_type") == Some(&Value::String("pat".into())));
    let mut wrong = helper.clone();
    wrong.insert("host".into(), Value::String("other.example".into()));
    assert!(matches!(
        binding.read(store, &wrong, &now, || true),
        Err(Error::Forbidden)
    ));
    let foreign = Binding::new("other-tenant", "forgejo-import", url).unwrap();
    assert!(
        foreign
            .read(store, &helper, &now, || true)
            .unwrap()
            .is_none()
    );
}
