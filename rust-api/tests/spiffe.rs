use codetether_api::{
    identity::spiffe::{Error, SpiffeId, TrustedBundle},
    json::{self, Value},
};

#[test]
fn spiffe_ids_preserve_path_case_and_reject_ambiguous_uris() {
    for uri in [
        "spiffe://example.org",
        "spiffe://example.org/Tenant/a-_.b",
        "SPIFFE://EXAMPLE.ORG/Tenant",
    ] {
        let id = SpiffeId::parse(uri).unwrap();
        assert_eq!(id.trust_domain(), "example.org");
        assert!(id.uri().starts_with("spiffe://example.org"));
    }
    for uri in [
        "spiffe://",
        "spiffe://example.org/",
        "spiffe://example.org/a//b",
        "spiffe://example.org/a/./b",
        "spiffe://example.org/a/../b",
        "spiffe://example.org/a%2Fb",
        "spiffe://user@example.org/a",
        "spiffe://example.org:443/a",
        "spiffe://[::1]/a",
        "spiffe://example.org/a?x=1",
        "spiffe://example.org/a#b",
        "spiffe://example.org/a b",
        "spiffe://example.org/é",
        "https://example.org/a",
    ] {
        assert!(SpiffeId::parse(uri).is_err(), "{uri}");
    }
    let prefix = "spiffe://example.org/";
    assert!(SpiffeId::parse(&format!("{prefix}{}", "a".repeat(2048 - prefix.len()))).is_ok());
    assert!(SpiffeId::parse(&format!("{prefix}{}", "a".repeat(2049 - prefix.len()))).is_err());
    assert!(SpiffeId::parse(&format!("spiffe://{}", "a".repeat(255))).is_ok());
    assert!(SpiffeId::parse(&format!("spiffe://{}", "a".repeat(256))).is_err());
    assert_eq!(
        SpiffeId::parse("SPIFFE://EXAMPLE.ORG/Tenant")
            .unwrap()
            .path(),
        "/Tenant"
    );
}

#[test]
fn signed_svids_require_the_bound_domain_audience_time_and_header_profile() {
    let Value::Object(fixture) = json::parse(include_str!("fixtures/spiffe-rs256.json")).unwrap()
    else {
        panic!()
    };
    let bundle = json::encode(&fixture["bundle"]);
    let trusted = TrustedBundle::new("example.org", "a2a-server", None, &bundle, 2500).unwrap();
    let Value::Object(tokens) = &fixture["tokens"] else {
        panic!()
    };
    for (name, token) in tokens.iter() {
        let Value::String(token) = token else {
            panic!()
        };
        let result = trusted.verify(token, 1000);
        if matches!(
            name.as_str(),
            "valid" | "no_kid" | "jwt" | "jose" | "aud_list" | "issuer"
        ) {
            let result = result.unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(
                result.id().uri(),
                "spiffe://example.org/tenant/t1/worker/build"
            );
        } else {
            assert!(result.is_err(), "accepted {name}");
        }
    }
    let Value::String(valid) = &tokens["valid"] else {
        panic!()
    };
    assert!(matches!(
        trusted.verify(valid, 2500),
        Err(Error::ExpiredBundle)
    ));
    assert!(trusted.verify(&valid.replacen(".", ".A", 1), 1000).is_err());
    let other = TrustedBundle::new("other.org", "a2a-server", None, &bundle, 2500).unwrap();
    assert!(matches!(other.verify(valid, 1000), Err(Error::Identity)));
    let issuer = TrustedBundle::new(
        "example.org",
        "a2a-server",
        Some("configured-issuer".into()),
        &bundle,
        2500,
    )
    .unwrap();
    assert!(issuer.verify(valid, 1000).is_err());
    let Value::String(token) = &tokens["issuer"] else {
        panic!()
    };
    assert!(issuer.verify(token, 1000).is_ok());
    // Ordinary OIDC keys may never stand in for JWT-SVID trust roots.
    assert!(
        TrustedBundle::new(
            "example.org",
            "a2a-server",
            None,
            &bundle.replace("jwt-svid", "sig"),
            2500
        )
        .is_err()
    );
    assert!(
        TrustedBundle::new(
            "example.org",
            "a2a-server",
            None,
            &bundle.replace("previous", "active"),
            2500
        )
        .is_err()
    );
    for domain in ["", "example.org/path", "example.org:443"] {
        assert!(TrustedBundle::new(domain, "a2a-server", None, &bundle, 2500).is_err());
    }
}

#[test]
fn file_bundle_rotation_removes_old_keys_without_extending_trust() {
    use codetether_api::identity::spiffe_bundle_file::BundleFile;
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let directory = Temp(
        std::env::temp_dir().join(format!(
            "ct-spiffe-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )),
    );
    fs::create_dir(&directory.0).unwrap();
    let path = directory.0.join("bundle.json");
    let fixture = |raw| {
        let Value::Object(value) = json::parse(raw).unwrap() else {
            panic!()
        };
        value
    };
    let old = fixture(include_str!("fixtures/spiffe-rs256.json"));
    let new = fixture(include_str!("fixtures/spiffe-http.json"));
    let token = |value: &codetether_api::json::Object| {
        let Value::Object(tokens) = &value["tokens"] else {
            panic!()
        };
        let Value::String(token) = &tokens["valid"] else {
            panic!()
        };
        token.clone()
    };
    let rotate = |value: &Value| {
        let next = directory.0.join("next.json");
        fs::write(&next, json::encode(value)).unwrap();
        fs::rename(next, &path).unwrap();
    };
    rotate(&old["bundle"]);
    let source = BundleFile::new(
        path.clone(),
        "example.org".into(),
        "a2a-server".into(),
        None,
        2500,
    )
    .unwrap();
    assert!(source.verify(&token(&old), 1000).is_ok());
    assert!(source.verify(&token(&new), 1000).is_err());
    rotate(&new["bundle"]);
    assert!(source.verify(&token(&old), 1000).is_err());
    assert!(source.verify(&token(&new), 1000).is_ok());
    assert!(matches!(
        source.verify(&token(&new), 2500),
        Err(Error::ExpiredBundle)
    ));
    fs::write(&path, "{").unwrap();
    assert!(matches!(
        source.verify(&token(&new), 1000),
        Err(Error::Configuration)
    ));
    fs::write(&path, vec![b'x'; 262145]).unwrap();
    assert!(matches!(
        source.verify(&token(&new), 1000),
        Err(Error::BundleUnavailable)
    ));
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        source.verify(&token(&new), 1000),
        Err(Error::BundleUnavailable)
    ));
    rotate(&old["bundle"]);
    assert!(source.verify(&token(&old), 1000).is_ok());
    assert!(
        BundleFile::new(
            "relative".into(),
            "example.org".into(),
            "a2a-server".into(),
            None,
            2500
        )
        .is_err()
    );
}
