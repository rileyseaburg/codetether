//! Bounded RFC 7677 SCRAM-SHA-256, without channel binding, for local PostgreSQL.
//! Passwords are restricted to printable ASCII until SASLprep is implemented.
//! No Debug implementation: transcripts and derived keys are credential material.
mod base64;
use crate::hash;
use super::Error;
use std::{io::Read, time::Instant};
pub(super) struct Scram {
    nonce: String,
    bare: String,
    expected: Option<[u8; 32]>,
}
pub(super) fn valid_password(password: &str) -> bool {
    !password.is_empty()
        && password.len() <= 1024
        && password.bytes().all(|b| (32..=126).contains(&b))
}
impl Scram {
    pub fn start() -> Result<(Self, String), Error> {
        let mut nonce = [0; 24];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut nonce))
            .map_err(|_| Error::Io)?;
        // PostgreSQL authenticates the startup username, ignoring SCRAM's name.
        Ok(Self::with_nonce("", base64::encode(&nonce)))
    }
    fn with_nonce(user: &str, nonce: String) -> (Self, String) {
        let bare = format!("n={user},r={nonce}");
        let first = format!("n,,{bare}");
        (
            Self {
                nonce,
                bare,
                expected: None,
            },
            first,
        )
    }
    pub fn challenge(
        &mut self,
        message: &[u8],
        password: &str,
        deadline: Instant,
    ) -> Result<String, Error> {
        if self.expected.is_some() || !valid_password(password) {
            return Err(Error::Protocol);
        }
        let message = text(message)?;
        let attributes = attributes(message)?;
        // No mandatory extensions are implemented. Preserve the exact server
        // bytes in the authentication transcript, never reserialize them.
        if attributes.len() != 3
            || attributes[0].0 != "r"
            || attributes[1].0 != "s"
            || attributes[2].0 != "i"
        {
            return Err(Error::Protocol);
        }
        let nonce = attributes[0].1;
        if !nonce.starts_with(&self.nonce)
            || nonce.len() <= self.nonce.len()
            || nonce.len() > 1024
            || !nonce.bytes().all(|b| (33..=126).contains(&b) && b != b',')
        {
            return Err(Error::Protocol);
        }
        let salt = base64::decode(attributes[1].1)?;
        if salt.len() > 1024 {
            return Err(Error::Limit);
        }
        let rounds = attributes[2].1;
        if !rounds.bytes().all(|b| b.is_ascii_digit()) || rounds.starts_with('0') {
            return Err(Error::Protocol);
        }
        let rounds: u32 = rounds.parse().map_err(|_| Error::Limit)?;
        if !(4096..=1_000_000).contains(&rounds) {
            return Err(Error::Limit);
        }
        let salted = derive(password.as_bytes(), &salt, rounds, deadline)?;
        let key = hash::hmac(&salted, b"Client Key");
        let final_bare = format!("c=biws,r={nonce}");
        let transcript = format!("{},{message},{final_bare}", self.bare);
        let signature = hash::hmac(&hash::sha256(&key), transcript.as_bytes());
        let mut proof = [0; 32];
        for i in 0..32 {
            proof[i] = key[i] ^ signature[i];
        }
        self.expected = Some(hash::hmac(
            &hash::hmac(&salted, b"Server Key"),
            transcript.as_bytes(),
        ));
        Ok(format!("{final_bare},p={}", base64::encode(&proof)))
    }
    pub fn finish(self, message: &[u8]) -> Result<(), Error> {
        let expected = self.expected.ok_or(Error::Protocol)?;
        let attributes = attributes(text(message)?)?;
        if attributes.len() != 1 || attributes[0].0 != "v" {
            return Err(Error::Protocol);
        }
        let signature = base64::decode(attributes[0].1)?;
        if signature.len() != expected.len() {
            return Err(Error::Protocol);
        }
        // Compare all bytes, without returning early on a differing byte.
        let difference = signature
            .iter()
            .zip(expected)
            .fold(0u8, |difference, (a, b)| difference | (a ^ b));
        if difference != 0 {
            return Err(Error::Protocol);
        }
        Ok(())
    }
}
fn text(message: &[u8]) -> Result<&str, Error> {
    if message.len() > 4096 {
        return Err(Error::Limit);
    }
    if !message.iter().all(|b| (33..=126).contains(b)) {
        return Err(Error::Protocol);
    }
    std::str::from_utf8(message).map_err(|_| Error::Protocol)
}
fn attributes(message: &str) -> Result<Vec<(&str, &str)>, Error> {
    message
        .split(',')
        .map(|field| {
            let (key, value) = field.split_once('=').ok_or(Error::Protocol)?;
            if key.len() != 1 || !key.bytes().all(|b| b.is_ascii_alphabetic()) || value.is_empty() {
                return Err(Error::Protocol);
            }
            Ok((key, value))
        })
        .collect()
}
fn derive(password: &[u8], salt: &[u8], rounds: u32, deadline: Instant) -> Result<[u8; 32], Error> {
    let mut first = salt.to_vec();
    first.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hash::hmac(password, &first);
    let mut result = u;
    for i in 1..rounds {
        if i % 64 == 1 && Instant::now() >= deadline {
            return Err(Error::Io);
        }
        u = hash::hmac(password, &u);
        for j in 0..32 {
            result[j] ^= u[j];
        }
    }
    if Instant::now() >= deadline {
        return Err(Error::Io);
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    const NONCE: &str = "rOprNGfwEbeRWgbNEkqO";
    const CHALLENGE: &str =
        "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
    #[test]
    fn rfc7677_transcript_and_server_verification() {
        let (mut scram, first) = Scram::with_nonce("user", NONCE.into());
        assert_eq!(first, "n,,n=user,r=rOprNGfwEbeRWgbNEkqO");
        assert_eq!(
            scram
                .challenge(
                    CHALLENGE.as_bytes(),
                    "pencil",
                    Instant::now() + Duration::from_secs(5)
                )
                .unwrap(),
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
        scram
            .finish(b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=")
            .unwrap();
    }
    #[test]
    fn malformed_challenges_and_exhausted_deadline_fail() {
        for message in [
            "r=other,s=c2FsdA==,i=4096",
            "r=rOprNGfwEbeRWgbNEkqO,s=c2FsdA==,i=4096",
            "r=rOprNGfwEbeRWgbNEkqOx,s=c2FsdA==,i=0",
            "r=rOprNGfwEbeRWgbNEkqOx,s=c2FsdA==,i=1000001",
            "r=rOprNGfwEbeRWgbNEkqOx,s=c2FsdA==,i=+4096",
            "r=rOprNGfwEbeRWgbNEkqOx,s=c2FsdB==,i=4096",
            "m=required,r=rOprNGfwEbeRWgbNEkqOx,s=c2FsdA==,i=4096",
            "r=rOprNGfwEbeRWgbNEkqOx,s=c2FsdA==,s=c2FsdA==,i=4096",
        ] {
            let (mut scram, _) = Scram::with_nonce("user", NONCE.into());
            assert!(
                scram
                    .challenge(
                        message.as_bytes(),
                        "pencil",
                        Instant::now() + Duration::from_secs(2)
                    )
                    .is_err(),
                "{message}"
            );
        }
        let (mut scram, _) = Scram::with_nonce("user", NONCE.into());
        assert!(
            scram
                .challenge(CHALLENGE.as_bytes(), "pencil", Instant::now())
                .is_err()
        );
        assert!(!valid_password("pässword"));
        assert!(!valid_password("\0"));
    }
    #[test]
    fn invalid_server_signature_and_out_of_order_messages_fail() {
        for final_message in [
            b"e=invalid-proof".as_slice(),
            b"v=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=,v=extra",
        ] {
            let (mut scram, _) = Scram::with_nonce("user", NONCE.into());
            scram
                .challenge(
                    CHALLENGE.as_bytes(),
                    "pencil",
                    Instant::now() + Duration::from_secs(5),
                )
                .unwrap();
            assert!(scram.finish(final_message).is_err());
        }
        let (scram, _) = Scram::with_nonce("user", NONCE.into());
        assert!(
            scram
                .finish(b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=")
                .is_err()
        );
    }
}
