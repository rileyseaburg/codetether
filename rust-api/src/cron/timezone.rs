//! Bounded TZif transition reader (RFC 9636).
//! Includes explicit transitions and recurring POSIX footer rules.
use super::timezone_posix::Recurrence;
use std::{fs::File, io::Read, path::Path};

const MAX_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Io,
    UnsupportedLeapSeconds,
    OutOfRange,
    Unspecified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offset {
    pub seconds: i32,
    pub daylight: bool,
}

#[derive(Debug)]
struct Type {
    offset: Offset,
    unspecified: bool,
}

#[derive(Debug)]
pub struct Zone {
    transitions: Vec<(i64, usize)>,
    types: Vec<Type>,
    footer: String,
    recurrence: Option<Recurrence>,
}

impl Zone {
    /// Load an IANA name from the administrator-controlled system database.
    /// Aliases within that database are allowed; escaping it is not.
    pub fn system(name: &str) -> Result<Self, Error> {
        if name.len() > 255
            || name.split('/').any(|part| {
                part.is_empty()
                    || part == "."
                    || part == ".."
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
            })
        {
            return Err(Error::Invalid);
        }
        let root = Path::new("/usr/share/zoneinfo")
            .canonicalize()
            .map_err(|_| Error::Io)?;
        let path = root.join(name).canonicalize().map_err(|_| Error::Io)?;
        if !path.starts_with(&root) {
            return Err(Error::Invalid);
        }
        let file = File::open(path).map_err(|_| Error::Io)?;
        if !file.metadata().map_err(|_| Error::Io)?.is_file() {
            return Err(Error::Invalid);
        }
        let mut bytes = Vec::new();
        file.take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Io)?;
        Self::parse(&bytes)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_BYTES {
            return Err(Error::Invalid);
        }
        let mut input = Input(bytes);
        let first = Header::read(&mut input)?;
        let (header, width) = if first.version == 0 {
            (first, 4)
        } else {
            input.take(first.size(4)?)?;
            let second = Header::read(&mut input)?;
            if second.version != first.version {
                return Err(Error::Invalid);
            }
            (second, 8)
        };
        if header.leaps != 0 {
            return Err(Error::UnsupportedLeapSeconds);
        }
        // Check the complete block before allocating from untrusted counts.
        if input.0.len() < header.size(width)? {
            return Err(Error::Invalid);
        }
        let mut transitions = Vec::with_capacity(header.times);
        for _ in 0..header.times {
            let at = if width == 8 {
                i64::from_be_bytes(input.array()?)
            } else {
                i64::from(i32::from_be_bytes(input.array()?))
            };
            if transitions.last().is_some_and(|&(last, _)| at <= last) {
                return Err(Error::Invalid);
            }
            transitions.push((at, 0));
        }
        for (_, index) in &mut transitions {
            *index = usize::from(input.array::<1>()?[0]);
            if *index >= header.types {
                return Err(Error::Invalid);
            }
        }
        let records = input.take(header.types * 6)?;
        let names = input.take(header.chars)?;
        if names.last() != Some(&0) {
            return Err(Error::Invalid);
        }
        let mut types = Vec::with_capacity(header.types);
        for record in records.as_chunks::<6>().0 {
            let seconds = i32::from_be_bytes(record[..4].try_into().map_err(|_| Error::Invalid)?);
            if seconds == i32::MIN || record[4] > 1 {
                return Err(Error::Invalid);
            }
            let name = names.get(usize::from(record[5])..).ok_or(Error::Invalid)?;
            let end = name.iter().position(|&b| b == 0).ok_or(Error::Invalid)?;
            types.push(Type {
                offset: Offset {
                    seconds,
                    daylight: record[4] == 1,
                },
                unspecified: &name[..end] == b"-00",
            });
        }
        let standard = input.take(header.standard)?;
        let universal = input.take(header.universal)?;
        if standard.iter().chain(universal).any(|&b| b > 1)
            || universal
                .iter()
                .enumerate()
                .any(|(i, &b)| b == 1 && standard.get(i) != Some(&1))
        {
            return Err(Error::Invalid);
        }
        let footer = if header.version == 0 {
            if !input.0.is_empty() {
                return Err(Error::Invalid);
            }
            String::new()
        } else {
            let rest = input.0;
            if rest.len() < 2
                || rest[0] != b'\n'
                || rest.last() != Some(&b'\n')
                || !rest[1..rest.len() - 1]
                    .iter()
                    .all(|b| (32..=126).contains(b))
            {
                return Err(Error::Invalid);
            }
            String::from_utf8(rest[1..rest.len() - 1].to_vec()).map_err(|_| Error::Invalid)?
        };
        let recurrence = if footer.is_empty() {
            None
        } else {
            Some(Recurrence::parse(&footer, header.version >= b'3')?)
        };
        Ok(Self {
            recurrence,
            transitions,
            types,
            footer,
        })
    }

    pub(super) fn offsets(&self) -> Vec<i32> {
        let mut offsets: Vec<_> = self
            .types
            .iter()
            .filter(|kind| !kind.unspecified)
            .map(|kind| kind.offset.seconds)
            .chain(self.recurrence.iter().flat_map(Recurrence::offsets))
            .collect();
        offsets.sort_unstable();
        offsets.dedup();
        offsets
    }

    /// Validated POSIX TZ footer, empty when future rules are unspecified.
    pub fn footer(&self) -> &str {
        &self.footer
    }

    /// Resolve explicit transitions or recurring footer rules. Recurrence with
    /// daylight changes supports UTC years 1 through 9999.
    pub fn offset_at(&self, unix_seconds: i64) -> Result<Offset, Error> {
        if self
            .transitions
            .last()
            .is_some_and(|&(at, _)| unix_seconds >= at)
            || (self.transitions.is_empty() && !self.footer.is_empty())
        {
            return self
                .recurrence
                .as_ref()
                .ok_or(Error::Unspecified)?
                .offset_at(unix_seconds);
        }
        let count = self
            .transitions
            .partition_point(|&(at, _)| at <= unix_seconds);
        let index = if count == 0 {
            0
        } else {
            self.transitions[count - 1].1
        };
        let record = &self.types[index];
        if record.unspecified {
            Err(Error::Unspecified)
        } else {
            Ok(record.offset)
        }
    }
}

struct Input<'a>(&'a [u8]);
impl<'a> Input<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], Error> {
        let result = self.0.get(..count).ok_or(Error::Invalid)?;
        self.0 = &self.0[count..];
        Ok(result)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        self.take(N)?.try_into().map_err(|_| Error::Invalid)
    }
}
struct Header {
    version: u8,
    universal: usize,
    standard: usize,
    leaps: usize,
    times: usize,
    types: usize,
    chars: usize,
}
impl Header {
    fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let bytes = input.take(44)?;
        if &bytes[..4] != b"TZif" || ![0, b'2', b'3', b'4'].contains(&bytes[4]) {
            return Err(Error::Invalid);
        }
        let mut counts = [0usize; 6];
        for (count, bytes) in counts.iter_mut().zip(bytes[20..].as_chunks::<4>().0) {
            *count = usize::try_from(u32::from_be_bytes(*bytes)).map_err(|_| Error::Invalid)?;
        }
        let [universal, standard, leaps, times, types, chars] = counts;
        if types == 0
            || types > 256
            || chars == 0
            || ![0, types].contains(&universal)
            || ![0, types].contains(&standard)
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            version: bytes[4],
            universal,
            standard,
            leaps,
            times,
            types,
            chars,
        })
    }
    fn size(&self, width: usize) -> Result<usize, Error> {
        [
            (self.times, width + 1),
            (self.types, 6),
            (self.chars, 1),
            (self.leaps, width + 4),
            (self.standard, 1),
            (self.universal, 1),
        ]
        .into_iter()
        .try_fold(0usize, |sum, (count, size)| {
            sum.checked_add(count.checked_mul(size)?)
        })
        .filter(|&size| size <= MAX_BYTES)
        .ok_or(Error::Invalid)
    }
}
