//! Resume a complete Vault-backed signup attempt through native provisioning.
use super::{
    execution_claim::Error, tenant_provisioning, tenant_provisioning_secrets::Services,
    tenant_signup,
};
use crate::{
    identity::{
        keycloak_service_account::Account,
        tenant_realm::{Import, Input},
    },
    json::{Object, Value},
    tenant_signup::{Attempt, storage},
    vault::{self, Version},
};
#[derive(Clone, Copy)]
pub struct Realm<'a> {
    pub domain: &'a str,
    pub web_redirects: &'a [&'a str],
    pub web_origins: &'a [&'a str],
    pub mobile_redirects: &'a [&'a str],
}
#[derive(Clone, Copy)]
pub struct Dns<'a> {
    pub config: &'a crate::cloudflare::Config,
    pub client: &'a crate::http::client::LocalClient,
}
#[derive(Clone, Copy)]
pub struct Instance<'a> {
    pub probe: Option<&'a crate::http::client::proxy::ProbeProxy>,
    pub client: &'a crate::http::client::LocalClient,
    pub cluster: &'a str,
    pub config: crate::tenant_instance::Config<'a>,
    pub gateway_controller: Option<&'a str>,
    pub service_account: Option<&'a crate::tenant_instance::api::ServiceAccount>,
    pub secret_copies: &'a [crate::tenant_instance::secret::Copy],
}
fn vault_error(error: vault::Error) -> Error {
    match error {
        vault::Error::Invalid => Error::Invalid,
        vault::Error::Forbidden => Error::Forbidden,
        _ => Error::Unavailable,
    }
}
/// Authorize the exact Vault version before loading it. The attempt callback
/// must then authorize its full user/tenant/plan intent and configured realm.
/// Both policies are rechecked during the workflow. No new IDs or secrets are
/// generated here, and no missing version is replaced by a newer one.
pub fn run(
    services: Services<'_>,
    version: &Version,
    realm: Realm<'_>,
    dns: Option<Dns<'_>>,
    instance: Option<Instance<'_>>,
    mut authorize: impl FnMut(&Attempt) -> bool,
    mut authorize_secret: impl FnMut(&Version) -> bool,
) -> Result<Object, Error> {
    let attempt = storage::load(services.vault, version, || authorize_secret(version))
        .map_err(|e| match e {
            storage::Error::Invalid => Error::Invalid,
            storage::Error::Vault(e) => vault_error(e),
        })?
        .ok_or(Error::Unavailable)?;
    let mut allowed = || {
        authorize(&attempt)
            && authorize_secret(version)
            && authorize_secret(services.service_secret)
    };
    if !allowed() {
        return Err(Error::Forbidden);
    }
    let import = Import::new(Input {
        slug: &attempt.slug,
        domain: realm.domain,
        tenant_id: &attempt.tenant_id,
        operation_id: &attempt.operation_id,
        admin_id: &attempt.user_id,
        email: &attempt.input.admin_email,
        password: attempt.input.password(),
        first_name: attempt
            .input
            .local_account
            .as_ref()
            .and_then(|p| p.first_name.as_deref())
            .unwrap_or(""),
        last_name: attempt
            .input
            .local_account
            .as_ref()
            .and_then(|p| p.last_name.as_deref())
            .unwrap_or(""),
        email_verified: false,
        api_secret: attempt.api_secret(),
        web_redirects: realm.web_redirects,
        web_origins: realm.web_origins,
        mobile_redirects: realm.mobile_redirects,
    })
    .map_err(|_| Error::Invalid)?;
    let service = services
        .vault
        .read(services.service_secret, &mut allowed)
        .map_err(vault_error)?
        .ok_or(Error::Unavailable)?;
    let Some(Value::String(secret)) = service.data().get("value") else {
        return Err(Error::Invalid);
    };
    if secret.is_empty() {
        return Err(Error::Invalid);
    }
    let reference = version.reference();
    // Both credentials are in this immutable bundle. The realm manifest binds
    // their field meanings; only the version reference enters the journal.
    let request = tenant_provisioning::Request {
        user: &attempt.user_id,
        display_name: &attempt.input.org_name,
        plan: attempt.input.plan,
        password_version: &reference,
        api_secret_version: &reference,
    };
    tenant_signup::prepare_account(
        services.database,
        &import,
        request,
        attempt
            .input
            .local_account
            .as_ref()
            .map(|p| (attempt.input.password(), p)),
        &mut allowed,
    )?;
    let mut result = tenant_provisioning::run_service_account(
        services.database,
        &import,
        request,
        services.keycloak,
        Account {
            realm: services.service_realm,
            client_id: services.service_client,
            secret,
        },
        &mut allowed,
    )?;
    if let Some(dns) = dns {
        super::tenant_dns::setup(
            services.database,
            dns.config,
            dns.client,
            &attempt.slug,
            &attempt.tenant_id,
            &mut allowed,
        )?;
        let hostname = dns
            .config
            .hostname(&attempt.slug, &attempt.tenant_id)
            .map_err(|_| Error::Invalid)?;
        result.insert(
            "instance_url".into(),
            Value::String(format!("https://{hostname}")),
        );
        result.insert("provisioning_status".into(), Value::String("shared".into()));
    }
    if let Some(instance) = instance {
        use crate::{instance_scaling::Plan as Tier, tenant_instance::Scope, tenant_signup::Plan};
        let observed = super::tenant_instance_provisioning::run(
            services.database,
            instance.client,
            super::tenant_instance_provisioning::Request {
                cluster: instance.cluster,
                scope: Scope {
                    tenant: &attempt.tenant_id,
                    user: &attempt.user_id,
                    slug: &attempt.slug,
                },
                config: instance.config,
                tier: match attempt.input.plan {
                    Plan::Free => Tier::Free,
                    Plan::Pro => Tier::Pro,
                    Plan::Enterprise => Tier::Enterprise,
                },
                operation: &attempt.operation_id,
                gateway_controller: instance.gateway_controller,
                secret_copies: instance.secret_copies,
                service_account: instance.service_account,
                probe: instance.probe,
            },
            &mut allowed,
        )?;
        let state = observed.status();
        result.insert(
            "instance_namespace".into(),
            Value::String(observed.namespace),
        );
        result.insert(
            "instance_url".into(),
            Value::String(format!("https://{}", observed.hostname)),
        );
        result.insert("provisioning_status".into(), Value::String(state.into()));
    }
    result.insert("user_id".into(), Value::String(attempt.user_id.clone()));
    Ok(result)
}
