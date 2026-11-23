//! Explicit operator reporting, inspection and acknowledgement recovery.
use codetether_api::{
    billing::meter::Response,
    json,
    postgres::{Transaction, stripe_meter, usage::Config},
};
use std::{fs::File, io::Read, process::ExitCode, time::Duration};

fn run(args: &[String]) -> Result<(), &'static str> {
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-meter report TENANT EVENT_NAME\n       codetether-meter pending TENANT\n       codetether-meter reconcile-accepted TENANT EVENT ACK.json\n\nReads DATABASE_URL (or A2A_DATABASE_URL). Native PostgreSQL supports Unix sockets and loopback TCP. Run migrations first.\n\nPending prints at most 100 unaccepted events, oldest first, as JSON lines. Reconciliation requires the original successful Stripe meter-event response body, obtained from the configured Stripe account by a trusted operator. It validates the full frozen payload and prior send attempt, and atomically records acceptance. Reconciliation never submits or retries a Stripe event. Reporting prepares and sends at most 100 events through CODETETHER_STRIPE_GATEWAY_ADDR and CODETETHER_STRIPE_GATEWAY_TOKEN. The gateway must verify upstream TLS and preserve Stripe-Version. EVENT_NAME must identify a configured cents-valued billing meter priced at $0.01 per unit. This is a privileged database operator tool; the acknowledgement file is trusted evidence, not an authenticated network response. No credentials or acknowledgement bodies are printed."
        );
        return Ok(());
    }
    let report = match args {
        [mode, _, event] if mode == "report" => Some(event.as_str()),
        _ => None,
    };
    let (tenant, recovery) = match args {
        [mode, tenant, _] if mode == "report" => (tenant, None),
        [mode, tenant] if mode == "pending" => (tenant, None),
        [mode, tenant, id, path] if mode == "reconcile-accepted" && !id.is_empty() => {
            (tenant, Some((id, path)))
        }
        _ => return Err("invalid arguments; use --help"),
    };
    if tenant.is_empty() || tenant.len() > 1024 || tenant.chars().any(char::is_control) {
        return Err("invalid tenant");
    }
    // Read and bound evidence before connecting or starting any mutation.
    let evidence = recovery.map(|(_, path)| read_ack(path)).transpose()?;
    let url = match std::env::var("DATABASE_URL") {
        Ok(url) if !url.is_empty() => url,
        Ok(_) | Err(std::env::VarError::NotPresent) => std::env::var("A2A_DATABASE_URL")
            .map_err(|_| "DATABASE_URL or A2A_DATABASE_URL is required")?,
        Err(_) => return Err("invalid DATABASE_URL"),
    };
    let config = Config::from_url(&url, Duration::from_secs(15))
        .map_err(|_| "invalid or unsupported database URL")?;
    if let (Some((id, _)), Some(body)) = (recovery, evidence) {
        stripe_meter::reconcile_accepted(&config, tenant, id, Response { status: 200, body })
            .map_err(|_| "reconciliation failed; verify tenant, prior attempt, acknowledgement, and database availability")?;
        println!("{{\"status\":\"accepted\"}}");
        return Ok(());
    }
    if let Some(name) = report {
        use codetether_api::{billing::meter, http::client::LocalClient, timestamp::Timestamp};
        let address = std::env::var("CODETETHER_STRIPE_GATEWAY_ADDR")
            .map_err(|_| "Stripe gateway address is required")?
            .parse()
            .map_err(|_| "invalid Stripe gateway address")?;
        let token = std::env::var("CODETETHER_STRIPE_GATEWAY_TOKEN")
            .map_err(|_| "Stripe gateway token is required")?;
        let client = LocalClient::new(address, Duration::from_secs(15))
            .map_err(|_| "Stripe gateway must be loopback")?
            .with_bearer(&token)
            .map_err(|_| "invalid Stripe gateway token")?;
        let mut gateway = meter::Gateway(client);
        let now = Timestamp::now_naive_utc().map_err(|_| "clock unavailable")?;
        let prepared = stripe_meter::prepare(&config, tenant, name, &now, 100)
            .map_err(|_| "meter preparation failed")?;
        let mut accepted = 0;
        for _ in 0..100 {
            let now = Timestamp::now_naive_utc().map_err(|_| "clock unavailable")?;
            match stripe_meter::dispatch(&config, tenant, &now, &mut gateway)
                .map_err(|_| "meter dispatch failed; inspect pending events before retrying")?
            {
                stripe_meter::Dispatch::Accepted => accepted += 1,
                stripe_meter::Dispatch::Idle => break,
                stripe_meter::Dispatch::Blocked | stripe_meter::Dispatch::Reconcile => {
                    return Err("meter reporting stopped; pending events require reconciliation");
                }
            }
        }
        println!("{{\"prepared\":{prepared},\"accepted\":{accepted}}}");
        return Ok(());
    }
    let mut conn = config.connect().map_err(|_| "database connection failed")?;
    for (sql, tag) in [
        ("BEGIN READ ONLY", "BEGIN"),
        ("SET LOCAL statement_timeout='15s'", "SET"),
    ] {
        let result = conn
            .query(sql, &[])
            .map_err(|_| "cannot start inspection")?;
        if result.command != tag || result.transaction != Transaction::InTransaction {
            return Err("invalid inspection transaction");
        }
    }
    let result = conn.query(
        "SELECT jsonb_build_object('id',id,'usage_id',usage_id,'customer_id',customer_id,'event_name',event_name,'micro_cents',micro_cents,'event_timestamp',event_timestamp,'state',state,'attempt_count',attempt_count,'first_attempt_at',first_attempt_at,'last_attempt_at',last_attempt_at) FROM stripe_meter_outbox WHERE tenant_id=$1 AND state<>'accepted' ORDER BY created_at,id LIMIT 100",
        &[Some(tenant)]).map_err(|_| "cannot inspect meter events")?;
    if !result.command.starts_with("SELECT ") || result.transaction != Transaction::InTransaction {
        return Err("invalid inspection result");
    }
    let mut lines = Vec::new();
    for row in result.rows {
        let [Some(raw)] = row.as_slice() else {
            return Err("invalid event row");
        };
        lines.push(json::encode(
            &json::parse(raw).map_err(|_| "invalid event JSON")?,
        ));
    }
    let result = conn
        .query("COMMIT", &[])
        .map_err(|_| "cannot finish inspection")?;
    if result.command != "COMMIT" || result.transaction != Transaction::Idle {
        return Err("invalid inspection completion");
    }
    for line in lines {
        println!("{line}");
    }
    Ok(())
}
fn read_ack(path: &str) -> Result<Vec<u8>, &'static str> {
    let file = File::open(path).map_err(|_| "cannot open acknowledgement file")?;
    if !file
        .metadata()
        .map_err(|_| "cannot inspect acknowledgement file")?
        .is_file()
    {
        return Err("acknowledgement must be a regular file");
    }
    let mut body = Vec::new();
    file.take(65537)
        .read_to_end(&mut body)
        .map_err(|_| "cannot read acknowledgement file")?;
    if body.is_empty() || body.len() > 65536 {
        return Err("acknowledgement must contain 1 to 65536 bytes");
    }
    Ok(body)
}
fn main() -> ExitCode {
    match run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("codetether-meter: {error}");
            ExitCode::FAILURE
        }
    }
}
