//! Explicit classification of the legacy marketing tool surface.
use super::{
    Error,
    config::{Binding, Config},
};
use crate::{
    json::{Object, Value},
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
};

pub fn permission(name: &str) -> Result<&'static str, Error> {
    match name {
        "spotless_get_top_creatives"
        | "spotless_analyze_creative_performance"
        | "spotless_get_campaign_metrics"
        | "spotless_list_campaigns"
        | "spotless_list_automations"
        | "spotless_get_trash_zone_zips"
        | "spotless_get_unified_metrics"
        | "spotless_get_roi_metrics"
        | "spotless_get_channel_performance"
        | "spotless_thompson_sample_budget"
        | "spotless_get_conversion_attribution" => Ok("proactive:read"),
        "spotless_generate_creative"
        | "spotless_batch_generate_creatives"
        | "spotless_create_campaign"
        | "spotless_update_campaign_status"
        | "spotless_update_campaign_budget"
        | "spotless_create_automation"
        | "spotless_trigger_automation"
        | "spotless_update_automation_status"
        | "spotless_create_geo_audience"
        | "spotless_create_lookalike_audience"
        | "spotless_create_custom_audience"
        | "spotless_sync_facebook_metrics"
        | "spotless_sync_tiktok_metrics"
        | "spotless_sync_google_metrics"
        | "spotless_send_facebook_conversion"
        | "spotless_send_tiktok_event" => Ok("admin:access"),
        _ => Err(Error::UnknownTool),
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denied {
    Identity,
    Forbidden,
    Unavailable,
}
/// This receipt cannot be manufactured from tool arguments. Reauthorize before
/// every upstream stage; an earlier receipt does not make permission permanent.
pub struct Authorized<'a> {
    binding: &'a Binding,
    tenant: String,
    user: String,
}
impl<'a> Authorized<'a> {
    pub fn binding(&self) -> &'a Binding {
        self.binding
    }
    pub fn tenant(&self) -> &str {
        &self.tenant
    }
    pub fn user(&self) -> &str {
        &self.user
    }
}
pub fn authorize<'a>(
    config: &'a Config,
    identity: &impl IdentityVerifier,
    opa: &Opa,
    roles: &RoleConfig,
    name: &str,
) -> Result<Authorized<'a>, Denied> {
    let permission = permission(name).map_err(|_| Denied::Forbidden)?;
    let user = identity.verify().map_err(|_| Denied::Identity)?;
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return Err(Denied::Forbidden);
    };
    let binding = config.for_tenant(tenant).ok_or(Denied::Forbidden)?;
    let resource = Object::from([
        ("type".into(), Value::String("marketing_account".into())),
        ("tenant_id".into(), Value::String(tenant.clone())),
        ("account_id".into(), Value::String(binding.account().into())),
    ]);
    let input = build_input(&user, permission, &resource, roles).map_err(|_| Denied::Identity)?;
    let Some(Value::Object(subject)) = input.get("user") else {
        return Err(Denied::Identity);
    };
    let Some(Value::String(user_id)) = subject.get("user_id") else {
        return Err(Denied::Identity);
    };
    match opa.evaluate(Rule::Access, &input) {
        Ok(true) => Ok(Authorized {
            binding,
            tenant: tenant.clone(),
            user: user_id.clone(),
        }),
        Ok(false) => Err(Denied::Forbidden),
        Err(_) => Err(Denied::Unavailable),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_catalog_tool_has_explicit_permission() {
        let mut reads = 0;
        let mut writes = 0;
        for definition in super::super::definitions() {
            let Value::Object(d) = definition else {
                panic!()
            };
            let Value::String(name) = &d["name"] else {
                panic!()
            };
            match permission(name).unwrap() {
                "proactive:read" => reads += 1,
                "admin:access" => writes += 1,
                _ => panic!(),
            }
        }
        assert_eq!((reads, writes), (11, 16));
        assert!(permission("spotless_get_unrecognized").is_err());
        assert_eq!(
            permission("spotless_update_campaign_budget"),
            Ok("admin:access")
        );
    }
}
