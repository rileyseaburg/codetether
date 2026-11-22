use super::{Error, Value};
use std::collections::BTreeMap;

pub(super) struct Parser<'a> {
    pub input: &'a str,
    pub pos: usize,
}

pub(super) fn parse(input: &str) -> Result<Value, Error> {
    let mut parser = Parser { input, pos: 0 };
    if input.len() > 1024 * 1024 {
        return Err(parser.error("document too large"));
    }
    let value = parser.value(0)?;
    parser.space();
    if parser.pos != input.len() {
        return Err(parser.error("trailing data"));
    }
    Ok(value)
}

impl Parser<'_> {
    pub fn error(&self, reason: &'static str) -> Error {
        Error {
            offset: self.pos,
            reason,
        }
    }
    pub fn peek(&self) -> Option<u8> {
        self.input.as_bytes().get(self.pos).copied()
    }
    pub fn take(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    pub fn expect(&mut self, byte: u8) -> Result<(), Error> {
        if self.take(byte) {
            Ok(())
        } else {
            Err(self.error("unexpected character"))
        }
    }
    pub fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }
    fn literal(&mut self, text: &str, value: Value) -> Result<Value, Error> {
        if !self.input[self.pos..].starts_with(text) {
            return Err(self.error("invalid literal"));
        }
        self.pos += text.len();
        Ok(value)
    }
    fn value(&mut self, depth: usize) -> Result<Value, Error> {
        self.space();
        match self.peek() {
            Some(b'n') => self.literal("null", Value::Null),
            Some(b't') => self.literal("true", Value::Bool(true)),
            Some(b'f') => self.literal("false", Value::Bool(false)),
            Some(b'"') => self.string().map(Value::String),
            Some(b'-' | b'0'..=b'9') => self.number().map(Value::Number),
            Some(b'[' | b'{') if depth >= 64 => Err(self.error("nesting limit exceeded")),
            Some(b'[') => self.array(depth + 1),
            Some(b'{') => self.object(depth + 1),
            _ => Err(self.error("expected JSON value")),
        }
    }
    fn array(&mut self, depth: usize) -> Result<Value, Error> {
        self.expect(b'[')?;
        self.space();
        let mut values = Vec::new();
        if self.take(b']') {
            return Ok(Value::Array(values));
        }
        loop {
            values.push(self.value(depth)?);
            self.space();
            if self.take(b']') {
                return Ok(Value::Array(values));
            }
            self.expect(b',')?;
        }
    }
    fn object(&mut self, depth: usize) -> Result<Value, Error> {
        self.expect(b'{')?;
        self.space();
        let mut values = BTreeMap::new();
        if self.take(b'}') {
            return Ok(Value::Object(values));
        }
        loop {
            self.space();
            let key = self.string()?;
            if values.contains_key(&key) {
                return Err(self.error("duplicate object key"));
            }
            self.space();
            self.expect(b':')?;
            values.insert(key, self.value(depth)?);
            self.space();
            if self.take(b'}') {
                return Ok(Value::Object(values));
            }
            self.expect(b',')?;
        }
    }
}
