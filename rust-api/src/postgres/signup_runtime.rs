//! Explicit operator configuration for public signup; absent configuration disables it.
mod config;
mod instance;
pub mod worker;
use super::{
    signup_admission, tenant_provisioning_secrets::Services, tenant_signup_http,
    tenant_signup_stored::Realm, usage,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{Object, Value},
    policy::{Opa, Rule},
    tenant_signup::Plan,
    vault::{Store, Version},
};
struct Dns {
    config: crate::cloudflare::Config,
    client: LocalClient,
}
pub struct Settings {
    dns: Option<Dns>,
    instance: Option<instance::Instance>,
    vault: Store,
    keycloak: LocalClient,
    service_secret: Version,
    service_realm: String,
    service_client: String,
    domain: String,
    public_keycloak_origin: String,
    web_redirects: Vec<String>,
    web_origins: Vec<String>,
    mobile_redirects: Vec<String>,
    plans: Vec<Plan>,
    limit: u32,
}
fn failure(status: u16, detail: &str) -> Response {
    let mut r = Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    );
    r.headers.push(("Cache-Control".into(), "no-store".into()));
    r
}
pub fn handle(
    request: &Request,
    database: &usage::Config,
    opa: &Opa,
    settings: Option<&Settings>,
) -> Response {
    handle_with(request,database,settings,||handle_admitted(request,database,opa,settings.unwrap()))
}
pub(super) fn handle_with(request:&Request,database:&usage::Config,settings:Option<&Settings>,handler:impl FnOnce()->Response)->Response {
    let Some(s) = settings else {
        return failure(503, "signup_disabled");
    };
    let origins = request.header_values("origin").collect::<Vec<_>>();
    let origin = match origins.as_slice() {
        [] => None,
        [value] => match s.web_origins.iter().find(|o| o.as_bytes() == *value) {
            Some(origin) => Some(origin.as_str()),
            None => return failure(403, "signup_origin_not_allowed"),
        },
        _ => return failure(403, "signup_origin_not_allowed"),
    };
    if request.method == "OPTIONS" {
        let method = request
            .header_values("access-control-request-method")
            .collect::<Vec<_>>();
        let headers = request
            .header_values("access-control-request-headers")
            .collect::<Vec<_>>();
        let allowed_headers = headers.is_empty()
            || (headers.len() == 1
                && std::str::from_utf8(headers[0]).is_ok_and(|v| {
                    v.split(',').all(|h| {
                        ["content-type", "idempotency-key"]
                            .iter()
                            .any(|allowed| h.trim().eq_ignore_ascii_case(allowed))
                    })
                }));
        if origin.is_none() || method.as_slice() != [b"POST".as_slice()] || !allowed_headers {
            return failure(403, "signup_preflight_not_allowed");
        }
        return Response {
            status: 204,
            body: vec![],
            headers: vec![
                ("Access-Control-Allow-Origin".into(), origin.unwrap().into()),
                ("Access-Control-Allow-Methods".into(), "POST".into()),
                (
                    "Access-Control-Allow-Headers".into(),
                    "Content-Type, Idempotency-Key".into(),
                ),
                ("Access-Control-Max-Age".into(), "600".into()),
                (
                    "Vary".into(),
                    "Origin, Access-Control-Request-Method, Access-Control-Request-Headers".into(),
                ),
            ],
        };
    }
    let mut response=if request.method=="POST" {
        match signup_admission::admit(database,s.limit){
            Ok(true)=>handler(),
            Ok(false)=>{let mut r=failure(429,"signup_rate_limit_exceeded");r.headers.push(("Retry-After".into(),"60".into()));r},
            Err(_)=>failure(503,"signup_admission_unavailable"),
        }
    }else{handler()};
    response.headers.push(("Vary".into(), "Origin".into()));
    if let Some(origin) = origin {
        response
            .headers
            .push(("Access-Control-Allow-Origin".into(), origin.into()));
    }
    response
}
fn handle_admitted(
    request: &Request,
    database: &usage::Config,
    opa: &Opa,
    s: &Settings,
) -> Response {
    if matches!(request.path(), super::password_reset_http::PATH | super::password_reset_http::REQUEST_PATH) {
        return super::password_reset_http::handle(request, database, opa);
    }
    if request.path() == super::local_login::PATH {return super::local_login::from_env(request,database,opa);}
    if request.path()==super::local_registration::PATH {
        return match super::local_registration::translate(request) {
            Ok((adapted,email))=>super::local_registration::response(handle_signup(&adapted,database,opa,s),&email),
            Err(response)=>response,
        };
    }
    handle_signup(request,database,opa,s)
}
fn handle_signup(request:&Request,database:&usage::Config,opa:&Opa,s:&Settings)->Response {
    let redirects = s
        .web_redirects
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let origins = s.web_origins.iter().map(String::as_str).collect::<Vec<_>>();
    let mobile = s
        .mobile_redirects
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    tenant_signup_http::handle(
        request,
        Services {
            database,
            vault: &s.vault,
            keycloak: &s.keycloak,
            service_realm: &s.service_realm,
            service_client: &s.service_client,
            service_secret: &s.service_secret,
        },
        tenant_signup_http::Config {
            instance: s.instance.as_ref().map(instance::Instance::borrow),
            public_keycloak_origin: &s.public_keycloak_origin,
            dns: s.dns.as_ref().map(|d| super::tenant_signup_stored::Dns {
                config: &d.config,
                client: &d.client,
            }),
            realm: Realm {
                domain: &s.domain,
                web_redirects: &redirects,
                web_origins: &origins,
                mobile_redirects: &mobile,
            },
        },
        |attempt| {
            if !s.plans.contains(&attempt.input.plan) {
                return false;
            }
            let dns = match &s.dns {
                Some(d) => match d.config.intent(&attempt.slug, &attempt.tenant_id) {
                    Ok(v) => Value::Object(v),
                    Err(_) => return false,
                },
                None => Value::Null,
            };
            let instance = match &s.instance {
                Some(i) => match i.intent(attempt) {
                    Ok(v) => v,
                    Err(_) => return false,
                },
                None => Value::Null,
            };
            let input = Object::from([
                ("action".into(), Value::String("auth:register".into())),
                (
                    "user".into(),
                    Value::Object(Object::from([
                        ("user_id".into(), Value::String(String::new())),
                        ("tenant_id".into(), Value::Null),
                        ("roles".into(), Value::Array(vec![])),
                        ("scopes".into(), Value::Array(vec![])),
                        ("auth_source".into(), Value::String("public".into())),
                    ])),
                ),
                (
                    "resource".into(),
                    Value::Object(Object::from([
                        ("type".into(), Value::String("tenant_signup".into())),
                        ("id".into(), Value::String(attempt.operation_id.clone())),
                        (
                            "plan".into(),
                            Value::String(attempt.input.plan.as_str().into()),
                        ),
                        ("domain".into(), Value::String(s.domain.clone())),
                        ("dns".into(), dns),
                        ("instance".into(), instance),
                    ])),
                ),
            ]);
            opa.evaluate(Rule::Access, &input).unwrap_or(false)
        },
        |v| {
            // Store::read enforces this store's mount; bundle paths are generated by
            // the trusted intake service and checked against the retained operation.
            v == &s.service_secret
                || s.vault.resolve(&v.reference()).is_ok_and(|owned| {
                    owned.number() == 1 && owned.reference().contains("/data/signup-attempts/")
                })
        },
    )
}

impl Settings {
    pub fn has_instance(&self) -> bool { self.instance.is_some() }
}
