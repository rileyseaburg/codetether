//! Resolve immutable Vault versions before invoking native tenant provisioning.
//! Operator-owned service configuration is separate from the signup profile.
use super::{execution_claim::Error, tenant_provisioning, usage::Config};
use crate::{
    http::client::LocalClient,
    identity::{
        keycloak_service_account::Account,
        tenant_realm::{Import, Input},
    },
    json::{Object, Value},
    vault::{Secret, Store, Version},
};
#[derive(Clone, Copy)]
pub struct Profile<'a> {
    pub slug: &'a str,
    pub domain: &'a str,
    pub tenant_id: &'a str,
    pub operation_id: &'a str,
    pub admin_id: &'a str,
    pub email: &'a str,
    pub first_name: &'a str,
    pub last_name: &'a str,
    pub email_verified: bool,
    pub web_redirects: &'a [&'a str],
    pub web_origins: &'a [&'a str],
    pub mobile_redirects: &'a [&'a str],
}
impl Profile<'_> {
    fn input<'a>(&'a self, password: &'a str, api_secret: &'a str) -> Input<'a> {
        Input {
            slug: self.slug,
            domain: self.domain,
            tenant_id: self.tenant_id,
            operation_id: self.operation_id,
            admin_id: self.admin_id,
            email: self.email,
            password,
            first_name: self.first_name,
            last_name: self.last_name,
            email_verified: self.email_verified,
            api_secret,
            web_redirects: self.web_redirects,
            web_origins: self.web_origins,
            mobile_redirects: self.mobile_redirects,
        }
    }
}
pub struct Services<'a> {
    pub database: &'a Config,
    pub vault: &'a Store,
    pub keycloak: &'a LocalClient,
    pub service_realm: &'a str,
    pub service_client: &'a str,
    pub service_secret: &'a Version,
}
pub struct Request<'a> {
    pub user: &'a str,
    pub display_name: &'a str,
    pub plan: crate::tenant_signup::Plan,
    pub profile: Profile<'a>,
    pub password: &'a Version,
    pub api_secret: &'a Version,
}
fn value(secret: &Secret) -> Result<&str, Error> {
    match secret.data().get("value") {
        Some(Value::String(s)) if !s.is_empty() => Ok(s),
        _ => Err(Error::Invalid),
    }
}
/// The first callback authorizes the full user/tenant/realm request. The second
/// authorizes each exact secret version. Both are rechecked during loading and
/// before every subsequent workflow action; secrets remain local to this call.
pub fn run(
    services: Services<'_>,
    request: Request<'_>,
    mut authorize: impl FnMut() -> bool,
    mut authorize_secret: impl FnMut(&Version) -> bool,
) -> Result<Object, Error> {
    run_inner(
        services,
        request,
        &mut authorize,
        &mut authorize_secret,
        false,
    )
}
/// Enroll a new, unverified Keycloak user before running realm provisioning.
/// The caller must authorize/rate-limit signup and retain the attempt's IDs and
/// exact secret versions; possession of an email address is not authorization.
pub fn signup(
    services: Services<'_>,
    request: Request<'_>,
    mut authorize: impl FnMut() -> bool,
    mut authorize_secret: impl FnMut(&Version) -> bool,
) -> Result<Object, Error> {
    if request.profile.email_verified || request.user != request.profile.admin_id {
        return Err(Error::Invalid);
    }
    run_inner(
        services,
        request,
        &mut authorize,
        &mut authorize_secret,
        true,
    )
}
fn run_inner(
    services: Services<'_>,
    request: Request<'_>,
    authorize: &mut impl FnMut() -> bool,
    authorize_secret: &mut impl FnMut(&Version) -> bool,
    signup: bool,
) -> Result<Object, Error> {
    // Validate public input before fetching credentials. These placeholders are
    // discarded and never sent, stored, or used as fallback credentials.
    if ![request.user, request.display_name]
        .iter()
        .all(|s| !s.is_empty() && s.len() <= 255 && !s.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    Import::new(
        request
            .profile
            .input("validation-only", "validation-only-api-secret-placeholder"),
    )
    .map_err(|_| Error::Invalid)?;
    let versions = [
        request.password,
        request.api_secret,
        services.service_secret,
    ];
    let mut allowed = || authorize() && versions.iter().all(|v| authorize_secret(v));
    let mut read = |version| -> Result<Secret, Error> {
        services
            .vault
            .read(version, &mut allowed)
            .map_err(|error| match error {
                crate::vault::Error::Invalid => Error::Invalid,
                crate::vault::Error::Forbidden => Error::Forbidden,
                _ => Error::Unavailable,
            })?
            .ok_or(Error::Unavailable)
    };
    let password = read(request.password)?;
    let api_secret = read(request.api_secret)?;
    let service_secret = read(services.service_secret)?;
    let import = Import::new(
        request
            .profile
            .input(value(&password)?, value(&api_secret)?),
    )
    .map_err(|_| Error::Invalid)?;
    let password_version = request.password.reference();
    let api_secret_version = request.api_secret.reference();
    if signup {
        super::tenant_signup::prepare(
            services.database,
            &import,
            tenant_provisioning::Request {
                user: request.user,
                display_name: request.display_name,
                plan: request.plan,
                password_version: &password_version,
                api_secret_version: &api_secret_version,
            },
            &mut allowed,
        )?;
    }
    tenant_provisioning::run_service_account(
        services.database,
        &import,
        tenant_provisioning::Request {
            user: request.user,
            display_name: request.display_name,
            plan: request.plan,
            password_version: &password_version,
            api_secret_version: &api_secret_version,
        },
        services.keycloak,
        Account {
            realm: services.service_realm,
            client_id: services.service_client,
            secret: value(&service_secret)?,
        },
        allowed,
    )
}
