use super::{Error, parser::Parser};

impl Parser<'_> {
    pub fn string(&mut self) -> Result<String, Error> {
        self.expect(b'"')?;
        let mut result = String::new();
        loop {
            let ch = self.input[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| self.error("unterminated string"))?;
            self.pos += ch.len_utf8();
            match ch {
                '"' => return Ok(result),
                '\\' => result.push(self.escape()?),
                '\0'..='\u{1f}' => return Err(self.error("unescaped control character")),
                _ => result.push(ch),
            }
        }
    }
    fn escape(&mut self) -> Result<char, Error> {
        let byte = self.peek().ok_or_else(|| self.error("incomplete escape"))?;
        // Only consume an ASCII escape; leave invalid UTF-8-leading bytes untouched.
        if !byte.is_ascii() {
            return Err(self.error("invalid escape"));
        }
        self.pos += 1;
        match byte {
            b'"' => Ok('"'),
            b'\\' => Ok('\\'),
            b'/' => Ok('/'),
            b'b' => Ok('\u{8}'),
            b'f' => Ok('\u{c}'),
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'u' => self.unicode(),
            _ => Err(self.error("invalid escape")),
        }
    }
    fn hex_quad(&mut self) -> Result<u32, Error> {
        let mut value = 0;
        for _ in 0..4 {
            let byte = self
                .peek()
                .ok_or_else(|| self.error("incomplete Unicode escape"))?;
            let digit = char::from(byte)
                .to_digit(16)
                .ok_or_else(|| self.error("invalid Unicode escape"))?;
            self.pos += 1;
            value = value * 16 + digit;
        }
        Ok(value)
    }
    fn unicode(&mut self) -> Result<char, Error> {
        let high = self.hex_quad()?;
        let scalar = if (0xd800..=0xdbff).contains(&high) {
            self.expect(b'\\')?;
            self.expect(b'u')?;
            let low = self.hex_quad()?;
            if !(0xdc00..=0xdfff).contains(&low) {
                return Err(self.error("invalid surrogate pair"));
            }
            0x10000 + ((high - 0xd800) << 10) + low - 0xdc00
        } else {
            high
        };
        char::from_u32(scalar).ok_or_else(|| self.error("invalid Unicode scalar"))
    }
}
