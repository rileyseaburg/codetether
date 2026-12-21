//! Live loopback HTTP integration tests for OAuth21TokenClient (including DPoP-Nonce retry),
//! ScimHttpClient, and JwksFetcher.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ed25519_dalek::SigningKey;
use reqwest::Client;
use serde_json::json;
use tether_id_http::{OAuth21TokenClient, ScimHttpClient, fetch_trust_bundle};
use tether_id_oauth21::{DpopSigner, InMemoryReplayGuard};
use tether_id_scim::{
    AgentCryptoIdentity, ReconcileOutcome, SCIM_AGENT_EXTENSION_SCHEMA, ScimAgentUser,
    ScimPatchRequest,
};
use tether_id_spiffe::{
    Audience, Ed25519Jwk, JwtSvidClaims, SpiffeId, SvidSource, TrustBundle, sign_jwt_svid,
};
use tether_id_verify::{
    ConfirmationClaim, IncomingRequest, OAuthAccessClaims, OAuthDpopConfig, RequestVerifier,
    sign_oauth_access_token,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use zeroize::Zeroizing;

struct StaticSvidSource(String);
impl SvidSource for StaticSvidSource {
    fn fetch_jwt_svid(&self) -> Result<Zeroizing<String>, tether_id_spiffe::Error> {
        Ok(Zeroizing::new(self.0.clone()))
    }
}

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> (String, String, HashMap<String, String>, String) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = socket.read(&mut tmp).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header_str.lines();
    let req_line = lines.next().unwrap();
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap().to_string();
    let path = parts.next().unwrap().to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = socket.read(&mut tmp).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[header_end..header_end + content_len]).to_string();
    (method, path, headers, body)
}

async fn write_http_response(
    socket: &mut tokio::net::TcpStream,
    status: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) {
    let mut resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str("\r\n");
    resp.push_str(body);
    socket.write_all(resp.as_bytes()).await.unwrap();
}

#[tokio::test]
async fn live_oauth21_dpop_nonce_retry_jwks_and_verify() {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");

    let spire_key = SigningKey::from_bytes(&[1u8; 32]);
    let idp_key = SigningKey::from_bytes(&[2u8; 32]);
    let agent_key = SigningKey::from_bytes(&[3u8; 32]);
    let dpop_signer = DpopSigner::from_signing_key(agent_key).unwrap();
    let agent_jkt = dpop_signer.jkt().to_string();

    let spiffe_id = SpiffeId::k8s_service_account("codetether.io", "dev", "worker-live").unwrap();
    let svid = sign_jwt_svid(
        &spire_key,
        "spire-1",
        &JwtSvidClaims {
            sub: spiffe_id.uri().to_string(),
            aud: Audience::Single(format!("{origin}/realms/agents")),
            exp: now + 300,
            iat: Some(now),
            nbf: None,
            iss: None,
            jti: Some("svid-live-1".into()),
        },
    )
    .unwrap();

    let idp_jwk = Ed25519Jwk::from_verifying_key(&idp_key.verifying_key(), Some("idp-1".into()));
    let jwks_json = serde_json::to_string(&json!({ "keys": [idp_jwk] })).unwrap();

    let origin_srv = origin.clone();
    let spiffe_srv = spiffe_id.uri().to_string();
    let jkt_srv = agent_jkt.clone();

    let server = tokio::spawn(async move {
        let mut token_attempts = 0u32;
        let replay = InMemoryReplayGuard::new();
        let mut bundle = TrustBundle::new("idp");
        bundle.insert("idp-1", idp_key.verifying_key());
        let verifier = RequestVerifier::new()
            .with_oauth_dpop(OAuthDpopConfig {
                issuer: format!("{origin_srv}/realms/agents"),
                audience: "codetether-api".into(),
                external_origin: origin_srv.clone(),
                jwks: bundle,
                clock_skew_secs: 30,
            })
            .with_replay_guard(&replay);

        // Expect 4 requests: JWKS, token #1 (nonce challenge), token #2 (success), protected API
        for _ in 0..4 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, headers, body) = read_http_request(&mut sock).await;
            match (method.as_str(), path.as_str()) {
                ("GET", "/keys") => {
                    write_http_response(&mut sock, "200 OK", &[], &jwks_json).await;
                }
                ("POST", "/token") => {
                    assert!(body.contains("grant_type=client_credentials"));
                    assert!(!body.contains("client_id="));
                    token_attempts += 1;
                    if token_attempts == 1 {
                        write_http_response(
                            &mut sock,
                            "400 Bad Request",
                            &[("DPoP-Nonce", "nonce-xyz-123")],
                            r#"{"error":"use_dpop_nonce"}"#,
                        )
                        .await;
                    } else {
                        let access = sign_oauth_access_token(
                            &idp_key,
                            "idp-1",
                            &OAuthAccessClaims {
                                iss: format!("{origin_srv}/realms/agents"),
                                sub: "scim-agent-1".into(),
                                aud: Audience::Single("codetether-api".into()),
                                exp: now + 300,
                                iat: Some(now),
                                cnf: Some(ConfirmationClaim {
                                    jkt: jkt_srv.clone(),
                                }),
                                spiffe_id: Some(spiffe_srv.clone()),
                                tenant_id: Some("tenant-live".into()),
                                roles: vec!["a2a-agent".into()],
                            },
                        )
                        .unwrap();
                        let resp_body = json!({
                            "access_token": access,
                            "token_type": "DPoP",
                            "expires_in": 300
                        })
                        .to_string();
                        write_http_response(&mut sock, "200 OK", &[], &resp_body).await;
                    }
                }
                ("POST", "/v1/boards") => {
                    let principal = verifier
                        .verify(
                            &IncomingRequest {
                                method: &method,
                                path: &path,
                                authorization: headers.get("authorization").map(String::as_str),
                                dpop: headers.get("dpop").map(String::as_str),
                            },
                            now,
                        )
                        .unwrap();
                    let out = principal.to_opa_input("boards:write", "board", "LIVE").to_string();
                    write_http_response(&mut sock, "200 OK", &[], &out).await;
                }
                other => panic!("unexpected request: {other:?}"),
            }
        }
    });

    let http = Client::new();
    let fetched = fetch_trust_bundle(&http, "idp", &format!("{origin}/keys"))
        .await
        .unwrap();
    assert!(fetched.get("idp-1").is_some());

    let token_client = OAuth21TokenClient::new(
        http.clone(),
        format!("{origin}/token"),
        StaticSvidSource(svid),
        dpop_signer,
    )
    .with_scopes(vec!["boards:write".into()]);

    let boards_url = format!("{origin}/v1/boards");
    let req = token_client
        .authorize_request(http.post(&boards_url), "POST", &boards_url)
        .await
        .unwrap();
    let resp = req.send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let opa: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(opa["principal"]["auth_source"], "oauth21_dpop");
    assert_eq!(opa["principal"]["tenant_id"], "tenant-live");

    server.await.unwrap();
}

#[tokio::test]
async fn live_scim_http_reconcile_create_and_rotate() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}/scim/v2");

    let store: Arc<Mutex<HashMap<String, ScimAgentUser>>> = Arc::new(Mutex::new(HashMap::new()));
    let store_srv = store.clone();

    let server = tokio::spawn(async move {
        // Expect 5 requests: GET(miss) + POST(create) + GET(hit/unchanged) + GET(hit) + PATCH(rotate)
        for _ in 0..5 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, body) = read_http_request(&mut sock).await;
            if method == "GET" && path.starts_with("/scim/v2/Users") {
                let list: Vec<ScimAgentUser> = store_srv.lock().unwrap().values().cloned().collect();
                let resp = json!({ "Resources": list }).to_string();
                write_http_response(&mut sock, "200 OK", &[], &resp).await;
            } else if method == "POST" && path == "/scim/v2/Users" {
                let mut user: ScimAgentUser = serde_json::from_str(&body).unwrap();
                user.id = Some("scim-1".into());
                store_srv.lock().unwrap().insert("scim-1".into(), user.clone());
                write_http_response(&mut sock, "201 Created", &[], &serde_json::to_string(&user).unwrap()).await;
            } else if method == "PATCH" && path == "/scim/v2/Users/scim-1" {
                let patch: ScimPatchRequest = serde_json::from_str(&body).unwrap();
                let resp_json = {
                    let mut guard = store_srv.lock().unwrap();
                    let user = guard.get_mut("scim-1").unwrap();
                    for op in patch.operations {
                        if op.path == SCIM_AGENT_EXTENSION_SCHEMA {
                            user.agent = serde_json::from_value(op.value).unwrap();
                        }
                    }
                    serde_json::to_string(user).unwrap()
                };
                write_http_response(&mut sock, "200 OK", &[], &resp_json).await;
            } else {
                panic!("unexpected SCIM request: {method} {path}");
            }
        }
    });

    let scim = ScimHttpClient::new(Client::new(), base_url).with_bearer_token("scim-admin");
    let spiffe_id = SpiffeId::k8s_service_account("codetether.io", "dev", "worker-scim").unwrap();
    let k1 = SigningKey::from_bytes(&[4u8; 32]);
    let id1 = AgentCryptoIdentity::new(spiffe_id.clone(), "tenant-1", "Worker SCIM", &k1.verifying_key()).unwrap();

    assert!(matches!(scim.reconcile(&id1).await.unwrap(), ReconcileOutcome::Created(_)));
    assert!(matches!(scim.reconcile(&id1).await.unwrap(), ReconcileOutcome::Unchanged(_)));

    let k2 = SigningKey::from_bytes(&[5u8; 32]);
    let id2 = AgentCryptoIdentity::new(spiffe_id, "tenant-1", "Worker SCIM", &k2.verifying_key()).unwrap();
    let updated = match scim.reconcile(&id2).await.unwrap() {
        ReconcileOutcome::Updated(u) => u,
        other => panic!("expected Updated, got {other:?}"),
    };
    assert_eq!(updated.agent.key_thumbprint, id2.jkt);

    server.await.unwrap();
}
