//! Request dispatch for native conversation persistence. This does not provide
//! credential verification; deployments must supply a cryptographic verifier.
use super::{conversation_http, conversations::Database, usage};
use crate::{
    conversations::{
        history_http, resume_request, session_details_http, session_listing_http,
        session_sync_http, worker_sync, worker_sync_http,
    },
    http::{Request, Response},
    json::{Object, Value},
    policy::{Opa, access::IdentityVerifier, input::RoleConfig},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};

/// Authenticate the actual HTTP credential once and produce a request-scoped
/// identity. The returned identity's two views must refer to that credential.
/// Request JSON and unsigned claims must never establish this identity.
pub trait Authenticate {
    type Identity: IdentityVerifier + worker_sync::IdentityVerifier;
    fn authentication_status(&self) -> Object { super::auth_status::unavailable() }

    fn authenticate(&self, request: &Request) -> Result<Self::Identity, AccessError>;
    /// Code-login verification is unavailable unless explicitly implemented.
    fn authenticate_login(&self, _response: &crate::identity::keycloak_code::Response, _client: &str, _nonce: &str) -> Result<Self::Identity, AccessError> {
        Err(AccessError::Unauthenticated)
    }
}

impl<A: Authenticate> Authenticate for std::sync::Arc<A> {
    type Identity = A::Identity;
    fn authentication_status(&self) -> Object { self.as_ref().authentication_status() }

    fn authenticate(&self, request: &Request) -> Result<Self::Identity, AccessError> {
        self.as_ref().authenticate(request)
    }
    fn authenticate_login(&self, response: &crate::identity::keycloak_code::Response, client: &str, nonce: &str) -> Result<Self::Identity, AccessError> {
        self.as_ref().authenticate_login(response, client, nonce)
    }
}

/// MCP discovery and cancellation delivery share the runtime's identity, OPA
/// policy and database. Cancellation uses the shared execution publisher.
pub struct McpConfig {
    pub spotless: Option<crate::marketing::spotless::config::Config>,
    pub agent_max_age_seconds: i64,
    pub registry: Option<crate::redis::Client>,
    pub agent_card: Option<crate::protocol::v1::AgentCard>,
    pub discovery: crate::mcp::Discovery,
    pub allowed_origins: Vec<String>,
}

pub struct Runtime<A> {
    pub signup: Option<std::sync::Arc<super::signup_runtime::Settings>>,
    pub tenant_billing: Option<crate::http::client::LocalClient>,
    pub billing_portal: Option<super::billing_portal_http::Config>,
    pub execution_publisher: std::sync::Arc<dyn crate::execution::store::Publisher<Error = ()> + Send + Sync>,
    pub loops: super::loop_runtime::Services,
    pub mcp: Option<McpConfig>,
    pub authentication: A,
    pub database: usage::Config,
    pub opa: Opa,
    pub roles: RoleConfig,
    pub workers: crate::workers::ConnectedRegistry,
    pub routing: crate::routing::Config,
    pub local_bearer: Option<String>,
    pub local_runtime: Option<super::agent_runtime::Runtime>,
}

impl<A: Authenticate> Runtime<A> {
    /// Streaming and buffered routes share the same authentication provider.
    pub fn handle_outgoing(&self, request: &Request, now: &Timestamp) -> Option<crate::http::Outgoing> {
        if request.path() == super::worker_events::PATH {
            let identity = match self.authentication.authenticate(request) {
                Ok(identity) => identity,
                Err(error) => return Some(failure(error).into()),
            };
            return Some(super::worker_events::handle(request, &identity, &self.database, &self.workers, now));
        }
        if super::board_events_http::recognizes(request.path()) {
            let identity = match self.authentication.authenticate(request) {
                Ok(identity) => identity,
                Err(error) => return Some(failure(error).into()),
            };
            return Some(super::board_events_http::handle(request, &identity, super::loop_http::Services { database: &self.database, opa: &self.opa, roles: &self.roles }, super::board_events_http::shared_streams()));
        }
        self.handle(request, now).map(Into::into)
    }

    /// Unrelated routes return None without authentication or database access.
    /// Known routes fail closed on identity or dependency failures.
    pub fn handle(&self, request: &Request, now: &Timestamp) -> Option<Response> {
        if let Some(workspace) = conversation_http::session_access_route(request.path()) {
            let identity = match self.authentication.authenticate(request) {
                Ok(identity) => identity,
                Err(error) => return Some(failure(error)),
            };
            let database = match Database::from_config(&self.database) {
                Ok(database) => database,
                Err(_) => return Some(failure(AccessError::Unavailable)),
            };
            return Some(conversation_http::session_access(
                request, &workspace, &identity, &self.opa, &self.roles, &database,
            ));
        }
        let path = request.path();
        if path == super::livekit_token::PATH {
            let identity = match self.authentication.authenticate(request) { Ok(v)=>v, Err(e)=>return Some(failure(e)) };
            let config = super::voice_http::Config::from_env().ok();
            return Some(super::livekit_token::handle(request,&identity,super::loop_http::Services {database:&self.database,opa:&self.opa,roles:&self.roles},config.as_ref()));
        }
        if path == super::voice_http::VOICES { return Some(super::voice_http::catalog(request)); }
        if super::voice_http::recognizes(path) {
            let identity = match self.authentication.authenticate(request) { Ok(v)=>v, Err(e)=>return Some(failure(e)) };
            let config = super::voice_http::Config::from_env().ok();
            return Some(super::voice_http::handle(request,&identity,super::loop_http::Services {database:&self.database,opa:&self.opa,roles:&self.roles},config.as_ref()));
        }
        if crate::monitor_ui::recognizes(path) { return Some(crate::monitor_ui::from_env(request)); }
        if crate::mcp::authorization::legacy_issuer(path) { return Some(crate::mcp::authorization::retired_issuer_from_env()); }
        if crate::mcp::authorization::recognizes(path) { return Some(crate::mcp::authorization::from_env(request)); }
        if path == super::auth_status::PATH { return Some(super::auth_status::handle(request, &self.authentication)); }
        if super::auth_status::retired(path) { return Some(super::auth_status::retired_response()); }
        if super::auth_oidc::recognizes(path) {
            return Some(super::auth_oidc::from_env(request,&self.authentication,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if path==super::retired_password_login::PATH {return Some(super::retired_password_login::response());}
        if path==super::auth_refresh::PATH {
            return Some(super::signup_runtime::handle_with(request,&self.database,self.signup.as_deref(),||{
                match (super::auth_session_reads::configured_store(),super::auth_logout::Config::from_env_for("CODETETHER_KEYCLOAK_TOKEN_ADDR")){
                    (Ok(store),Ok(config))=>super::auth_refresh::handle(request,&self.authentication,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},&store,&config,now),
                    _=>super::execution_rest::failure(503,"refresh_not_configured"),
                }
            }));
        }
        if path == super::password_reset_http::REQUEST_PATH && request.method == "POST" && !self.loops.password_reset_running() {
            return Some(super::execution_rest::failure(503,"reset_mail_worker_unavailable"));
        }
        if matches!(path, super::tenant_signup_http::PATH | super::local_registration::PATH | super::local_login::PATH | super::password_reset_http::PATH | super::password_reset_http::REQUEST_PATH) {
            return Some(super::signup_runtime::handle(request, &self.database, &self.opa, self.signup.as_deref()));
        }
        if path==super::prd_chat::PATH {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::prd_chat::handle(self,request,&identity,now));
        }
        if super::prd_sessions::route(path).is_some() {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::prd_sessions::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if path==super::ralph_recover::PATH {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::ralph_recover::handle(self,request,&identity,now));
        }
        if super::ralph_cancel::route(path).is_some() {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::ralph_cancel::handle(self,request,&identity,now));
        }
        if path==super::ralph_runs::PATH && request.method=="POST" {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::ralph_create::handle(self,request,&identity,now));
        }
        if request.method=="DELETE" && path!=super::ralph_runs::PATH && super::ralph_runs::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::ralph_cancel::delete(self,request,&identity,now));
        }
        if super::ralph_runs::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::ralph_runs::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},now));
        }
        if super::ralph_logs::route(path).is_some() {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::ralph_logs::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if path == super::reaper_health::PATH {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::reaper_health::handle(self,request,&identity));
        }

        if path == super::stuck_recovery::PATH {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::stuck_recovery::handle(self,request,&identity,now));
        }

        if super::task_requeue::task_id(path).is_some() {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::task_requeue::handle(self,request,&identity,now));
        }

        if path == super::stuck_tasks::PATH {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::stuck_tasks::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},now));
        }

        if matches!(path, super::automation_info::PATH | "/v1/automation") {
            return Some(super::automation_info::discovery(request));
        }
        if path == crate::cron::http::PATH {
            return Some(crate::cron::http::handle(request, now));
        }
        if super::session_view::route(path).is_some() {
            let secret = std::env::var("CODETETHER_SESSION_VIEW_SECRET").ok().filter(|s| !s.is_empty())
                .or_else(|| std::env::var("FORGEJO_WEBHOOK_SECRET").ok());
            return Some(super::session_view::handle(request, &self.database, now, secret.as_deref()));
        }
        if path == super::github_incident_http::PATH {
            return Some(super::github_incident_http::from_env(self, request));
        }
        if path == super::github_webhook::PATH {
            return Some(super::github_webhook::from_env(self, request));
        }
        if path == super::worker_cancellation::PATH {
            let identity=match self.authentication.authenticate(request) {Ok(i)=>i,Err(e)=>return Some(failure(e))};
            return Some(super::worker_cancellation::handle(request,&identity,&self.database,now,&|task:&crate::execution::AgentTask|self.execution_publisher.publish(task)));
        }
        if path == super::forgejo_legacy_cancel_http::PATH {
            return Some(super::forgejo_legacy_cancel_http::route(self, request));
        }
        if path == super::forgejo_owner_control::PATH {
            return Some(super::forgejo_owner_control::route(self, request));
        }
        if path == super::forgejo_recovery_http::PATH {
            return Some(super::forgejo_recovery_http::from_env(self, request));
        }
        if path == super::forgejo_remediation_http::PATH {
            return Some(super::forgejo_remediation_http::from_env(self, request));
        }
        if path == crate::forgejo::control::PATH {
            return Some(super::forgejo_control_http::from_env(self, request));
        }
        if path == super::forgejo_webhook::PATH {
            return Some(super::forgejo_webhook::from_env(self, request));
        }
        if path == super::stripe_webhook::PATH {
            return Some(super::stripe_webhook::from_env(request, &self.database, now));
        }
        if path == super::crash_reports::PATH {
            return Some(super::crash_reports::handle(request, &self.database));
        }
        if matches!(path, "/v1/a2a" | "/a2a/jsonrpc") {
            return Some(super::a2a_http::handle(self, request, now));
        }
        if super::workspace_upload::route(path).is_some() {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            let config=super::workspace_download::Config::from_env();
            return Some(super::workspace_upload::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},config.as_ref(),now));
        }
        if super::workspace_sync::route(path).is_some() {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            let config=super::workspace_download::Config::from_env();
            let gateway=super::workspace_sync::gateway_from_env();
            return Some(super::workspace_sync::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},config.as_ref(),gateway.as_ref(),now));
        }
        if super::workspace_download::route(path).is_some() {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            let config=super::workspace_download::Config::from_env();
            return Some(super::workspace_download::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},config.as_ref(),now));
        }
        if path == "/v1/agent/api-keys/sync" {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::provider_keys::retired_sync(&identity,&self.opa,&self.roles));
        }
        if path == super::provider_keys::probe::PATH {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            let config=super::provider_keys::probe::Config::from_env();
            return Some(super::provider_keys::probe::handle(request,&identity,&self.opa,&self.roles,config.as_ref()));
        }
        if super::git_credential_http::route(path).is_some() {
            let store=super::vault_status::configured_store_for("CODETETHER_GIT_VAULT_FILE");
            if request.method != "POST" {
                return Some(super::git_credential_management::handle(request,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},store.as_ref(),||self.authentication.authenticate(request)?.verify()));
            }
            let github=match crate::github::workspace_credentials::Config::from_env(){Ok(v)=>v,Err(_)=>return Some(super::execution_rest::failure(503,"github_credential_configuration_unavailable"))};
            return Some(super::git_credential_http::handle_with_github(request,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},store.as_ref(),now,github.as_ref(),|| {
                let identity=self.authentication.authenticate(request)?;
                let worker=worker_sync::IdentityVerifier::verify_worker(&identity).map_err(|e|match e {
                    worker_sync::Error::Unauthenticated=>AccessError::Unauthenticated,
                    worker_sync::Error::Forbidden=>AccessError::Forbidden,
                    _=>AccessError::Unavailable,
                })?;
                Ok((worker,identity.verify()?))
            }));
        }
        if super::provider_keys::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            let store=super::vault_status::configured_store();
            return Some(super::provider_keys::handle(request,&identity,&self.opa,&self.roles,store.as_ref(),now));
        }
        if path == super::vault_status::PATH {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            let store=super::vault_status::configured_store();
            return Some(super::vault_status::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},store.as_ref()));
        }
        if path == super::provider_catalog::PATH {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::provider_catalog::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if super::mcp_models::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::mcp_models::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if path == super::monitor_intervention::PATH {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::monitor_intervention::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},now));
        }
        if super::monitor_http::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::monitor_http::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if super::agent_status::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::agent_status::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if super::runtime_sessions::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::runtime_sessions::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if super::okr::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::okr::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if super::boards::http::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::boards::http::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if super::tickets::http::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::tickets::http::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if super::ticket_claim::http::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::ticket_claim::http::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if super::ticket_dispatch::prompt_http::recognizes(path) {
            let identity = match self.authentication.authenticate(request) { Ok(v) => v, Err(e) => return Some(failure(e)) };
            return Some(super::ticket_dispatch::prompt_http::handle(request, &identity, super::ticket_dispatch::http::DispatchServices {
                database: &self.database, opa: &self.opa, roles: &self.roles, routing: &self.routing, workers: &self.workers,
                publisher: |task: &crate::execution::AgentTask| self.execution_publisher.publish(task),
            }, now));
        }
        if super::ticket_dispatch::http::recognizes(path) {
            let identity = match self.authentication.authenticate(request) { Ok(v) => v, Err(e) => return Some(failure(e)) };
            return Some(super::ticket_dispatch::http::handle(request, &identity, super::ticket_dispatch::http::DispatchServices {
                database: &self.database, opa: &self.opa, roles: &self.roles, routing: &self.routing, workers: &self.workers,
                publisher: |task: &crate::execution::AgentTask| self.execution_publisher.publish(task),
            }, now));
        }
        if super::ticket_forgejo::http::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            return Some(super::ticket_forgejo::http::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if super::email_debug::recognizes(path) {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            let config=super::email_debug::Config::from_env();
            return Some(super::email_debug::handle(request,&identity,&self.opa,&self.roles,config.as_ref()));
        }
        if path == super::email_contact::PATH {
            let identity=match self.authentication.authenticate(request){Ok(v)=>v,Err(e)=>return Some(failure(e))};
            let Some(config)=super::email_contact::Config::from_env() else {return Some(super::execution_rest::failure(503,"contact_not_configured"))};
            return Some(super::email_contact::handle(request,&identity,&self.opa,&self.roles,&config));
        }
        if path == super::email_http::PATH {
            return Some(super::email_http::handle(self, request, now));
        }
        if path == "/mcp" {
            let config = self.mcp.as_ref()?;
            // Defer credential verification until protocol and origin checks
            // pass. Endpoint invokes this adapter once per request.
            struct Identity<'a, A>(&'a A, &'a Request);
            impl<A: Authenticate> IdentityVerifier for Identity<'_, A> {
                fn verify(&self) -> Result<Object, AccessError> {
                    let resource = crate::mcp::authorization::Config::from_env().ok();
                    super::mcp_auth::authenticate(self.0, self.1, resource.as_ref())?.verify()
                }
            }
            let identity = Identity(&self.authentication, request);
            let origins: Vec<_> = config.allowed_origins.iter().map(String::as_str).collect();
            let endpoint = crate::mcp::dispatch::Endpoint {
                identity: &identity,
                opa: &self.opa,
                roles: &self.roles,
                discovery: &config.discovery,
                allowed_origins: &origins,
            };
            let mut response = super::execution_http::handle_extended(
                &endpoint,
                request,
                &self.database,
                |task: &crate::execution::AgentTask| self.execution_publisher.publish(task),
                now,
                |call,user|super::mcp_ralph::invoke(call,user,self,now),
            );
            crate::mcp::authorization::challenge_from_env(&mut response);
            return Some(response);
        }
        let sync =
            worker_sync_http::route(path).is_some() || session_sync_http::route(path).is_some();
        let resume = resume_request::route(path).is_some();
        let read = conversation_http::active_messages_route(path).is_some()
            || history_http::route(path).is_some()
            || session_details_http::route(path).is_some()
            || session_listing_http::route(path).is_some();
        let workspace_registration = path == super::workspace_registration::PATH;
        let profile_assignment = super::profile_assignment::route(path).is_some();
        let definitions = super::agent_definition_http::route(path).is_some();
        let profiles = super::profile_http::route(path).is_some();
        let rules = super::rule_http::route(path).is_some();
        let health_config = super::health_http::route(path).is_some();
        let cronjob_trigger = super::cronjob_trigger::route(path).is_some();
        let cronjob_mutation = super::cronjob_mutation::route(path).is_some_and(|(_,toggle)| toggle || matches!(request.method.as_str(),"PUT"|"DELETE"));
        let cronjob_read = super::cronjob_read::route(path).is_some();
        let cronjob_history = super::cronjob_history::route(path).is_some();
        let marketing_playbooks = path == super::marketing_playbooks::PATH;
        let playbook_run = path.starts_with(super::playbook_http::PREFIX);
        let playbook_status = path == super::playbook_status::PATH;
        let conversion_stats = path == super::conversion_stats::PATH;
        let conversion_retry = path == super::conversion_retry::PATH;
        let funnel_state = path == super::funnel_state::PATH;
        let agent_identity = path == super::agent_identity_provision::PATH;
        let admin_rbac = super::admin_role_assignment::matches(path) || matches!(path, super::admin_rbac::ROLES | super::admin_rbac::SYNC | super::admin_rbac_users::USERS);
        let admin_policy = super::admin_policy::matches(path);
        let admin_instance_control = super::admin_instance_control::matches(path);
        let admin_dashboard = matches!(path, super::admin_dashboard::DASHBOARD | super::admin_dashboard::INSTANCES);
        let admin_health = path == super::admin_health::PATH;
        let admin_alerts = path == super::admin_metrics::ALERTS;
        let admin_email = super::admin_email::matches(path);
        let admin_directory = matches!(path, super::admin_directory::USERS | super::admin_directory::TENANTS);
        let marketing_status = path == super::marketing_status::PATH;
        let proactive_status = path == super::proactive_status::PATH;
        let decisions = path == super::decision_http::PATH || path == super::decision_http::MARKETING_PATH;
        let loop_control = super::loop_http::route(path).is_some();
        let tenant = matches!(path, "/v1/tenants/me" | super::tenant_stop_http::PATH);
        let tenant_admin = super::tenant_admin::matches(path);
        let workspace_message = super::workspace_message::route(path).is_some();
        let agent_stop = super::agent_stop::route(path).is_some();
        let workspace_watch = super::workspace_watch::route(path).is_some();
        let session_worker_status = super::session_worker_status::route(path).is_some();
        let workspace_status = super::workspace_agent_status::route(path).is_some();
        let workspaces = super::workspace_http::recognizes(path);
        let workers = super::worker_http::route(path).is_some();
        let heartbeat = super::worker_heartbeat::route(path).is_some();
        let unregister = super::worker_unregister::route(path).is_some();
        let execution = super::execution_rest::route(path).is_some();
        let extended_claim = super::extended_claim::recognizes(path);
        let claim = super::execution_claim_http::recognizes(path);
        let finish = super::execution_finish_http::recognizes(path);
        let renew = super::execution_renew_http::recognizes(path);
        let worker_run = super::worker_run::route(path).is_some();
        let silent_runs = path == super::silent_runs::PATH;
        let task_progress = super::task_progress::route(path).is_some();
        let task_output = super::task_output_http::route(path).is_some();
        let worker_input = super::worker_input::route(path).is_some();
        let pending = path == super::worker_pending::PATH;
        let runs = path == super::worker_runs::PATH;
        let agent_trigger = super::agent_trigger_http::route(path).is_some();
        let dispatch_create = path == super::dispatch_create::PATH;
        let dispatch_read = path.starts_with(super::dispatch_read::PREFIX);
        let automation_me = path == super::automation_info::ME;
        let automation_read = super::automation_read::recognizes(path);
        let queue_runs = super::queue_runs::recognizes(path);
        let queue_summary = path == super::queue_summary::PATH;
        let queue_admin = path == super::queue_admin::PATH;
        let workflow_monitor = path == super::workflow_monitor::PATH;
        let token_summary = path == super::token_summary::PATH;
        let token_limit = path == super::token_limit::PATH;
        let token_config = path == super::token_config::PATH;
        let token_pricing = path == super::token_pricing::PATH;
        let token_credits = path == super::token_credits::PATH;
        let billing_portal = matches!(path, super::billing_portal_http::PATH | super::billing_portal_http::CHECKOUT_PATH | super::tenant_portal::PATH | super::tenant_checkout::PATH);
        let user_profile = path == super::user_profile::PATH;
        let auth_logout=super::auth_logout::recognizes(path);
        let auth_session_reads=super::auth_session_reads::recognizes(path);
        let user_agent_sessions=super::user_agent_sessions::route(path).is_some();
        let user_workspaces=super::user_workspaces::route(path).is_some();
        let user_api_keys = super::user_api_keys::recognizes(path);
        let user_billing_status = path == super::user_billing_status::PATH;
        let tenant_subscription_write = matches!(path, super::tenant_subscription_write::CANCEL | super::tenant_subscription_write::CHANGE);
        let tenant_setup = path == super::tenant_setup::PATH;
        let tenant_invoices = path == super::tenant_invoices::PATH;
        let tenant_subscription_read = path == super::tenant_subscription_read::PATH;
        let billing_usage = path == super::billing_usage::PATH;
        let token_budget = path == super::token_budget::PATH;
        let transcript_ingest = super::transcript_ingest::route(path).is_some();
        let token_recent = path == super::token_recent::PATH;
        let finops_anomalies = path == super::finops_anomalies::PATH;
        let budget_check = path == super::finops_guard::PATH;
        let finops_evaluate = path == super::finops_evaluate::PATH;
        let finops_policies = path == super::finops_policies::PATH;
        let finops_forecast = path == super::finops_forecast::PATH;
        let finops_snapshots = path == super::finops_snapshots::PATH;
        let finops_generate = path == super::finops_generate::PATH;
        let finops_recommendations = super::finops_recommendations::matches(path);
        let finops_alerts = super::finops_alerts::route(path).is_some();
        let finops_costs = super::finops_costs::matches(path);
        let analytics_track = super::analytics_track::matches(path);
        let analytics_identity = path == super::analytics_identity::PATH;
        let analytics_queue = super::analytics_queue::matches(path);
        let analytics_reports = super::analytics_reports::route(path).is_some();
        if !sync
            && !resume
            && !read
            && !rules
            && !profiles
            && !definitions
            && !workspace_registration
            && !profile_assignment
            && !health_config
            && !cronjob_trigger
            && !cronjob_mutation
            && !cronjob_read
            && !cronjob_history
            && !playbook_status
            && !playbook_run
            && !marketing_playbooks
            && !conversion_stats
            && !conversion_retry
            && !funnel_state
            && !agent_identity
            && !admin_rbac
            && !admin_policy
            && !admin_instance_control
            && !admin_dashboard
            && !admin_health
            && !admin_alerts
            && !admin_email
            && !admin_directory
            && !marketing_status
            && !proactive_status
            && !decisions
            && !loop_control
            && !tenant
            && !tenant_admin
            && !workspace_message
            && !agent_stop
            && !workspace_watch
            && !session_worker_status
            && !workspace_status
            && !workspaces
            && !workers
            && !heartbeat
            && !unregister
            && !execution
            && !extended_claim
            && !claim
            && !finish
            && !renew
            && !worker_run
            && !silent_runs
            && !task_progress
            && !task_output
            && !worker_input
            && !pending
            && !runs
            && !queue_admin
            && !queue_summary
            && !agent_trigger
            && !dispatch_create
            && !dispatch_read
            && !automation_me
            && !automation_read
            && !queue_runs
            && !workflow_monitor
            && !token_summary
            && !token_limit
            && !token_config
            && !token_pricing
            && !token_credits
            && !billing_portal
            && !user_profile
            && !auth_logout
            && !auth_session_reads
            && !user_agent_sessions
            && !user_workspaces
            && !user_api_keys
            && !user_billing_status
            && !tenant_subscription_write
            && !tenant_setup
            && !tenant_invoices
            && !tenant_subscription_read
            && !billing_usage
            && !token_budget
            && !transcript_ingest
            && !token_recent
            && !finops_anomalies
            && !budget_check
            && !finops_evaluate
            && !finops_policies
            && !finops_forecast
            && !finops_snapshots
            && !finops_generate
            && !finops_recommendations
            && !finops_alerts
            && !finops_costs
            && !analytics_track
            && !analytics_identity
            && !analytics_queue
            && !analytics_reports
        {
            return None;
        }
        let identity = match self.authentication.authenticate(request) {
            Ok(identity) => identity,
            Err(error) => return Some(failure(error)),
        };
        if (budget_check || (super::finops_guard::requires_check(request) && !agent_trigger && !(path == super::automation_read::PATH && request.method == "POST")))
            && let Some(response) = super::finops_guard::handle(request, &identity, &self.database, now)
        {
            return Some(response);
        }
        if token_summary {
            return Some(super::token_summary::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now));
        }
        if token_limit {
            return Some(super::token_limit::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if token_config {
            return Some(super::token_config::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if token_pricing {
            return Some(super::token_pricing::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if token_credits {
            return Some(super::token_credits::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if billing_portal {
            return Some(super::billing_portal_http::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},now,self.billing_portal.as_ref()));
        }
        if user_api_keys {
            return Some(super::user_api_keys::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if auth_logout {
            return Some(match (super::auth_session_reads::configured_store(),super::auth_logout::Config::from_env()){
                (Ok(store),Ok(config))=>super::auth_logout::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},&store,&config,now),
                _=>super::execution_rest::failure(503,"logout_not_configured"),
            });
        }
        if auth_session_reads {
            return Some(match super::auth_session_reads::configured_store(){
                Ok(store)=>super::auth_session_reads::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},&store,now),
                Err(_)=>super::execution_rest::failure(503,"session_store_unavailable"),
            });
        }
        if user_agent_sessions {return Some(super::user_agent_sessions::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));}
        if user_workspaces {return Some(super::user_workspaces::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));}
        if user_profile {
            return Some(super::user_profile::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if user_billing_status {
            return Some(super::user_billing_status::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if tenant_subscription_write {
            return Some(super::tenant_subscription_write::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},now,self.tenant_billing.as_ref()));
        }
        if tenant_setup {
            return Some(super::tenant_setup::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},now,self.tenant_billing.as_ref()));
        }
        if tenant_invoices {
            return Some(super::tenant_invoices::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},self.tenant_billing.as_ref()));
        }
        if tenant_subscription_read {
            return Some(super::tenant_subscription_read::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},self.tenant_billing.as_ref()));
        }
        if billing_usage {
            return Some(super::billing_usage::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if token_budget {
            return Some(super::token_budget::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if transcript_ingest {
            return Some(super::transcript_ingest::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now));
        }
        if token_recent {
            return Some(super::token_recent::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if finops_anomalies {
            return Some(super::finops_anomalies::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now));
        }
        if workflow_monitor {
            return Some(super::workflow_monitor::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now));
        }
        if finops_evaluate {
            return Some(super::finops_evaluate::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now));
        }
        if finops_policies {
            return Some(super::finops_policies::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if finops_forecast {
            return Some(super::finops_forecast::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now));
        }
        if finops_snapshots {
            return Some(super::finops_snapshots::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now));
        }
        if finops_generate {
            return Some(super::finops_generate::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now));
        }
        if finops_recommendations {
            return Some(super::finops_recommendations::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if finops_alerts {
            return super::finops_alerts::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            });
        }
        if finops_costs {
            return Some(super::finops_costs::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now));
        }
        if analytics_track {
            return Some(super::analytics_track::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now));
        }
        if analytics_identity {
            return Some(super::analytics_identity::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if analytics_queue {
            return Some(super::analytics_queue::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if analytics_reports {
            return super::analytics_reports::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now);
        }
        if profile_assignment {
            return super::profile_assignment::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            });
        }
        if workspace_registration && request.method == "GET" {
            return super::workspace_http::handle(request, &identity, &self.database, &self.opa, &self.roles, now);
        }
        if workspace_registration {
            let worker_confirmation = std::str::from_utf8(&request.body).ok()
                .and_then(|s|crate::json::parse(s).ok())
                .is_some_and(|v|matches!(v,Value::Object(body) if body.get("worker_id").is_some_and(|v|*v!=Value::Null)));
            if worker_confirmation {
                return Some(super::workspace_registration::handle(request, &identity, &self.database, now));
            }
            return Some(super::workspace_request::handle(request, &identity, super::execution_create_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles, routing: &self.routing,
                publisher: |task: &crate::execution::AgentTask| self.execution_publisher.publish(task), workers: &self.workers,
            }, now));
        }
        if definitions {
            return super::agent_definition_http::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now);
        }
        if profiles {
            return super::profile_http::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, now);
        }
        if rules {
            return super::rule_http::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            },now);
        }
        if health_config {
            return super::health_http::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            },now);
        }
        if cronjob_read && request.path()=="/v1/cronjobs" && request.method=="POST" {
            return Some(super::cronjob_create::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            },super::cronjob_read::configured_driver(),now));
        }
        if cronjob_trigger { return Some(super::cronjob_trigger::handle(self,request,&identity,now)); }
        if cronjob_mutation {
            return Some(super::cronjob_mutation::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            },super::cronjob_read::configured_driver(),now));
        }
        if cronjob_read {
            return Some(super::cronjob_read::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            },super::cronjob_read::configured_driver()));
        }
        if cronjob_history {
            return Some(super::cronjob_history::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            }));
        }
        if conversion_retry {
            return Some(super::conversion_retry::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            },now));
        }
        if playbook_status {
            return Some(super::playbook_status::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            },now));
        }
        if playbook_run {
            return Some(super::playbook_http::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            },now));
        }
        if marketing_playbooks {
            return Some(super::marketing_playbooks::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            }));
        }
        if conversion_stats {
            return Some(super::conversion_stats::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            },now));
        }
        if funnel_state {
            return Some(super::funnel_state::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            }));
        }
        if agent_identity {
            return Some(super::agent_identity_provision::from_environment(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if admin_rbac {
            return Some(super::admin_rbac::from_environment(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if admin_policy {
            return Some(super::admin_policy::from_environment(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if admin_instance_control {
            return Some(super::admin_instance_control::from_environment(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if admin_dashboard {
            return Some(super::admin_dashboard::from_environment(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},now));
        }
        if admin_health {
            return Some(super::admin_health::from_environment(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if admin_alerts {
            return Some(super::admin_metrics::alerts(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},now));
        }
        if admin_email {
            return Some(super::admin_email::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if admin_directory {
            return Some(super::admin_directory::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));
        }
        if marketing_status {
            return Some(super::marketing_status::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},&self.loops,now));
        }
        if proactive_status {
            return Some(super::proactive_status::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            }, &self.loops));
        }
        if decisions {
            return Some(super::decision_http::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            }));
        }
        if loop_control {
            return super::loop_http::handle(request,&identity,super::loop_http::Services {
                database:&self.database,opa:&self.opa,roles:&self.roles,
            },now);
        }
        if queue_admin {
            return Some(super::queue_admin::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if queue_summary {
            return Some(super::queue_summary::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if agent_stop {return Some(super::agent_stop::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},self.local_runtime.as_ref()));}
        if workspace_watch {return Some(super::workspace_watch::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},now));}
        if session_worker_status {return Some(super::session_worker_status::from_environment(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));}
        if workspace_status {return Some(super::workspace_agent_status::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));}
        if agent_trigger {return Some(super::agent_trigger_http::from_environment(self,request,&identity,now));}
        if dispatch_create {return Some(super::dispatch_create::from_environment(self,request,&identity,now));}
        if dispatch_read {return Some(super::dispatch_read::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles}));}
        if automation_me {return Some(super::automation_info::me(request,&identity));}
        if path == super::automation_read::PATH && request.method == "POST" {return Some(super::automation_create::handle(self,request,&identity,now));}
        if automation_read && request.method == "DELETE" {
            return Some(super::automation_cancel::handle(request,&identity,super::loop_http::Services{database:&self.database,opa:&self.opa,roles:&self.roles},now,&|task: &crate::execution::AgentTask| self.execution_publisher.publish(task)));
        }
        if automation_read {
            return Some(super::automation_read::handle(request, &identity, super::loop_http::Services {database: &self.database, opa: &self.opa, roles: &self.roles}));
        }
        if queue_runs {
            return Some(super::queue_runs::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }));
        }
        if runs {
            return Some(super::worker_runs::handle(request, &identity, &self.database));
        }
        if pending || super::worker_pending::is_agent_poll(request) {
            return Some(super::worker_pending::handle(request, &identity, &self.database, now));
        }
        if silent_runs {
            return Some(super::silent_runs::handle(request, &identity, super::loop_http::Services { database: &self.database, opa: &self.opa, roles: &self.roles }, now));
        }
        if task_progress {
            return super::task_progress::handle(request, &identity, super::loop_http::Services { database: &self.database, opa: &self.opa, roles: &self.roles });
        }
        if task_output {
            return super::task_output_http::handle(request, &identity, super::loop_http::Services { database: &self.database, opa: &self.opa, roles: &self.roles }, now);
        }
        if worker_input {
            return super::worker_input::handle(request, &identity, &self.database, now);
        }
        if worker_run {
            return super::worker_run::handle(request, &identity, &self.database);
        }
        if extended_claim {
            return Some(super::extended_claim::handle(request, &identity, &self.database, now));
        }
        if renew {
            return super::execution_renew_http::handle(request, &identity, &self.database, now);
        }
        if finish {
            return super::execution_finish_http::handle(request, &identity, &self.database, now,
                &|task: &crate::execution::AgentTask| self.execution_publisher.publish(task), &self.routing.post_clone_jobs);
        }
        if claim {
            return super::execution_claim_http::handle(request, &identity, &self.database, now);
        }
        if (matches!(path, "/v1/agent/tasks" | "/mcp/v1/tasks") || matches!(super::execution_rest::route(path), Some(super::execution_rest::Route::WorkspaceList(_)))) && request.method == "POST" {
            return Some(super::execution_create_http::handle(request, &identity,
                super::execution_create_http::Services {
                    database: &self.database, opa: &self.opa, roles: &self.roles, routing: &self.routing, workers: &self.workers,
                    publisher: |task: &crate::execution::AgentTask| self.execution_publisher.publish(task),
                }, now));
        }
        if execution {
            return super::execution_rest::handle(
                request,
                &identity,
                super::execution_rest::Services {
                    database: &self.database,
                    opa: &self.opa,
                    roles: &self.roles,
                    publisher: |task: &crate::execution::AgentTask| {
                        self.execution_publisher.publish(task)
                    },
                },
                now,
            );
        }
        if path == "/v1/agent/workers/register" {
            return super::worker_registration_http::handle(
                request,
                &identity,
                &self.database,
                now,
            );
        }
        if unregister {
            return super::worker_unregister::handle(
                request,
                &identity,
                &self.database,
                &self.workers,
            );
        }
        if heartbeat {
            return super::worker_heartbeat::handle(request, &identity, &self.database, now);
        }
        if workers {
            return super::worker_http::handle(
                request,
                &identity,
                super::worker_http::Services {
                    database: &self.database,
                    opa: &self.opa,
                    roles: &self.roles,
                    workers: &self.workers,
                },
                now,
            );
        }
        if workspaces && request.method == "DELETE" {
            return Some(super::workspace_remove_http::handle(request, &identity, super::loop_http::Services {
                database: &self.database, opa: &self.opa, roles: &self.roles,
            }, self.local_runtime.as_ref()));
        }
        if workspaces {
            return super::workspace_http::handle(
                request,
                &identity,
                &self.database,
                &self.opa,
                &self.roles,
                now,
            );
        }
        if path == super::tenant_stop_http::PATH {
            return Some(super::tenant_stop_http::handle(request, &identity, super::loop_http::Services {database: &self.database, opa: &self.opa, roles: &self.roles}));
        }
        if tenant_admin {
            return Some(super::tenant_admin::handle(request, &identity, super::loop_http::Services {database: &self.database, opa: &self.opa, roles: &self.roles}));
        }
        if tenant {
            return super::tenant_http::handle(request, &identity, &self.database, &self.roles);
        }
        let connect = || {
            Database::from_config(&self.database)
        };
        let reads = match connect() {
            Ok(database) => database,
            Err(_) => return Some(failure(AccessError::Unavailable)),
        };
        if read && !sync && !resume {
            return conversation_http::read(request, &identity, &self.opa, &self.roles, &reads);
        }
        let mut writes = match connect() {
            Ok(database) => database,
            Err(_) => return Some(failure(AccessError::Unavailable)),
        };
        if sync {
            conversation_http::SyncEndpoint {
                identity: &identity,
                worker_identity: &identity,
                opa: &self.opa,
                roles: &self.roles,
                reads: &reads,
                writes: &mut writes,
                usage: &self.database,
            }
            .handle(request, now)
        } else {
            let mut endpoint = conversation_http::ResumeEndpoint {
                identity: &identity,
                opa: &self.opa,
                roles: &self.roles,
                reads: &reads,
                writes: &mut writes,
                workers: &self.workers,
                routing: &self.routing,
                local_bearer: self.local_bearer.as_deref(),
                local_runtime: self.local_runtime.as_ref(),
            };
            if workspace_message {Some(super::workspace_message::handle(request,&mut endpoint,&self.database,now))}else{endpoint.handle(request,now)}
        }
    }
}
fn failure(error: AccessError) -> Response {
    let (status, detail) = match error {
        AccessError::Unauthenticated => (401, "unauthenticated"),
        AccessError::Forbidden => (403, "forbidden"),
        AccessError::Unavailable => (503, "conversation_unavailable"),
    };
    let mut response = Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    );
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
