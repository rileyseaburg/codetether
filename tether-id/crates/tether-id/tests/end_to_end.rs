//! End-to-end integration test exercising the complete SPIFFE -> SCIM -> OAuth 2.1 + DPoP -> OPA flow.

use ed25519_dalek::SigningKey;
use tether_id::oauth21::{
    DpopSigner, InMemoryReplayGuard, SpiffeTokenRequestBuilder,
};
use tether_id::scim::{
    AgentCryptoIdentity, InMemoryScimDirectory, ReconcileOutcome, ScimReconciler,
};
use tether_id::spiffe::{
    Audience, JwtSvidClaims, SpiffeId, SvidVerifier, TrustBundle, sign_jwt_svid,
};
use tether_id::verify::{
    ConfirmationClaim, IncomingRequest, OAuthAccessClaims, OAuthDpopConfig, RequestVerifier,
    sign_oauth_access_token,
};
use zeroize::Zeroizing;

#[test]
fn full_spiffe_scim_oauth21_dpop_to_opa_flow() {
    let now = 1_700_000_100;
    let realm_issuer = "https://auth.example.com/realms/agents";
    let token_endpoint = "https://auth.example.com/realms/agents/protocol/openid-connect/token";
    let api_origin = "https://api.example.com";

    // 1. SPIRE issues a short-lived JWT-SVID (no `iss` claim) for the agent workload.
    let spire_key = SigningKey::from_bytes(&[11u8; 32]);
    let mut spire_bundle = TrustBundle::new("codetether.io");
    spire_bundle.insert("spire-k1", spire_key.verifying_key());

    let spiffe_id =
        SpiffeId::k8s_service_account("codetether.io", "a2a-system", "codetether-worker").unwrap();
    let svid = sign_jwt_svid(
        &spire_key,
        "spire-k1",
        &JwtSvidClaims {
            sub: spiffe_id.uri().to_string(),
            aud: Audience::Single(realm_issuer.into()),
            exp: now + 300,
            iat: Some(now),
            nbf: None,
            iss: None,
            jti: Some("svid-001".into()),
        },
    )
    .unwrap();

    // 2. Agent generates its Ed25519 DPoP keypair and auto-registers its cryptographic identity via SCIM 2.0.
    let agent_key = SigningKey::from_bytes(&[22u8; 32]);
    let dpop_signer = DpopSigner::from_signing_key(agent_key.clone()).unwrap();
    let crypto_id = AgentCryptoIdentity::new(
        spiffe_id.clone(),
        "tenant-prod",
        "CodeTether Worker",
        &agent_key.verifying_key(),
    )
    .unwrap()
    .with_capabilities(vec!["boards:write".into(), "tasks:execute".into()]);

    let scim_dir = InMemoryScimDirectory::new();
    let reconciler = ScimReconciler::new(&scim_dir);
    let scim_user = match reconciler.reconcile(&crypto_id).unwrap() {
        ReconcileOutcome::Created(u) => u,
        other => panic!("expected Created, got {other:?}"),
    };
    assert_eq!(scim_user.agent.spiffe_id, spiffe_id.uri());
    assert_eq!(scim_user.agent.key_thumbprint, dpop_signer.jkt());

    // 3. Workload builds secretless OAuth 2.1 jwt-spiffe token exchange request + DPoP proof.
    let token_dpop = dpop_signer
        .create_proof("POST", token_endpoint, now, "dpop-tok-1", None, None)
        .unwrap();
    let exchange_req = SpiffeTokenRequestBuilder::new(token_endpoint, Zeroizing::new(svid.clone()))
        .unwrap()
        .scope("boards:write")
        .dpop_proof(token_dpop)
        .build();
    assert!(!exchange_req.form_body.contains("client_id="));

    // 4. Authorization Server verifies SPIFFE JWT-SVID and mints a DPoP-bound OAuth 2.1 access token.
    let svid_verifier = SvidVerifier::new(spire_bundle.clone(), realm_issuer);
    let verified_svid = svid_verifier.verify(&svid, now + 5).unwrap();
    assert_eq!(verified_svid.spiffe_id, spiffe_id);

    let idp_key = SigningKey::from_bytes(&[33u8; 32]);
    let mut idp_jwks = TrustBundle::new("idp");
    idp_jwks.insert("idp-k1", idp_key.verifying_key());

    let access_token = sign_oauth_access_token(
        &idp_key,
        "idp-k1",
        &OAuthAccessClaims {
            iss: realm_issuer.into(),
            sub: scim_user.id.clone().unwrap(),
            aud: Audience::Single("codetether-api".into()),
            exp: now + 300,
            iat: Some(now),
            cnf: Some(ConfirmationClaim {
                jkt: scim_user.agent.key_thumbprint.clone(),
            }),
            spiffe_id: Some(verified_svid.spiffe_id.uri().to_string()),
            tenant_id: Some(scim_user.agent.tenant_id.clone()),
            roles: scim_user.agent.roles.clone(),
        },
    )
    .unwrap();

    // 5. Agent calls Resource API with Authorization: DPoP <access_token> + DPoP: <proof>.
    let api_dpop = dpop_signer
        .create_proof(
            "POST",
            "https://api.example.com/v1/boards?debug=1",
            now + 10,
            "dpop-api-1",
            Some(&access_token),
            None,
        )
        .unwrap();

    let replay_guard = InMemoryReplayGuard::new();
    let verifier = RequestVerifier::new()
        .with_oauth_dpop(OAuthDpopConfig {
            issuer: realm_issuer.into(),
            audience: "codetether-api".into(),
            external_origin: api_origin.into(),
            jwks: idp_jwks,
            clock_skew_secs: 30,
        })
        .with_replay_guard(&replay_guard);

    let auth_header = format!("DPoP {access_token}");
    let principal = verifier
        .verify(
            &IncomingRequest {
                method: "POST",
                path: "/v1/boards",
                authorization: Some(&auth_header),
                dpop: Some(&api_dpop),
            },
            now + 12,
        )
        .unwrap();

    assert_eq!(principal.auth_source, "oauth21_dpop");
    assert_eq!(principal.tenant_id.as_deref(), Some("tenant-prod"));
    assert_eq!(principal.spiffe_id.as_ref(), Some(&spiffe_id));
    assert_eq!(principal.jkt.as_deref(), Some(dpop_signer.jkt()));

    // 6. Emit canonical OPA input JSON.
    let opa_input = principal.to_opa_input("boards:write", "board", "NEWBOARD");
    assert_eq!(opa_input["principal"]["spiffe_id"], spiffe_id.uri());
    assert_eq!(opa_input["action"], "boards:write");
    assert_eq!(opa_input["resource"]["tenant_id"], "tenant-prod");

    // 7. Replaying the same DPoP proof fails closed.
    let replay_attempt = verifier.verify(
        &IncomingRequest {
            method: "POST",
            path: "/v1/boards",
            authorization: Some(&auth_header),
            dpop: Some(&api_dpop),
        },
        now + 13,
    );
    assert!(replay_attempt.is_err());
}
