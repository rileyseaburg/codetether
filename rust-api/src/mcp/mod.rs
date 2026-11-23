//! MCP 2026-07-28 request metadata and discovery. Transport bindings and tool
//! execution are separate; client metadata is never authenticated identity.
use crate::json::{self, Object, Value};
pub mod dispatch;
pub mod authorization;
mod execution_endpoint;
pub mod http;
pub mod task_tools;

pub const VERSION: &str = "2026-07-28";
pub const PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub const CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
pub const SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    pub id: Option<Value>,
    pub code: i32,
    pub message: &'static str,
    pub data: Option<Value>,
}
impl Error {
    pub fn to_value(&self) -> Value {
        let mut error = Object::from([
            ("code".into(), Value::from(i64::from(self.code))),
            ("message".into(), Value::String(self.message.into())),
        ]);
        if let Some(data) = &self.data {
            error.insert("data".into(), data.clone());
        }
        let mut response = Object::from([
            ("jsonrpc".into(), Value::String("2.0".into())),
            ("error".into(), Value::Object(error)),
        ]);
        if let Some(id) = &self.id {
            response.insert("id".into(), id.clone());
        }
        Value::Object(response)
    }
}
fn failure(id: Option<Value>, code: i32, message: &'static str) -> Error {
    Error {
        id,
        code,
        message,
        data: None,
    }
}

// JSON has one number type. Accept integral decimal/exponent spellings without
// rounding a fractional ID or losing an integer beyond f64's exact range.
fn integer(number: &crate::json::Number) -> bool {
    let (mantissa, exponent) =
        number
            .as_str()
            .split_once(['e', 'E'])
            .map_or((number.as_str(), 0_i64), |(m, e)| {
                (
                    m,
                    e.parse().unwrap_or(if e.starts_with('-') {
                        i64::MIN
                    } else {
                        i64::MAX
                    }),
                )
            });
    let fraction = mantissa.split_once('.').map_or(0, |(_, f)| f.len()) as i64;
    let scale = exponent.saturating_sub(fraction);
    if scale >= 0 || mantissa.bytes().all(|b| matches!(b, b'0' | b'.' | b'-')) {
        return true;
    }
    let zeros = mantissa
        .bytes()
        .rev()
        .filter(|b| *b != b'.')
        .take_while(|b| *b == b'0')
        .count() as i64;
    zeros >= scale.saturating_neg()
}

/// A single request, not a notification or batch. Required metadata is checked
/// independently on every call; optional method/capability schemas belong to
/// their handlers. Never use the supplied clientInfo for access control.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: Value,
    pub method: String,
    pub params: Object,
    pub metadata: Object,
    pub client_capabilities: Object,
}
impl Request {
    pub fn parse(text: &str) -> Result<Self, Error> {
        let request = Self::parse_unversioned(text)?;
        request.require_current()?;
        Ok(request)
    }

    // HTTP validates mirrored headers before deciding whether this version is supported.
    pub(super) fn parse_unversioned(text: &str) -> Result<Self, Error> {
        let value = json::parse(text).map_err(|_| failure(None, -32700, "Parse error"))?;
        let Value::Object(row) = value else {
            return Err(failure(None, -32600, "Invalid request"));
        };
        let id = row
            .get("id")
            .filter(|id| match id {
                Value::String(_) => true,
                // Keep integer IDs lossless, including values beyond f64 precision.
                Value::Number(n) => integer(n),
                _ => false,
            })
            .cloned();
        if row.get("jsonrpc") != Some(&Value::String("2.0".into())) || id.is_none() {
            return Err(failure(id, -32600, "Invalid request"));
        }
        let Some(Value::String(method)) = row.get("method") else {
            return Err(failure(id, -32600, "Invalid request"));
        };
        // Explicitly diagnose the removed handshake for clients unable to upgrade.
        if method == "initialize" {
            return Err(failure(
                id,
                -32601,
                "initialize is unsupported; use MCP 2026-07-28 per-request metadata",
            ));
        }
        let invalid = || failure(id.clone(), -32602, "Invalid params");
        let Some(Value::Object(params)) = row.get("params") else {
            return Err(invalid());
        };
        let Some(Value::Object(metadata)) = params.get("_meta") else {
            return Err(invalid());
        };
        let Some(Value::String(_)) = metadata.get(PROTOCOL_VERSION) else {
            return Err(invalid());
        };
        let Some(Value::Object(capabilities)) = metadata.get(CLIENT_CAPABILITIES) else {
            return Err(invalid());
        };
        Ok(Self {
            id: id.unwrap(),
            method: method.clone(),
            params: params.clone(),
            metadata: metadata.clone(),
            client_capabilities: capabilities.clone(),
        })
    }

    pub(super) fn require_current(&self) -> Result<(), Error> {
        let Some(Value::String(version)) = self.metadata.get(PROTOCOL_VERSION) else {
            return Err(failure(Some(self.id.clone()), -32602, "Invalid params"));
        };
        if version == VERSION {
            return Ok(());
        }
        let mut error = failure(
            Some(self.id.clone()),
            -32022,
            "Unsupported protocol version",
        );
        error.data = Some(Value::Object(Object::from([
            (
                "supported".into(),
                Value::Array(vec![Value::String(VERSION.into())]),
            ),
            ("requested".into(), Value::String(version.clone())),
        ])));
        Err(error)
    }
}

/// Explicitly supplied capabilities must describe installed handlers only.
/// No tools, transports, extensions or authentication are enabled by this data.
pub struct Discovery {
    pub name: String,
    pub version: String,
    pub capabilities: Object,
    pub instructions: Option<String>,
}
impl Discovery {
    pub fn respond(&self, request: &Request) -> Result<Value, Error> {
        if request.method != "server/discover" {
            return Err(failure(
                Some(request.id.clone()),
                -32601,
                "Method not found",
            ));
        }
        if request.params.keys().any(|key| key != "_meta") {
            return Err(failure(Some(request.id.clone()), -32602, "Invalid params"));
        }
        let info = Value::Object(Object::from([
            ("name".into(), Value::String(self.name.clone())),
            ("version".into(), Value::String(self.version.clone())),
        ]));
        let mut result = Object::from([
            ("resultType".into(), Value::String("complete".into())),
            (
                "supportedVersions".into(),
                Value::Array(vec![Value::String(VERSION.into())]),
            ),
            (
                "capabilities".into(),
                Value::Object(self.capabilities.clone()),
            ),
            (
                "_meta".into(),
                Value::Object(Object::from([(SERVER_INFO.into(), info)])),
            ),
        ]);
        if let Some(instructions) = &self.instructions {
            result.insert("instructions".into(), Value::String(instructions.clone()));
        }
        Ok(Value::Object(Object::from([
            ("jsonrpc".into(), Value::String("2.0".into())),
            ("id".into(), request.id.clone()),
            ("result".into(), Value::Object(result)),
        ])))
    }
}

#[cfg(test)]
mod tests;

pub mod catalog;

pub mod agent_card;

pub mod client;
