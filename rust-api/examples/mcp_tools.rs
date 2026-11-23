//! Calls the existing MCP protocol; requires explicit local API credentials.
use codetether_api::{
    json::{self, Value},
    mcp::client::Client,
};
use std::{net::SocketAddr, time::Duration};
fn main() {
    if let Err(message) = run() {
        eprintln!("{message}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.as_slice() == ["--help"] || args.is_empty() {
        println!(
            "Usage: mcp_tools discover | list [cursor] | call TOOL JSON_OBJECT\nSet CODETETHER_API_ADDR to a loopback socket and CODETETHER_API_TOKEN to a bearer token."
        );
        return Ok(());
    }
    let address: SocketAddr = std::env::var("CODETETHER_API_ADDR")
        .map_err(|_| "CODETETHER_API_ADDR is required")?
        .parse()
        .map_err(|_| "CODETETHER_API_ADDR must be a socket address")?;
    let token =
        std::env::var("CODETETHER_API_TOKEN").map_err(|_| "CODETETHER_API_TOKEN is required")?;
    let mut client = Client::new(address, &token, Duration::from_secs(30))
        .map_err(|_| "Invalid local API configuration")?;
    let result = match args[0].as_str() {
        "discover" if args.len() == 1 => client.discover(),
        "list" if args.len() <= 2 => client.list(args.get(1).map(String::as_str)),
        "call" if args.len() == 3 => {
            let value = json::parse(&args[2]).map_err(|_| "Tool arguments must be valid JSON")?;
            let Value::Object(arguments) = value else {
                return Err("Tool arguments must be a JSON object".into());
            };
            client.call(&args[1], arguments)
        }
        _ => return Err("Invalid arguments; use --help".into()),
    }
    .map_err(|e| format!("MCP request failed: {e:?}; no retry was attempted"))?;
    let failed = result.get("isError") == Some(&Value::Bool(true));
    println!("{}", json::encode(&Value::Object(result)));
    if failed {
        return Err("The tool returned an error".into());
    }
    Ok(())
}
