//! Incremental, bounded decoding of an SSE response body (after HTTP framing).
//! https://html.spec.whatwg.org/multipage/server-sent-events.html#parsing-an-event-stream
//! This is not an EventSource connection/retry manager or an authorization layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidLimit,
    TooLarge,
    Closed,
}

pub struct Message {
    pub event: String,
    pub data: String,
    pub last_event_id: String,
}

pub struct Decoder {
    limit: usize,
    line: Vec<u8>,
    data: String,
    event: String,
    id: String,
    last_id: String,
    retry: Option<u64>,
    first_line: bool,
    after_cr: bool,
    closed: bool,
}
impl Decoder {
    pub fn new(limit: usize) -> Result<Self, Error> {
        if !(1..=2 * 1024 * 1024).contains(&limit) {
            return Err(Error::InvalidLimit);
        }
        Ok(Self {
            limit,
            line: Vec::new(),
            data: String::new(),
            event: String::new(),
            id: String::new(),
            last_id: String::new(),
            retry: None,
            first_line: true,
            after_cr: false,
            closed: false,
        })
    }
    /// Push one decoded body byte. A message is returned only at a blank line;
    /// the caller can stop immediately for backpressure without losing input.
    pub fn push(&mut self, byte: u8) -> Result<Option<Message>, Error> {
        if self.closed {
            return Err(Error::Closed);
        }
        let result = self.push_open(byte);
        if result.is_err() {
            self.finish();
        }
        result
    }
    fn push_open(&mut self, byte: u8) -> Result<Option<Message>, Error> {
        if self.after_cr {
            self.after_cr = false;
            if byte == b'\n' {
                return Ok(None);
            }
        }
        if byte == b'\r' || byte == b'\n' {
            self.after_cr = byte == b'\r';
            return self.process_line();
        }
        if self.line.len() >= self.limit {
            return Err(Error::TooLarge);
        }
        self.line.push(byte);
        Ok(None)
    }
    fn process_line(&mut self) -> Result<Option<Message>, Error> {
        // Line boundaries cannot split valid UTF-8 characters. Lossy decoding
        // implements replacement for malformed UTF-8 without accepting another
        // charset. A BOM is stripped only at the start of the stream.
        let raw = std::mem::take(&mut self.line);
        let decoded = String::from_utf8_lossy(&raw);
        let line = if self.first_line {
            self.first_line = false;
            decoded.strip_prefix('\u{feff}').unwrap_or(&decoded)
        } else {
            &decoded
        };
        if line.is_empty() {
            self.last_id.clone_from(&self.id);
            let event = std::mem::take(&mut self.event);
            if self.data.is_empty() {
                return Ok(None);
            }
            self.data.pop(); // Each data field appends exactly one LF.
            return Ok(Some(Message {
                event: if event.is_empty() {
                    "message".into()
                } else {
                    event
                },
                data: std::mem::take(&mut self.data),
                last_event_id: self.last_id.clone(),
            }));
        }
        if line.starts_with(':') {
            return Ok(None);
        }
        let (field, value) = line.split_once(':').map_or((line, ""), |(field, value)| {
            (field, value.strip_prefix(' ').unwrap_or(value))
        });
        match field {
            "data" => {
                if self
                    .data
                    .len()
                    .saturating_add(value.len())
                    .saturating_add(1)
                    > self.limit
                {
                    return Err(Error::TooLarge);
                }
                self.data.push_str(value);
                self.data.push('\n');
            }
            "event" => {
                if value.len() > 128 {
                    return Err(Error::TooLarge);
                }
                self.event = value.into();
            }
            "id" if !value.contains('\0') => {
                if value.len() > 512 {
                    return Err(Error::TooLarge);
                }
                self.id = value.into();
            }
            "retry" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                // The transport owns retry policy. Values outside u64 cannot
                // be represented here and do not replace a previous valid hint.
                if let Ok(value) = value.parse() {
                    self.retry = Some(value);
                }
            }
            _ => (),
        }
        Ok(None)
    }
    /// The committed ID changes on an event boundary, even without data.
    pub fn last_event_id(&self) -> &str {
        &self.last_id
    }
    pub fn retry_millis(&self) -> Option<u64> {
        self.retry
    }
    /// EOF discards incomplete events; it never fabricates a final blank line.
    pub fn finish(&mut self) {
        self.line.clear();
        self.data.clear();
        self.event.clear();
        self.closed = true;
    }
}
