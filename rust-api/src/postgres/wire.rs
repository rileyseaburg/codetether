use super::Error;
pub(super) const FRAME_LIMIT: usize = 8 * 1024 * 1024;
pub(super) struct Fields<'a>(pub &'a [u8]);
impl<'a> Fields<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if n > self.0.len() {
            return Err(Error::Protocol);
        }
        let (part, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(part)
    }
    pub fn u16(&mut self) -> Result<usize, Error> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()) as usize)
    }
    pub fn i32(&mut self) -> Result<i32, Error> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn string(&mut self) -> Result<&'a str, Error> {
        let n = self.0.iter().position(|b| *b == 0).ok_or(Error::Protocol)?;
        let value = std::str::from_utf8(self.take(n)?).map_err(|_| Error::Protocol)?;
        self.take(1)?;
        Ok(value)
    }
    pub fn end(self) -> Result<(), Error> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Error::Protocol)
        }
    }
}
pub(super) fn cstring(target: &mut Vec<u8>, value: &str) -> Result<(), Error> {
    if value.contains('\0') {
        return Err(Error::InvalidInput);
    }
    target.extend_from_slice(value.as_bytes());
    target.push(0);
    Ok(())
}
pub(super) fn packet(target: &mut Vec<u8>, tag: u8, body: &[u8]) -> Result<(), Error> {
    if target.len() + body.len() + 5 > FRAME_LIMIT {
        return Err(Error::Limit);
    }
    target.push(tag);
    target.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
    target.extend_from_slice(body);
    Ok(())
}
pub(super) fn query(sql: &str, parameters: &[Option<&str>]) -> Result<Vec<u8>, Error> {
    if sql.len() > 1024 * 1024 || parameters.len() > 1024 {
        return Err(Error::Limit);
    }
    let mut output = Vec::new();
    let mut parse = vec![0];
    cstring(&mut parse, sql)?;
    parse.extend_from_slice(&0_u16.to_be_bytes());
    packet(&mut output, b'P', &parse)?;
    let mut bind = vec![0, 0, 0, 0]; // unnamed portal/statement, all text parameters
    bind.extend_from_slice(&(parameters.len() as u16).to_be_bytes());
    for parameter in parameters {
        match parameter {
            None => bind.extend_from_slice(&(-1_i32).to_be_bytes()),
            Some(value) => {
                if value.len() > 1024 * 1024 || bind.len() + value.len() > FRAME_LIMIT {
                    return Err(Error::Limit);
                }
                if value.contains('\0') {
                    return Err(Error::InvalidInput);
                }
                bind.extend_from_slice(&(value.len() as i32).to_be_bytes());
                bind.extend_from_slice(value.as_bytes());
            }
        }
    }
    bind.extend_from_slice(&0_u16.to_be_bytes());
    packet(&mut output, b'B', &bind)?;
    packet(&mut output, b'D', &[b'P', 0])?;
    packet(&mut output, b'E', &[0, 0, 0, 0, 0])?;
    packet(&mut output, b'S', &[])?;
    Ok(output)
}
pub(super) fn server_error(body: &[u8]) -> Result<Error, Error> {
    let mut fields = Fields(body);
    let mut code = None;
    loop {
        let tag = fields.take(1)?[0];
        if tag == 0 {
            break;
        }
        let value = fields.string()?;
        if tag == b'C' {
            if code.is_some()
                || value.len() != 5
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                return Err(Error::Protocol);
            }
            code = Some(value.as_bytes().try_into().unwrap());
        }
    }
    fields.end()?;
    Ok(Error::Server(code.ok_or(Error::Protocol)?))
}
