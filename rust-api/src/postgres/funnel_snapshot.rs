//! Durable global marketing report snapshots, not optimizer recovery images.
//! Callers must authorize global marketing access before invoking this module.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    timestamp::Timestamp,
};

pub struct Report {
    funnel: Object,
    ads: Object,
}
impl Report {
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        // Keep snapshots comfortably inside the existing one-MiB read limit,
        // including PostgreSQL JSON whitespace and response envelope overhead.
        if bytes.len() > 400_000 {
            return Err(Error::Invalid);
        }
        let Value::Object(mut report) =
            json::parse(std::str::from_utf8(bytes).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        let Some(Value::Object(funnel)) = report.remove("funnelBrain") else {
            return Err(Error::Invalid);
        };
        let Some(Value::Object(ads)) = report.remove("adBrain") else {
            return Err(Error::Invalid);
        };
        Ok(Self { funnel, ads })
    }
}

pub fn fetch(client: &LocalClient) -> Result<Report, Error> {
    let response = client
        .get_json("/api/optimization/report")
        .map_err(|_| Error::Unavailable)?;
    if response.status != 200 {
        return Err(Error::Unavailable);
    }
    Report::parse(&response.body)
}

/// The stable caller-supplied id allows inspection after an uncertain COMMIT.
/// Insert and retention are one transaction; failed insertion never prunes data.
pub fn persist(config: &Config, id: &str, report: &Report, now: &Timestamp) -> Result<(), Error> {
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let funnel = json::encode(&Value::Object(report.funnel.clone()));
    let ads = json::encode(&Value::Object(report.ads.clone()));
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    // Serialize insert/retention even across processes, including legacy writers.
    // Without this lock simultaneous snapshots can retain more than 100 rows.
    if conn.batch("SET LOCAL statement_timeout='15s'; LOCK TABLE funnel_state_snapshots IN SHARE ROW EXCLUSIVE MODE;").map_err(|_|Error::Unavailable)? != Transaction::InTransaction {return Err(Error::Unavailable);}
    let inserted=conn.query("INSERT INTO funnel_state_snapshots(id,funnel_brain_state,ad_brain_state,created_at) VALUES ($1,$2::jsonb,$3::jsonb,$4::timestamptz)",&[Some(id),Some(&funnel),Some(&ads),Some(&now.isoformat())]).map_err(|e|match e{super::Error::Server(code) if &code==b"23505"=>Error::Conflict,_=>Error::Unavailable})?;
    if inserted.command != "INSERT 0 1" || inserted.transaction != Transaction::InTransaction {
        return Err(Error::Unavailable);
    }
    // Use exactly the ordering exposed by the existing snapshot reader.
    one(&mut conn,"WITH removed AS (DELETE FROM funnel_state_snapshots WHERE id IN (SELECT id FROM funnel_state_snapshots ORDER BY created_at DESC NULLS LAST,id DESC OFFSET 100) RETURNING id) SELECT jsonb_build_object('removed',count(*)) FROM removed",&[])?.ok_or(Error::Unavailable)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };
    #[test]
    fn requires_bounded_complete_report() {
        for bytes in [
            b"{}".as_slice(),
            b"null",
            b"{\"funnelBrain\":{},\"adBrain\":[]}",
            b"not json",
        ] {
            assert!(Report::parse(bytes).is_err());
        }
        assert!(Report::parse(&vec![b' '; 400_001]).is_err());
        assert!(Report::parse(br#"{"funnelBrain":{"allVariants":[]},"adBrain":{}}"#).is_ok());
    }
    #[test]
    fn reads_report_without_redirects_or_empty_success() {
        for (status, body, success) in [
            (
                200,
                r#"{"funnelBrain":{"allVariants":[]},"adBrain":{}}"#,
                true,
            ),
            (200, "{}", false),
            (503, "{}", false),
            (302, "{}", false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
                .unwrap()
                .with_bearer("test-token")
                .unwrap();
            let server = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line, "GET /api/optimization/report HTTP/1.1\r\n");
                let mut auth = false;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if line == "Authorization: Bearer test-token\r\n" {
                        auth = true;
                    }
                }
                assert!(auth);
                write!(reader.get_mut(),"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            });
            assert_eq!(fetch(&client).is_ok(), success);
            server.join().unwrap();
        }
    }
}
