//! UUID v4 identifiers from OS entropy, without a package dependency.
use std::io::{self, Read};
pub struct Uuid([u8; 16]);
impl Uuid {
    pub fn generate() -> io::Result<Self> {
        #[cfg(unix)]
        {
            Self::read(&mut std::fs::File::open("/dev/urandom")?)
        }
        #[cfg(not(unix))]
        {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
    fn read(source: &mut impl Read) -> io::Result<Self> {
        let mut bytes = [0; 16];
        source.read_exact(&mut bytes)?;
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Ok(Self(bytes))
    }
    /// Same lowercase 32-character representation as Python uuid4().hex.
    pub fn simple(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }
    pub fn hyphenated(&self) -> String {
        let hex = self.simple();
        format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_entropy_except_version_and_variant_bits() {
        let mut source = [255; 16].as_slice();
        let id = Uuid::read(&mut source).unwrap();
        assert_eq!(id.simple(), "ffffffffffff4fffbfffffffffffffff");
        assert_eq!(id.hyphenated(), "ffffffff-ffff-4fff-bfff-ffffffffffff");
        let id = Uuid::read(&mut [0; 16].as_slice()).unwrap();
        assert_eq!(id.hyphenated(), "00000000-0000-4000-8000-000000000000");
    }
    #[test]
    fn entropy_failure_never_produces_an_identifier() {
        assert_eq!(
            Uuid::read(&mut [0; 15].as_slice()).err().unwrap().kind(),
            io::ErrorKind::UnexpectedEof
        );
        struct Failed;
        impl Read for Failed {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        }
        assert_eq!(
            Uuid::read(&mut Failed).err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    #[test]
    #[cfg(unix)]
    fn os_generator_emits_uuid_v4() {
        let id = Uuid::generate().unwrap().simple();
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(&id[12..13], "4");
        assert!(matches!(&id[16..17], "8" | "9" | "a" | "b"));
    }
}
