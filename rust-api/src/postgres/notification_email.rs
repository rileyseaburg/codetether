//! SendGrid-compatible delivery to an explicitly configured local HTTP service.
//! External HTTPS transport remains separate; never downgrade a remote URL.
use super::notifications::{Channel, Claim};
use crate::{
    http::client::LocalClient,
    json::{Object, Value},
    notifications::email::{Config, Message, Status},
};
use std::{net::SocketAddr, time::Duration};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfiguration,
    InvalidContent,
    DeliveryFailed,
}
pub struct Sender {
    client: LocalClient,
    content: Config,
}
impl Sender {
    pub fn new(address: SocketAddr, api_key: &str, content: Config) -> Result<Self, Error> {
        if address.port() == 0 {
            return Err(Error::InvalidConfiguration);
        }
        let client = LocalClient::new(address, Duration::from_secs(30))
            .and_then(|c| c.with_bearer(api_key))
            .map_err(|_| Error::InvalidConfiguration)?;
        Ok(Self { client, content })
    }
    pub fn send(&self, message: &Message<'_>) -> Result<(), Error> {
        let body = self
            .content
            .build(message)
            .map_err(|_| Error::InvalidContent)?;
        let result = self
            .client
            .post_json("/v3/mail/send", body.as_bytes())
            .map_err(|_| Error::DeliveryFailed)?;
        if matches!(result.status, 200 | 202) {
            Ok(())
        } else {
            Err(Error::DeliveryFailed)
        }
    }
    pub fn send_claim(&self, claim: &Claim) -> Result<(), Error> {
        if claim.channel() != Channel::Email {
            return Err(Error::InvalidContent);
        }
        let fields = claim.payload();
        let status = match text(fields, "status")? {
            Some("completed") => Status::Completed,
            Some("failed") => Status::Failed,
            Some("needs_input") => Status::NeedsInput,
            _ => return Err(Error::InvalidContent),
        };
        let result = if let Some(Value::Object(full)) = fields.get("result_full") {
            ["summary", "result"]
                .into_iter()
                .find_map(|key| match full.get(key) {
                    Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
                    _ => None,
                })
                .or(text(fields, "result_summary")?)
        } else {
            text(fields, "result_summary")?
        };
        let runtime_seconds = match fields.get("runtime_seconds") {
            Some(Value::Number(n)) => Some(n.as_str().parse().map_err(|_| Error::InvalidContent)?),
            None | Some(Value::Null) => None,
            _ => return Err(Error::InvalidContent),
        };
        self.send(&Message {
            to: claim.destination(),
            task: text(fields, "task_id")?.ok_or(Error::InvalidContent)?,
            title: text(fields, "title")?
                .filter(|s| !s.is_empty())
                .unwrap_or("Task"),
            status,
            result,
            error: if matches!(status, Status::Failed) {
                text(fields, "last_error")?
            } else {
                None
            },
            runtime_seconds,
            session: None,
            workspace: None,
        })
    }
}
fn text<'a>(object: &'a Object, key: &str) -> Result<Option<&'a str>, Error> {
    match object.get(key) {
        Some(Value::String(s)) => Ok(Some(s)),
        None | Some(Value::Null) => Ok(None),
        _ => Err(Error::InvalidContent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        thread,
    };
    #[test]
    fn provider_acceptance_is_explicit_and_authorized() {
        for status in [200, 202, 204, 302, 400, 500] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let request = crate::http::read_request(&mut BufReader::new(&mut stream)).unwrap();
                assert_eq!(request.target, "/v3/mail/send");
                assert_eq!(request.method, "POST");
                assert_eq!(
                    request.header_values("authorization").collect::<Vec<_>>(),
                    vec![b"Bearer synthetic-key".as_slice()]
                );
                let Value::Object(payload) =
                    json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
                else {
                    panic!()
                };
                assert!(payload.get("personalizations").is_some());
                assert!(payload.get("content").is_some());
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            });
            let sender = Sender::new(
                address,
                "synthetic-key",
                Config::new("from@example.test", "worker", None, "task").unwrap(),
            )
            .unwrap();
            let result = sender.send(&Message {
                to: "to@example.test",
                task: "task",
                title: "Title",
                status: Status::Completed,
                result: Some("result"),
                error: None,
                runtime_seconds: Some(3),
                session: None,
                workspace: None,
            });
            assert_eq!(
                result,
                if matches!(status, 200 | 202) {
                    Ok(())
                } else {
                    Err(Error::DeliveryFailed)
                }
            );
            server.join().unwrap();
        }
    }
}
