//! Authenticated MCP dispatch. The handler must additionally authorize each tool
//! and its resources; mcp:write alone is not permission to execute arbitrary work.
use super::{Discovery, Request, failure};
use crate::{
    http::{Request as HttpRequest, Response},
    json::{Object, Value},
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
    protocol::rpc::tasks::AccessError,
};

#[derive(Debug, PartialEq, Eq)]
pub enum HandlerError {
    InvalidParams,
    Unsupported,
    Unavailable,
    Unauthorized,
    Forbidden,
}

pub struct Endpoint<'a, I: IdentityVerifier> {
    pub identity: &'a I,
    pub opa: &'a Opa,
    pub roles: &'a RoleConfig,
    pub discovery: &'a Discovery,
    pub allowed_origins: &'a [&'a str],
}
impl<I: IdentityVerifier> Endpoint<'_, I> {
    /// The identity verifier is bound to this HTTP request's credentials. Never
    /// reuse one verifier across callers or construct it from MCP clientInfo.
    /// Tools receive only the verified context. No handler runs on policy failure.
    pub fn handle<F>(&self, http: &HttpRequest, invoke: F) -> Response
    where
        F: FnOnce(&Request, &Object) -> Result<Object, HandlerError>,
    {
        let call = match super::http::parse(http, self.allowed_origins) {
            Ok(call) => call,
            Err(response) => return response,
        };
        let reject = |status, code, message| {
            Response::json(
                status,
                &failure(Some(call.id.clone()), code, message).to_value(),
            )
        };
        let user = match self.identity.verify() {
            Ok(user) => user,
            Err(AccessError::Unauthenticated) => {
                return reject(401, -32600, "Authentication required");
            }
            Err(AccessError::Forbidden) => return reject(403, -32600, "Access denied"),
            Err(AccessError::Unavailable) => return reject(503, -32603, "Identity unavailable"),
        };
        let permission = match call.method.as_str() {
            "server/discover" | "tools/list" => "mcp:read",
            "tools/call" => "mcp:write",
            _ => return reject(404, -32601, "Method not found"),
        };
        let Some(Value::String(tenant)) = user.get("tenant_id") else {
            return reject(403, -32600, "Tenant required");
        };
        if tenant.is_empty() {
            return reject(403, -32600, "Tenant required");
        }
        let resource = Object::from([("tenant_id".into(), Value::String(tenant.clone()))]);
        let input = match build_input(&user, permission, &resource, self.roles) {
            Ok(input) => input,
            Err(_) => return reject(401, -32600, "Invalid identity context"),
        };
        match self.opa.evaluate(Rule::Access, &input) {
            Ok(true) => {}
            Ok(false) => return reject(403, -32600, "Access denied"),
            Err(_) => return reject(503, -32603, "Policy unavailable"),
        }
        if call.method == "server/discover" {
            return match self.discovery.respond(&call) {
                Ok(value) => Response::json(200, &value),
                Err(error) => Response::json(400, &error.to_value()),
            };
        }
        let result = match invoke(&call, &user) {
            Ok(result) => result,
            Err(HandlerError::InvalidParams) => return reject(400, -32602, "Invalid params"),
            Err(HandlerError::Unsupported) => return reject(404, -32601, "Method not found"),
            Err(HandlerError::Unavailable) => return reject(503, -32603, "Handler unavailable"),
            Err(HandlerError::Unauthorized) => {
                return reject(401, -32600, "Authentication required");
            }
            Err(HandlerError::Forbidden) => return reject(403, -32600, "Access denied"),
        };
        // Do not accidentally send a legacy result or silently convert an
        // unfinished operation into a successful complete result.
        if !matches!(result.get("resultType"), Some(Value::String(kind)) if kind == "complete" || kind == "input_required")
        {
            return reject(500, -32603, "Invalid handler result");
        }
        Response::json(
            200,
            &Value::Object(Object::from([
                ("jsonrpc".into(), Value::String("2.0".into())),
                ("id".into(), call.id),
                ("result".into(), Value::Object(result)),
            ])),
        )
    }
}
