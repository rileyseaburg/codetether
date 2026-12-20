//! Static read schemas. Example: `codetether_api::postgres::mcp_boards::definitions();`
use crate::json::{self, Value};
/// Four read definitions; example: `assert_eq!(codetether_api::postgres::mcp_boards::definitions().len(), 13);`
pub(super) fn definitions() -> Vec<Value> {
    let Value::Array(tools) = json::parse(r#"[
        {"name":"board_list","description":"List boards in the verified tenant.","inputSchema":{"type":"object","properties":{"include_archived":{"type":"boolean"}},"required":[],"additionalProperties":false}},
        {"name":"board_get","description":"Get a board by ID or key.","inputSchema":{"type":"object","properties":{"board":{"type":"string"}},"required":["board"],"additionalProperties":false}},
        {"name":"ticket_list","description":"List tickets in a board; priority is 0..4 and limit is 1..200.","inputSchema":{"type":"object","properties":{"board":{"type":"string"},"category":{"type":"string"},"label":{"type":"string"},"target_agent_name":{"type":"string"},"priority":{"type":"integer"},"claimable_only":{"type":"boolean"},"limit":{"type":"integer"}},"required":["board"],"additionalProperties":false}},
        {"name":"ticket_get","description":"Get a ticket by ID or key, including its links and comments.","inputSchema":{"type":"object","properties":{"ticket":{"type":"string"}},"required":["ticket"],"additionalProperties":false}}
    ]"#).expect("static board read schemas") else { unreachable!() };
    tools
}