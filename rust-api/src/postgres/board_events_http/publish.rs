//! Best-effort publication of recent committed ticket events.
//! Example: `use codetether_api::postgres::board_events_http::publish::broadcast_recent;`
use crate::{json::{Object, Value}, postgres::{usage::Config, execution_claim::{command, one, rows}, Transaction}};
/// Read and publish the latest five events; failures are deliberately ignored.
/// ```no_run
/// # use codetether_api::postgres::{usage::Config, board_events_http::publish::broadcast_recent};
/// # fn publish(db: &Config) { broadcast_recent(db, "tenant-1", "01234567-89ab-cdef-0123-456789abcdef"); }
/// ```
pub fn broadcast_recent(database: &Config, tenant_id: &str, board_id: &str) {
    let run = || -> Result<(), ()> {
        let mut c = database.connect().map_err(|_| ())?;
        command(&mut c,"BEGIN READ ONLY",Transaction::InTransaction).map_err(|_| ())?;
        one(&mut c,"SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",&[Some(tenant_id)]).map_err(|_| ())?;
        let events: Vec<Object> = rows(&mut c,"SELECT jsonb_build_object('seq',seq,'event_type',event_type,'payload',payload) FROM ticket_events WHERE tenant_id=$1 AND board_id=$2::uuid ORDER BY seq DESC LIMIT 5",&[Some(tenant_id),Some(board_id)]).map_err(|_| ())?;
        command(&mut c,"ROLLBACK",Transaction::Idle).map_err(|_| ())?;
        events.into_iter().rev().try_for_each(|row| {
            let seq = match row.get("seq") { Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| ())?, _ => return Err(()) };
            let name = match row.get("event_type") { Some(Value::String(s)) => s, _ => return Err(()) };
            let payload = super::replay::scrub(row.get("payload").unwrap_or(&Value::Null));
            let _ = super::shared_streams().publish(tenant_id,board_id,seq,name,&payload); Ok(())
        })?;
        Ok(())
    };
    let _ = run();
}