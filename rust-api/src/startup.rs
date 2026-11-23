//! Executable configuration for the shared application runtime.
use codetether_api::{
    identity::keycloak_verify::TrustedIssuer,
    json::{Object, Value},
    policy::{Opa, input::RoleConfig},
    postgres::{
        conversation_runtime::{McpConfig, Runtime},
        keycloak_auth::KeycloakAuthentication,
        usage::Config,
    },
};
use std::{path::Path, sync::Arc};

struct CronReconciliation {
    token: std::path::PathBuf,
    options: codetether_api::postgres::cron_reconcile_worker::Options,
    cluster: codetether_api::cron::cluster_http::LocalCluster,
}

struct Billing {
    token: std::path::PathBuf,
    stripe: codetether_api::http::client::LocalClient,
    cluster: Option<codetether_api::http::client::LocalClient>,
    marketing: Option<codetether_api::http::client::LocalClient>,
    options: codetether_api::postgres::billing_worker::Options,
}

struct FunnelSnapshots {
    token: std::path::PathBuf,
    client: codetether_api::http::client::LocalClient,
    options: codetether_api::postgres::funnel_worker::Options,
}

struct MarketingAutomation {
    token: std::path::PathBuf,
    actions: codetether_api::marketing::http::Actions,
    options: codetether_api::postgres::marketing_worker::Options,
}

struct KnativeCleanup {
    token: std::path::PathBuf,
    gateway: codetether_api::http::client::LocalClient,
    options: codetether_api::postgres::knative_cleanup_worker::Options,
}

struct TenantReconciliation {
    token: std::path::PathBuf,
    options: codetether_api::postgres::signup_runtime::worker::Options,
}
pub struct Application {
    password_reset: Option<codetether_api::postgres::password_reset_worker::config::Settings>,
    tenant_reconciliation: Option<TenantReconciliation>,
    signup: Option<codetether_api::postgres::signup_runtime::Settings>,
    registry: Option<codetether_api::redis::Client>,
    reaper:Option<(std::path::PathBuf,codetether_api::postgres::reaper_worker::Options)>,
    cleanup: Option<KnativeCleanup>,
    local_agent: Option<codetether_api::postgres::agent_runtime_config::Settings>,
    marketing_loop: Option<(String,codetether_api::postgres::marketing_loop::Options)>,
    marketing_automation: Option<MarketingAutomation>,
    tenant_billing: Option<codetether_api::http::client::LocalClient>,
    billing_portal: Option<codetether_api::postgres::billing_portal_http::Config>,
    billing: Option<Billing>,
    funnel: Option<FunnelSnapshots>,
    reconciliation: Option<CronReconciliation>,
    issuer: TrustedIssuer,
    spiffe: Option<codetether_api::identity::spiffe_bundle_file::BundleFile>,
    roles: RoleConfig,
    opa: Opa,
    cronjobs: Option<(std::path::PathBuf, Vec<String>)>,
    events: Option<(std::path::PathBuf, Vec<String>)>,
    ralph: Option<(std::path::PathBuf, Vec<String>)>,
    cron: Option<(std::path::PathBuf, Vec<String>)>,
    loops: Option<(std::path::PathBuf, Vec<String>)>,
    loop_options: codetether_api::postgres::loop_worker::Options,
    recovery: Option<std::path::PathBuf>,
    health: Option<(
        std::path::PathBuf,
        Vec<String>,
        codetether_api::redis::Client,
    )>,
}
fn required(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{name} is required for API startup"))
}
fn optional(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(format!("invalid {name}")),
    }
}
impl Application {
    pub fn load() -> Result<Self, String> {
        let issuer = required("KEYCLOAK_ISSUER")?;
        let realm = required("KEYCLOAK_REALM")?;
        let audiences = required("KEYCLOAK_AUDIENCE")?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let path = required("CODETETHER_JWKS_FILE")?;
        let valid_until = required("CODETETHER_JWKS_VALID_UNTIL")?
            .parse::<i64>()
            .map_err(|_| "invalid CODETETHER_JWKS_VALID_UNTIL")?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "server clock unavailable")?
            .as_secs();
        if valid_until <= 0 || valid_until as u64 <= now {
            return Err("trusted JWKS snapshot has expired".into());
        }
        let issuer =
            TrustedIssuer::from_file(issuer, realm, audiences, Path::new(&path), valid_until)
                .map_err(|_| "invalid or unavailable trusted Keycloak key configuration")?;
        let spiffe = if let Some(path) = optional("SPIFFE_BUNDLE_FILE")? {
            let deadline = required("SPIFFE_BUNDLE_VALID_UNTIL")?
                .parse::<i64>()
                .map_err(|_| "invalid SPIFFE_BUNDLE_VALID_UNTIL")?;
            if deadline <= 0 || deadline as u64 <= now {
                return Err("trusted SPIFFE bundle has expired".into());
            }
            Some(
                codetether_api::identity::spiffe_bundle_file::BundleFile::new(
                    path.into(),
                    required("SPIFFE_TRUST_DOMAIN")?,
                    required("SPIFFE_AUDIENCE")?,
                    optional("SPIFFE_ISSUER")?,
                    deadline,
                )
                .map_err(|_| "invalid SPIFFE bundle configuration")?,
            )
        } else {
            None
        };
        let roles = RoleConfig::load(
            Path::new(&required("CODETETHER_POLICY_DATA_FILE")?),
            "editor".into(),
            "editor".into(),
        )
        .map_err(|_| "invalid or unavailable policy role data")?;
        let address = std::env::var("OPA_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:8181".into())
            .parse()
            .map_err(|_| "invalid OPA_ADDR")?;
        let opa = Opa::new(address).map_err(|_| "OPA_ADDR must be a local address")?;
        let cronjob_scope = optional("CODETETHER_CRONJOB_WORKSPACES")?;
        let ralph_scope = optional("CODETETHER_RALPH_WORKSPACES")?;
        let cron_scope = optional("CODETETHER_CRON_WORKSPACES")?;
        let health_scope = optional("CODETETHER_HEALTH_WORKSPACES")?;
        let event_scope = optional("CODETETHER_EVENT_WORKSPACES")?;
        let loop_scope = optional("CODETETHER_LOOP_WORKSPACES")?;
        let token = optional("CODETETHER_SERVICE_TOKEN_FILE")?;
        let enabled=|name:&str|->Result<bool,String>{match optional(name)?.as_deref(){None|Some("false")=>Ok(false),Some("true")=>Ok(true),_=>Err(format!("{name} must be true or false"))}};
        let reaper=if enabled("CODETETHER_TASK_REAPER_ENABLED")? {
            let token=std::path::PathBuf::from(token.as_ref().ok_or("Task reaper requires CODETETHER_SERVICE_TOKEN_FILE")?);
            if !token.is_absolute(){return Err("Task reaper requires an absolute service token path".into());}
            let interval=optional("TASK_REAPER_INTERVAL_SECONDS")?.map(|v|v.parse::<u64>().map_err(|_|"invalid reaper interval")).transpose()?.unwrap_or(60);
            let options=codetether_api::postgres::reaper_worker::Options{interval:std::time::Duration::from_secs(interval),initial_delay:std::time::Duration::from_secs(10),recovery:codetether_api::postgres::stuck_recovery::Options::from_environment().map_err(|_|"invalid reaper recovery configuration")?};
            options.validate().map_err(|_|"invalid reaper options")?;
            Some((token,options))
        }else{None};
        let cleanup=if enabled("CODETETHER_KNATIVE_GC_ENABLED")? {
            let token=std::path::PathBuf::from(token.as_ref().ok_or("Knative GC requires CODETETHER_SERVICE_TOKEN_FILE")?);
            if !token.is_absolute(){return Err("Knative GC requires an absolute service token path".into());}
            let number=|name:&str,default:u64|->Result<u64,String>{optional(name)?.map(|s|s.parse().map_err(|_|format!("invalid {name}"))).unwrap_or(Ok(default))};
            let options=codetether_api::postgres::knative_cleanup_worker::Options{
                discover_legacy:enabled("CODETETHER_KNATIVE_GC_DISCOVER_LEGACY")?,
                interval:std::time::Duration::from_secs(number("CODETETHER_KNATIVE_GC_INTERVAL_SECONDS",3600)?),
                initial_delay:std::time::Duration::from_secs(number("CODETETHER_KNATIVE_GC_INITIAL_DELAY_SECONDS",30)?),
                idle_age:std::time::Duration::from_secs(number("CODETETHER_KNATIVE_GC_IDLE_SECONDS",86400)?),
                limit:u32::try_from(number("CODETETHER_KNATIVE_GC_BATCH",16)?).map_err(|_|"invalid cleanup batch")?,
                namespace:optional("KUBERNETES_NAMESPACE")?.unwrap_or_else(||"a2a-server".into()),
            };
            options.validate().map_err(|_|"invalid Knative cleanup configuration")?;
            let address=required("CODETETHER_KNATIVE_KUBE_GATEWAY_ADDR")?.parse::<std::net::SocketAddr>().map_err(|_|"invalid Kubernetes gateway address")?;
            if address.port()==0{return Err("Kubernetes gateway port must be nonzero".into());}
            let gateway=codetether_api::http::client::LocalClient::new(address,std::time::Duration::from_secs(10)).map_err(|_|"Kubernetes gateway must be loopback")?
                .with_bearer(&required("CODETETHER_KNATIVE_KUBE_GATEWAY_TOKEN")?).map_err(|_|"invalid Kubernetes gateway token")?;
            Some(KnativeCleanup{token,gateway,options})
        }else{None};
        let tenant_billing=if enabled("CODETETHER_TENANT_BILLING_ENABLED")? {
            let address=required("CODETETHER_STRIPE_GATEWAY_ADDR")?.parse::<std::net::SocketAddr>().map_err(|_|"invalid Stripe gateway address")?;
            if address.port()==0{return Err("Stripe gateway port must be nonzero".into())}
            Some(codetether_api::http::client::LocalClient::new(address,std::time::Duration::from_secs(15)).map_err(|_|"Stripe gateway must be loopback")?.with_bearer(&required("CODETETHER_STRIPE_GATEWAY_TOKEN")?).map_err(|_|"invalid Stripe gateway token")?)
        }else{None};
        let tenant_checkout_enabled=enabled("CODETETHER_TENANT_CHECKOUT_ENABLED")?;
        let tenant_portal_enabled=enabled("CODETETHER_TENANT_PORTAL_ENABLED")?;
        let portal_enabled=enabled("CODETETHER_BILLING_PORTAL_ENABLED")?;
        let checkout_enabled=enabled("CODETETHER_BILLING_CHECKOUT_ENABLED")?;
        let billing_portal=if portal_enabled || checkout_enabled || tenant_portal_enabled || tenant_checkout_enabled {
            let address=required("CODETETHER_STRIPE_GATEWAY_ADDR")?.parse::<std::net::SocketAddr>().map_err(|_|"invalid CODETETHER_STRIPE_GATEWAY_ADDR")?;
            if address.port()==0{return Err("Stripe gateway port must be nonzero".into())}
            let client=codetether_api::http::client::LocalClient::new(address,std::time::Duration::from_secs(15)).map_err(|_|"Stripe gateway must be loopback")?.with_bearer(&required("CODETETHER_STRIPE_GATEWAY_TOKEN")?).map_err(|_|"invalid Stripe gateway token")?;
            let origins=required("CODETETHER_BILLING_RETURN_ORIGINS")?.split(',').map(|s|s.trim().to_owned()).collect();
            Some(codetether_api::postgres::billing_portal_http::Config::new(client,origins).map_err(|_|"invalid CODETETHER_BILLING_RETURN_ORIGINS")?.with_routes(portal_enabled,checkout_enabled).with_tenant_portal(tenant_portal_enabled).with_tenant_checkout(tenant_checkout_enabled))
        }else{None};
        let marketing_automation=match optional("MARKETING_AUTOMATION_ENABLED")?.as_deref(){
            None|Some("false")=>None,
            Some("true")=>{
                let path=std::path::PathBuf::from(token.as_ref().ok_or("marketing automation requires CODETETHER_SERVICE_TOKEN_FILE")?);
                if !path.is_absolute(){return Err("marketing automation requires an absolute service token path".into());}
                let address=required("CODETETHER_MARKETING_GATEWAY_ADDR")?.parse::<std::net::SocketAddr>().map_err(|_|"invalid marketing gateway address")?;
                if address.port()==0{return Err("marketing gateway port must be nonzero".into());}
                let client=codetether_api::http::client::LocalClient::new(address,std::time::Duration::from_secs(300)).map_err(|_|"marketing gateway must be loopback")?.with_bearer(&required("CODETETHER_MARKETING_GATEWAY_TOKEN")?).map_err(|_|"invalid marketing gateway token")?;
                let integer=|key:&str,default:u64,min:u64,max:u64|->Result<u64,String>{let value=optional(key)?.map(|s|s.parse::<u64>()).transpose().map_err(|_|format!("invalid {key}"))?.unwrap_or(default);if value<min||value>max{return Err(format!("{key} must be {min}..{max}"));}Ok(value)};
                let actions=codetether_api::marketing::http::Actions::new(client,required("GOOGLE_ADS_INTERNAL_API_KEY")?,integer("MARKETING_DAILY_BUDGET_DOLLARS",50,1,1000000)? as u32).map_err(|_|"invalid marketing action configuration")?;
                Some(MarketingAutomation{token:path,actions,options:codetether_api::postgres::marketing_worker::Options{
                    interval:std::time::Duration::from_secs(integer("MARKETING_POLL_INTERVAL_SECONDS",3600,1,86400)?),
                    initial_delay:std::time::Duration::from_secs(integer("CODETETHER_MARKETING_INITIAL_DELAY_SECONDS",30,0,86400)?),
                    max_videos:integer("MARKETING_MAX_VIDEOS_PER_WEEK",3,0,1000)? as u32,
                }})
            }
            _=>return Err("MARKETING_AUTOMATION_ENABLED must be true or false".into()),
        };
        let billing = match optional("CODETETHER_BILLING_WORKER_ENABLED")?.as_deref() {
            None | Some("false") => None,
            Some("true") => {
                let path=std::path::PathBuf::from(token.as_ref().ok_or("billing worker requires CODETETHER_SERVICE_TOKEN_FILE")?);
                if !path.is_absolute(){return Err("billing worker requires an absolute service token path".into());}
                let gateway=|prefix:&str|->Result<codetether_api::http::client::LocalClient,String>{
                    let address=required(&format!("{prefix}_ADDR"))?.parse::<std::net::SocketAddr>().map_err(|_|format!("invalid {prefix}_ADDR"))?;
                    if address.port()==0{return Err(format!("{prefix}_ADDR port must be nonzero"));}
                    codetether_api::http::client::LocalClient::new(address,std::time::Duration::from_secs(15)).map_err(|_|format!("{prefix}_ADDR must be loopback"))?
                        .with_bearer(&required(&format!("{prefix}_TOKEN"))?).map_err(|_|format!("invalid {prefix}_TOKEN"))
                };
                let scaling=match optional("CODETETHER_BILLING_SCALING_ENABLED")?.as_deref(){None|Some("false")=>false,Some("true")=>true,_=>return Err("CODETETHER_BILLING_SCALING_ENABLED must be true or false".into())};
                let integer=|key:&str,default:u64,min:u64,max:u64|->Result<u64,String>{let value=optional(key)?.map(|s|s.parse::<u64>()).transpose().map_err(|_|format!("invalid {key}"))?.unwrap_or(default);if value<min || value>max{return Err(format!("{key} must be {min}..{max}"));}Ok(value)};
                let conversions=match optional("CODETETHER_BILLING_CONVERSIONS_ENABLED")?.as_deref(){None|Some("true")=>true,Some("false")=>false,_=>return Err("CODETETHER_BILLING_CONVERSIONS_ENABLED must be true or false".into())};
                let conversions=conversions && codetether_api::postgres::conversion_record::enabled();
                Some(Billing {marketing:if conversions{Some(gateway("CODETETHER_MARKETING_GATEWAY")?)}else{None},token:path,stripe:gateway("CODETETHER_STRIPE_GATEWAY")?,cluster:if scaling{Some(gateway("CODETETHER_KUBE_GATEWAY")?)}else{None},options:codetether_api::postgres::billing_worker::Options {
                    interval:std::time::Duration::from_secs(integer("CODETETHER_BILLING_INTERVAL_SECONDS",5,1,86400)?),
                    initial_delay:std::time::Duration::from_secs(integer("CODETETHER_BILLING_INITIAL_DELAY_SECONDS",0,0,86400)?),
                    batch_size:integer("CODETETHER_BILLING_BATCH_SIZE",25,1,100)? as u32,
                    scaling_enabled:scaling,
                }})
            },
            _=>return Err("CODETETHER_BILLING_WORKER_ENABLED must be true or false".into()),
        };
        let funnel = match optional("CODETETHER_FUNNEL_SNAPSHOTS_ENABLED")?.as_deref() {
            None | Some("false") => None,
            Some("true") => {
                let path = std::path::PathBuf::from(token.as_ref().ok_or("snapshot worker requires CODETETHER_SERVICE_TOKEN_FILE")?);
                if !path.is_absolute() { return Err("snapshot worker requires an absolute service token path".into()); }
                let address = required("CODETETHER_MARKETING_GATEWAY_ADDR")?.parse::<std::net::SocketAddr>()
                    .map_err(|_| "invalid CODETETHER_MARKETING_GATEWAY_ADDR")?;
                if address.port()==0 { return Err("marketing gateway port must be nonzero".into()); }
                let client = codetether_api::http::client::LocalClient::new(address,std::time::Duration::from_secs(15))
                    .map_err(|_| "marketing gateway must be loopback")?
                    .with_bearer(&required("CODETETHER_MARKETING_GATEWAY_TOKEN")?)
                    .map_err(|_| "invalid marketing gateway credential")?;
                let seconds = |key: &str, default: u64, minimum: u64| -> Result<std::time::Duration,String> {
                    let value=optional(key)?.map(|v|v.parse::<u64>()).transpose().map_err(|_|format!("invalid {key}"))?.unwrap_or(default);
                    if value<minimum || value>86400 {return Err(format!("{key} must be {minimum}..86400"));}
                    Ok(std::time::Duration::from_secs(value))
                };
                Some(FunnelSnapshots { token:path,client,options:codetether_api::postgres::funnel_worker::Options {
                    interval:seconds("FUNNEL_PERSIST_INTERVAL_SECONDS",900,1)?,
                    initial_delay:seconds("CODETETHER_FUNNEL_INITIAL_DELAY_SECONDS",60,0)?,
                }})
            }
            _ => return Err("CODETETHER_FUNNEL_SNAPSHOTS_ENABLED must be true or false".into()),
        };
        let reconciliation = match optional("CODETETHER_CRON_RECONCILE_ENABLED")?.as_deref() {
            None | Some("false") => None,
            Some("true") => {
                let backend = codetether_api::cron::Runtime::from_lookup("default",
                    optional("KNATIVE_ENABLED")?.is_some_and(|v| v.eq_ignore_ascii_case("true")),
                    |key| std::env::var(key).ok());
                if backend.active(true, true) != Ok(codetether_api::cron::Driver::Knative) {
                    return Err("cron reconciliation requires the enabled Knative backend".into());
                }
                let (path, namespaces) = workspace_configuration(
                    Some(required("CODETETHER_KUBE_GATEWAY_NAMESPACES")?), token.clone())?
                    .ok_or("missing reconciliation configuration")?;
                let address = required("CODETETHER_KUBE_GATEWAY_ADDR")?.parse::<std::net::SocketAddr>()
                    .map_err(|_| "invalid CODETETHER_KUBE_GATEWAY_ADDR")?;
                if address.port() == 0 { return Err("gateway port must be nonzero".into()); }
                let client = codetether_api::http::client::LocalClient::new(address, std::time::Duration::from_secs(5))
                    .map_err(|_| "Kubernetes gateway must be loopback")?
                    .with_bearer(&required("CODETETHER_KUBE_GATEWAY_TOKEN")?)
                    .map_err(|_| "invalid Kubernetes gateway credential")?;
                let cluster = codetether_api::cron::cluster_http::LocalCluster::new(client,namespaces.into_iter().collect())
                    .map_err(|_| "invalid Kubernetes gateway namespaces")?;
                required("CRON_TRIGGER_BASE_URL")?;
                let config = codetether_api::cron::Config::from_lookup(|key| std::env::var(key).ok())
                    .map_err(|_| "invalid cron resource configuration")?;
                Some(CronReconciliation {token:path,cluster,options:codetether_api::postgres::cron_reconcile_worker::Options {
                    backend,config,interval:std::time::Duration::from_secs(30),page_size:100,
                }})
            }
            _ => return Err("CODETETHER_CRON_RECONCILE_ENABLED must be true or false".into()),
        };
        let cronjobs = if cronjob_scope.is_some() {
            if codetether_api::postgres::cronjob_read::configured_driver()
                != codetether_api::cron::Driver::App {
                return Err("CODETETHER_CRONJOB_WORKSPACES requires CRON_DRIVER=app".into());
            }
            workspace_configuration(cronjob_scope, token.clone())?
        } else { None };
        let ralph = if ralph_scope.is_some() { workspace_configuration(ralph_scope, token.clone())? } else { None };
        let loops = if loop_scope.is_some() {
            workspace_configuration(loop_scope, token.clone())?
        } else {
            None
        };
        let loop_options = if loops.is_some() {
            loop_options(
                optional("PERPETUAL_LOOP_POLL_SECONDS")?.as_deref(),
                optional("LOOP_DOWNGRADE_THRESHOLD")?.as_deref(),
            )?
        } else {
            loop_options(None, None)?
        };
        let recovery = match optional("CODETETHER_RECOVERY_ENABLED")?.as_deref() {
            None | Some("false") => None,
            Some("true") => {
                let path = std::path::PathBuf::from(
                    token
                        .as_ref()
                        .ok_or("recovery requires CODETETHER_SERVICE_TOKEN_FILE")?,
                );
                if !path.is_absolute() {
                    return Err("recovery requires an absolute service token path".into());
                }
                Some(path)
            }
            _ => return Err("CODETETHER_RECOVERY_ENABLED must be true or false".into()),
        };
        let cron = if cron_scope.is_some()
            || (event_scope.is_none() && health_scope.is_none() && recovery.is_none() && loops.is_none() && cronjobs.is_none() && ralph.is_none() && reconciliation.is_none() && funnel.is_none() && billing.is_none())
        {
            workspace_configuration(cron_scope, token.clone())?
        } else {
            None
        };
        let strategist_workspace=optional("CODETETHER_MARKETING_LOOP_WORKSPACE")?;
        let strategist_enabled=match optional("MARKETING_LOOP_ENABLED")?.as_deref(){None=>strategist_workspace.is_some(),Some("true")=>true,Some("false")=>false,_=>return Err("MARKETING_LOOP_ENABLED must be true or false".into())};
        let marketing_loop=if strategist_enabled {
            let workspace=strategist_workspace.ok_or("MARKETING_LOOP_ENABLED requires CODETETHER_MARKETING_LOOP_WORKSPACE")?;
            if !loops.as_ref().is_some_and(|(_,workspaces)|workspaces.contains(&workspace)){return Err("marketing loop workspace must be in CODETETHER_LOOP_WORKSPACES".into());}
            let number=|key:&str,default:u32|->Result<u32,String>{Ok(optional(key)?.map(|s|s.parse()).transpose().map_err(|_|format!("invalid {key}"))?.unwrap_or(default))};
            let options=codetether_api::postgres::marketing_loop::Options{interval:number("MARKETING_LOOP_INTERVAL_SECONDS",86400)?,max_daily:number("MARKETING_LOOP_MAX_DAILY",2)?,cost_ceiling:number("MARKETING_LOOP_COST_CEILING_CENTS",200)?};
            options.validate().map_err(|_|"invalid marketing loop limits")?;
            Some((workspace,options))
        }else{None};
        let events = if event_scope.is_some() { workspace_configuration(event_scope, token.clone())? } else { None };
        let health = if health_scope.is_some() {
            let (path, workspaces) = workspace_configuration(health_scope, token)?
                .ok_or("missing health service configuration")?;
            if workspaces.len() > 16 {
                return Err("CODETETHER_HEALTH_WORKSPACES allows at most 16 workspaces".into());
            }
            let address = optional("CODETETHER_REDIS_ADDR")?
                .unwrap_or_else(|| "127.0.0.1:6379".into())
                .parse::<std::net::SocketAddr>()
                .map_err(|_| "invalid CODETETHER_REDIS_ADDR")?;
            if address.port() == 0 {
                return Err("invalid CODETETHER_REDIS_ADDR".into());
            }
            let mut client =
                codetether_api::redis::Client::new(codetether_api::redis::Endpoint::Tcp(address))
                    .map_err(|_| "CODETETHER_REDIS_ADDR must be a local address")?;
            let username = optional("REDIS_USERNAME")?;
            if let Some(password) = optional("REDIS_PASSWORD")? {
                client = client.credentials(username, password);
            } else if username.is_some() {
                return Err("REDIS_USERNAME requires REDIS_PASSWORD".into());
            }
            Some((path, workspaces, client))
        } else {
            None
        };
        let local_agent=optional("CODETETHER_LOCAL_AGENT_CONFIG")?.map(|path|codetether_api::postgres::agent_runtime_config::Settings::load(Path::new(&path))).transpose().map_err(str::to_owned)?;
        let signup = optional("CODETETHER_SIGNUP_CONFIG_FILE")?.map(|path| codetether_api::postgres::signup_runtime::Settings::load(Path::new(&path))).transpose().map_err(str::to_owned)?;
        let password_reset=optional("CODETETHER_PASSWORD_RESET_MAIL_CONFIG_FILE")?.map(|path|codetether_api::postgres::password_reset_worker::config::Settings::load(Path::new(&path))).transpose().map_err(str::to_owned)?;
        if password_reset.is_some() && spiffe.is_none(){return Err("reset-mail delivery requires a SPIFFE bundle".into());}
        let tenant_reconciliation = match optional("CODETETHER_TENANT_RECONCILIATION_ENABLED")?.as_deref() {
            None | Some("false") | Some("0") => None,
            Some("true") | Some("1") => {
                if spiffe.is_none() || !signup.as_ref().is_some_and(|s|s.has_instance()) {
                    return Err("tenant reconciliation requires SPIFFE bundle and signup instance configuration".into());
                }
                let token=std::path::PathBuf::from(required("CODETETHER_TENANT_RECONCILIATION_TOKEN_FILE")?);
                if !token.is_absolute(){return Err("tenant reconciliation requires an absolute JWT-SVID token path".into());}
                let interval=optional("CODETETHER_TENANT_RECONCILIATION_INTERVAL_SECONDS")?.unwrap_or_else(||"30".into()).parse::<u64>().map_err(|_|"invalid tenant reconciliation interval")?;
                let page_size=optional("CODETETHER_TENANT_RECONCILIATION_PAGE_SIZE")?.unwrap_or_else(||"10".into()).parse::<u32>().map_err(|_|"invalid tenant reconciliation page size")?;
                if !(1..=3600).contains(&interval) || !(1..=25).contains(&page_size){return Err("invalid tenant reconciliation bounds".into());}
                Some(TenantReconciliation{token,options:codetether_api::postgres::signup_runtime::worker::Options{interval:std::time::Duration::from_secs(interval),page_size}})
            }
            _ => return Err("invalid CODETETHER_TENANT_RECONCILIATION_ENABLED".into()),
        };
        Ok(Self {
            events,
            password_reset,
            tenant_reconciliation,
            signup,
            registry: registry_configuration()?,
            reaper,
            cleanup,
            local_agent,
            marketing_loop,
            tenant_billing,
            billing_portal,
            marketing_automation,
            billing,
            funnel,
            reconciliation,
            issuer,
            spiffe,
            roles,
            opa,
            cron,
            cronjobs,
            ralph,
            loops,
            loop_options,
            recovery,
            health,
        })
    }
    pub fn runtime(
        self,
        database: Config,
    ) -> Result<Runtime<codetether_api::postgres::authentication::Authentication>, String> {
        let local_runtime=self.local_agent.map(|settings|codetether_api::postgres::agent_runtime::Runtime::new(settings.into_config(database.clone()))).transpose().map_err(|_|"local agent runtime initialization failed")?;
        let reset_auth=self.password_reset.as_ref().and(self.spiffe.as_ref()).map(|bundle|Arc::new(codetether_api::postgres::spiffe_auth::SpiffeAuthentication::from_file(bundle.clone(),database.clone())));
        let reconciliation_auth = self.tenant_reconciliation.as_ref().and(self.spiffe.as_ref()).map(|bundle|Arc::new(codetether_api::postgres::spiffe_auth::SpiffeAuthentication::from_file(bundle.clone(),database.clone())));
        let mut runtime = Runtime {
            signup: self.signup.map(Arc::new),
            tenant_billing:self.tenant_billing,
            billing_portal: self.billing_portal,
            authentication: codetether_api::postgres::authentication::Authentication {
                local: codetether_api::identity::local_tokens::Tokens::from_env().map_err(|_|"invalid local JWT configuration")?.map(Arc::new),
                users: Arc::new(KeycloakAuthentication::new(self.issuer, database.clone())),
                workloads: self.spiffe.map(|bundle| {
                    codetether_api::postgres::spiffe_auth::SpiffeAuthentication::from_file(
                        bundle,
                        database.clone(),
                    )
                }),
            },
            database,
            opa: self.opa,
            roles: self.roles,
            loops: Default::default(),
            // No extra lifecycle callbacks are registered. Owned handlers
            // separately deliver committed-task notifications to their workers.
            execution_publisher: Arc::new(|_: &codetether_api::execution::AgentTask| Ok(())),
            mcp: Some(McpConfig {
                spotless: optional("CODETETHER_SPOTLESS_CONFIG_FILE")?.map(|path|codetether_api::marketing::spotless::config::Config::load(Path::new(&path))).transpose().map_err(|_|"invalid Spotless account configuration")?,
                agent_max_age_seconds: optional("A2A_AGENT_DISCOVERY_MAX_AGE")?.map(|s|s.parse::<i64>()).transpose().map_err(|_|"invalid A2A_AGENT_DISCOVERY_MAX_AGE")?.unwrap_or(120),
                registry: self.registry,
                agent_card: None,
                discovery: codetether_api::mcp::Discovery {
                    name: "CodeTether".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    capabilities: Object::from([("tools".into(), Value::Object(Object::new()))]),
                    instructions: None,
                },
                allowed_origins: vec![],
            }),
            workers: codetether_api::workers::ConnectedRegistry::new(256, 128)
                .expect("fixed registry limits"),
            routing: Default::default(),
            local_bearer: None,
            local_runtime,
        };
        // Verify the event transport before any background task starts.
        if let Some((_, _, client)) = &self.health {
            client
                .ping()
                .map_err(|_| "health event Redis connection failed")?;
        }
        if let Some(config)=self.password_reset {
            let authentication=reset_auth.ok_or("reset-mail delivery requires SPIFFE authentication")?;
            let identity=Arc::new(codetether_api::postgres::spiffe_service::ServiceIdentity::new(authentication,config.token_file).map_err(|_|"reset-mail workload credential verification failed")?);
            runtime.start_password_reset(identity,config.sender,config.options).map_err(|_|"reset-mail worker startup failed")?;
            eprintln!("Started SPIFFE-authorized password-reset mail delivery");
        }
        if let Some(config)=self.tenant_reconciliation {
            let authentication=reconciliation_auth.ok_or("tenant reconciliation requires SPIFFE authentication")?;
            let identity=Arc::new(codetether_api::postgres::spiffe_service::ServiceIdentity::new(authentication,config.token).map_err(|_|"tenant reconciliation workload credential verification failed")?);
            runtime.start_tenant_reconciliation(identity,config.options).map_err(|_|"tenant reconciliation startup failed")?;
            eprintln!("Started SPIFFE-authorized tenant instance reconciliation");
        }
        if let Some((token,options))=self.reaper {
            let identity=Arc::new(codetether_api::postgres::keycloak_service::ServiceIdentity::new(runtime.authentication.users.clone(),token).map_err(|_|"reaper service credential verification failed")?);
            runtime.start_reaper_worker(identity,options).map_err(|_|"Task reaper startup failed")?;
            eprintln!("Started authorized native task reaper");
        }
        if let Some(config)=self.cleanup {
            let identity=Arc::new(codetether_api::postgres::keycloak_service::ServiceIdentity::new(runtime.authentication.users.clone(),config.token).map_err(|_|"cleanup service credential verification failed")?);
            runtime.start_cleanup_worker(identity,config.options,config.gateway).map_err(|_|"Knative cleanup startup failed")?;
            eprintln!("Started authorized native Knative cleanup worker");
        }
        if let Some(config)=self.marketing_automation {
            let identity=Arc::new(codetether_api::postgres::keycloak_service::ServiceIdentity::new(runtime.authentication.users.clone(),config.token).map_err(|_|"marketing service credential verification failed")?);
            runtime.start_marketing_worker(identity,config.options,config.actions).map_err(|_|"marketing automation startup failed")?;
            eprintln!("Started authorized marketing automation worker");
        }
        if let Some(config)=self.billing {
            let identity=Arc::new(codetether_api::postgres::keycloak_service::ServiceIdentity::new(runtime.authentication.users.clone(),config.token).map_err(|_|"background service credential verification failed")?);
            runtime.start_billing_worker(identity,config.options,config.stripe,config.cluster,config.marketing).map_err(|_|"background billing startup failed")?;
            eprintln!("Started authorized billing inbox worker");
        }
        if let Some(config) = self.funnel {
            let identity=Arc::new(codetether_api::postgres::keycloak_service::ServiceIdentity::new(
                runtime.authentication.users.clone(), config.token,
            ).map_err(|_| "background service credential verification failed")?);
            runtime.start_funnel_worker(identity,config.options,move || codetether_api::postgres::funnel_snapshot::fetch(&config.client))
                .map_err(|_| "background snapshot startup failed")?;
            eprintln!("Started authorized funnel snapshot poller");
        }
        if let Some(config) = self.reconciliation {
            let identity = Arc::new(codetether_api::postgres::keycloak_service::ServiceIdentity::new(
                runtime.authentication.users.clone(), config.token,
            ).map_err(|_| "background service credential verification failed")?);
            runtime.start_cron_reconcile_worker(identity, config.options, config.cluster)
                .map_err(|_| "background cron reconciliation startup failed")?;
            eprintln!("Started authorized cron reconciliation poller");
        }
        if let Some(path) = self.recovery {
            let identity = Arc::new(
                codetether_api::postgres::keycloak_service::ServiceIdentity::new(
                    runtime.authentication.users.clone(),
                    path,
                )
                .map_err(|_| "background service credential verification failed")?,
            );
            runtime
                .start_tenant_maintenance(identity, std::time::Duration::from_secs(30), 100)
                .map_err(|_| "background recovery startup failed")?;
            eprintln!("Started authorized tenant recovery poller");
        }
        if let Some((path, workspaces)) = self.events {
            let identity=Arc::new(codetether_api::postgres::keycloak_service::ServiceIdentity::new(runtime.authentication.users.clone(),path).map_err(|_|"background service credential verification failed")?);
            for workspace in &workspaces {
                runtime.start_event_worker(identity.clone(),workspace.clone(),std::time::Duration::from_secs(5)).map_err(|_|"background event startup failed")?;
            }
            eprintln!("Started {} authorized event recovery poller(s)",workspaces.len());
        }
        if let Some((path, workspaces, client)) = self.health {
            let identity = Arc::new(
                codetether_api::postgres::keycloak_service::ServiceIdentity::new(
                    runtime.authentication.users.clone(),
                    path,
                )
                .map_err(|_| "background service credential verification failed")?,
            );
            runtime
                .start_health_rule_worker(
                    identity,
                    codetether_api::postgres::health_rule_worker::Options {
                        workspaces,
                        interval: std::time::Duration::from_secs(30),
                        check_limit: 100,
                        page_size: 100,
                        page_budget: 100,
                    },
                    move |event| {
                        // The sweep constructs this receipt from committed, authorized
                        // tenant rows; never derive this channel from an HTTP payload.
                        let Value::Object(data) = &event.data else {
                            return Err(codetether_api::broker::Error::InvalidEvent);
                        };
                        let Some(Value::String(tenant)) = data.get("tenant_id") else {
                            return Err(codetether_api::broker::Error::InvalidEvent);
                        };
                        let broker = codetether_api::broker::Broker::for_tenant(client.clone(), tenant)?;
                        event.publish(&broker)
                    },
                )
                .map_err(|_| "background health startup failed")?;
            eprintln!("Started authorized health and rule poller");
        }
        if let Some((path, workspaces)) = self.cronjobs {
            let identity = Arc::new(
                codetether_api::postgres::keycloak_service::ServiceIdentity::new(
                    runtime.authentication.users.clone(),
                    path,
                )
                .map_err(|_| "background service credential verification failed")?,
            );
            for workspace in &workspaces {
                runtime
                    .start_cronjob_worker(
                        identity.clone(),
                        workspace,
                        codetether_api::postgres::cronjob_worker::Options {
                            interval: std::time::Duration::from_secs(30),
                            page_size: 100,
                        },
                    )
                    .map_err(|_| "background cronjob startup failed")?;
            }
            eprintln!(
                "Started {} authorized cronjob workspace pollers",
                workspaces.len()
            );
        }
        if let Some((path, workspaces)) = self.ralph {
            let identity = Arc::new(
                codetether_api::postgres::keycloak_service::ServiceIdentity::new(
                    runtime.authentication.users.clone(),
                    path,
                )
                .map_err(|_| "background service credential verification failed")?,
            );
            for workspace in &workspaces {
                runtime
                    .start_ralph_worker(
                        identity.clone(),
                        workspace,
                        codetether_api::postgres::ralph_worker::Options {
                            interval: std::time::Duration::from_secs(2),
                            page_size: 100,
                        },
                    )
                    .map_err(|_| "background Ralph startup failed")?;
            }
            eprintln!(
                "Started {} authorized Ralph workspace pollers",
                workspaces.len()
            );
        }
        if let Some((path, workspaces)) = self.cron {
            let identity = Arc::new(
                codetether_api::postgres::keycloak_service::ServiceIdentity::new(
                    runtime.authentication.users.clone(),
                    path,
                )
                .map_err(|_| "background service credential verification failed")?,
            );
            for workspace in &workspaces {
                runtime
                    .start_cron_worker(
                        identity.clone(),
                        workspace,
                        codetether_api::postgres::cron_worker::Options {
                            interval: std::time::Duration::from_secs(30),
                            page_size: 100,
                        },
                    )
                    .map_err(|_| "background cron startup failed")?;
            }
            eprintln!(
                "Started {} authorized cron workspace pollers",
                workspaces.len()
            );
        }
        if let Some((path, workspaces)) = self.loops {
            let identity = Arc::new(
                codetether_api::postgres::keycloak_service::ServiceIdentity::new(
                    runtime.authentication.users.clone(),
                    path,
                )
                .map_err(|_| "background service credential verification failed")?,
            );
            if let Some((workspace,options))=self.marketing_loop {
                codetether_api::postgres::marketing_loop::ensure(codetether_api::postgres::loop_http::Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},identity.as_ref(),&workspace,&options,&codetether_api::timestamp::Timestamp::now_naive_utc().map_err(|_|"clock unavailable")?).map_err(|_|"marketing strategist bootstrap failed")?;
            }
            for workspace in &workspaces {
                runtime
                    .start_loop_worker(
                        identity.clone(),
                        workspace,
                        self.loop_options,
                    )
                    .map_err(|_| "background loop startup failed")?;
            }
            eprintln!(
                "Started {} authorized loop workspace pollers",
                workspaces.len()
            );
        }
        Ok(runtime)
    }
}

fn loop_options(
    interval: Option<&str>,
    threshold: Option<&str>,
) -> Result<codetether_api::postgres::loop_worker::Options, String> {
    let seconds = interval.unwrap_or("15").parse::<u64>()
        .map_err(|_| "PERPETUAL_LOOP_POLL_SECONDS must be an integer from 1 to 3600")?;
    if !(1..=3600).contains(&seconds) {
        return Err("PERPETUAL_LOOP_POLL_SECONDS must be an integer from 1 to 3600".into());
    }
    let threshold = threshold.unwrap_or("0.8").parse::<f64>()
        .map_err(|_| "LOOP_DOWNGRADE_THRESHOLD must be a finite number from 0 to 1")?;
    if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
        return Err("LOOP_DOWNGRADE_THRESHOLD must be a finite number from 0 to 1".into());
    }
    Ok(codetether_api::postgres::loop_worker::Options {
        interval: std::time::Duration::from_secs(seconds),
        limit: 100,
        downgrade_threshold: threshold,
    })
}

fn workspace_configuration(
    workspaces: Option<String>,
    token: Option<String>,
) -> Result<Option<(std::path::PathBuf, Vec<String>)>, String> {
    let invalid = || {
        "background workspace settings require unique IDs and an absolute CODETETHER_SERVICE_TOKEN_FILE"
            .to_owned()
    };
    match (workspaces, token) {
        (None, None) => Ok(None),
        (Some(workspaces), Some(token)) => {
            let path = std::path::PathBuf::from(token);
            let workspaces: Vec<String> =
                workspaces.split(',').map(|s| s.trim().to_owned()).collect();
            let unique: std::collections::BTreeSet<_> = workspaces.iter().collect();
            if !path.is_absolute()
                || workspaces.len() > 64
                || unique.len() != workspaces.len()
                || workspaces
                    .iter()
                    .any(|s| s.is_empty() || s.len() > 512 || s.chars().any(char::is_control))
            {
                return Err(invalid());
            }
            Ok(Some((path, workspaces)))
        }
        _ => Err(invalid()),
    }
}

fn registry_configuration()->Result<Option<codetether_api::redis::Client>,String> {
    use codetether_api::redis::{Client,Endpoint};
    let address=optional("CODETETHER_REGISTRY_REDIS_ADDR")?;
    let socket=optional("CODETETHER_REGISTRY_REDIS_SOCKET")?;
    let endpoint=match (address,socket) {
        (None,None)=>return Ok(None),
        (Some(address),None)=>{
            let address=address.parse::<std::net::SocketAddr>().map_err(|_|"invalid CODETETHER_REGISTRY_REDIS_ADDR")?;
            if address.port()==0 {return Err("invalid CODETETHER_REGISTRY_REDIS_ADDR".into());}
            Endpoint::Tcp(address)
        },
        (None,Some(socket))=>{
            #[cfg(unix)] {if socket.is_empty(){return Err("empty registry Redis socket".into());} Endpoint::Unix(socket.into())}
            #[cfg(not(unix))] {let _=socket;return Err("registry Unix socket unsupported".into());}
        },
        _=>return Err("configure only one registry Redis endpoint".into()),
    };
    let mut client=Client::new(endpoint).map_err(|_|"registry Redis requires a local endpoint")?;
    let username=optional("REDIS_USERNAME")?;
    if let Some(password)=optional("REDIS_PASSWORD")? {client=client.credentials(username,password);} else if username.is_some() {return Err("REDIS_USERNAME requires REDIS_PASSWORD".into());}
    if let Some(database)=optional("CODETETHER_REGISTRY_REDIS_DATABASE")? {client=client.database(database.parse().map_err(|_|"invalid registry Redis database")?);}
    client.ping().map_err(|_|"registry Redis unavailable")?;
    Ok(Some(client))
}

#[cfg(test)]
mod tests {
    use super::workspace_configuration;
    #[test]
    fn loop_settings_preserve_defaults_and_validate_limits() {
        let defaults = super::loop_options(None, None).unwrap();
        assert_eq!(defaults.interval.as_secs(), 15);
        assert_eq!(defaults.downgrade_threshold, 0.8);
        for seconds in ["1", "3600"] {
            for threshold in ["0", "0.6", "1"] {
                let options = super::loop_options(Some(seconds), Some(threshold)).unwrap();
                assert_eq!(options.interval.as_secs(), seconds.parse::<u64>().unwrap());
                assert_eq!(options.downgrade_threshold, threshold.parse::<f64>().unwrap());
            }
        }
        for seconds in ["", "0", "3601", "-1", "1.5", "18446744073709551616"] {
            assert!(super::loop_options(Some(seconds), None).is_err());
        }
        for threshold in ["", "NaN", "inf", "-inf", "-0.1", "1.01"] {
            assert!(super::loop_options(None, Some(threshold)).is_err());
        }
    }

    #[test]
    fn background_configuration_requires_bounded_unique_scope_and_credential() {
        assert!(workspace_configuration(None, None).unwrap().is_none());
        for (scope, path) in [
            (None, Some("/token")),
            (Some("a"), None),
            (Some("a"), Some("relative")),
            (Some(""), Some("/token")),
            (Some("a,a"), Some("/token")),
            (Some("a,"), Some("/token")),
        ] {
            assert!(
                workspace_configuration(scope.map(str::to_owned), path.map(str::to_owned)).is_err()
            );
        }
        let (_, scopes) = workspace_configuration(Some(" a, b ".into()), Some("/token".into()))
            .unwrap()
            .unwrap();
        assert_eq!(scopes, ["a", "b"]);
    }
}
