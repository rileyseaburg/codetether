use codetether_api::{
    git_credentials::{Binding, Error, Token},
    json::{self, Object, Value},
    timestamp::Timestamp,
    vault::{self, Store},
};
pub fn exercise(store: &Store) {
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
