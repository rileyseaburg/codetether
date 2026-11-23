use codetether_api::cron::timezone::{Error, Offset, Zone};

fn header(version: u8, times: u32, types: u32, chars: u32) -> Vec<u8> {
    let mut bytes = b"TZif".to_vec();
    bytes.push(version);
    bytes.extend([0; 15]);
    for n in [0u32, 0, 0, times, types, chars] {
        bytes.extend(n.to_be_bytes());
    }
    bytes
}
fn fixture(version: u8) -> Vec<u8> {
    let width = if version == 0 { 4 } else { 8 };
    let mut bytes = header(version, 3, 2, 8);
    for time in [-100i64, 100, 200] {
        if width == 4 {
            bytes.extend((time as i32).to_be_bytes());
        } else {
            bytes.extend(time.to_be_bytes());
        }
    }
    bytes.extend([1, 0, 1]);
    bytes.extend(3600i32.to_be_bytes());
    bytes.extend([0, 0]);
    bytes.extend(7200i32.to_be_bytes());
    bytes.extend([1, 4]);
    bytes.extend(b"STD\0DST\0");
    if version != 0 {
        let mut prefix = header(version, 0, 1, 1);
        prefix.extend([0; 7]);
        prefix.extend(bytes);
        prefix.extend(b"\nSTD-1DST,M3.5.0,M10.5.0\n");
        prefix
    } else {
        bytes
    }
}

#[test]
fn versions_and_exact_transition_boundaries() {
    for version in [0, b'2', b'3', b'4'] {
        let zone = Zone::parse(&fixture(version)).unwrap();
        let standard = Offset {
            seconds: 3600,
            daylight: false,
        };
        let daylight = Offset {
            seconds: 7200,
            daylight: true,
        };
        assert_eq!(zone.offset_at(i64::MIN), Ok(standard));
        assert_eq!(zone.offset_at(-101), Ok(standard));
        assert_eq!(zone.offset_at(-100), Ok(daylight));
        assert_eq!(zone.offset_at(99), Ok(daylight));
        assert_eq!(zone.offset_at(100), Ok(standard));
        assert_eq!(zone.offset_at(199), Ok(standard));
        assert_eq!(
            zone.offset_at(200),
            Err(if version == 0 {
                Error::Unspecified
            } else {
                Error::RecurrenceRequired
            })
        );
    }
}

#[test]
fn wide_transitions_and_unspecified_local_time() {
    let mut bytes = fixture(b'4');
    // First block is 51 bytes, second header 44 bytes.
    for (i, time) in [4_000_000_000i64, 5_000_000_000, 6_000_000_000]
        .iter()
        .enumerate()
    {
        bytes[95 + i * 8..103 + i * 8].copy_from_slice(&time.to_be_bytes());
    }
    let zone = Zone::parse(&bytes).unwrap();
    assert_eq!(zone.offset_at(4_500_000_000).unwrap().seconds, 7200);
    let mut bytes = header(0, 0, 1, 4);
    bytes.extend([0; 6]);
    bytes.extend(b"-00\0");
    assert_eq!(
        Zone::parse(&bytes).unwrap().offset_at(0),
        Err(Error::Unspecified)
    );
    bytes[50..53].copy_from_slice(b"UTC");
    assert_eq!(
        Zone::parse(&bytes)
            .unwrap()
            .offset_at(i64::MAX)
            .unwrap()
            .seconds,
        0
    );
}

#[test]
fn malformed_data_is_rejected_without_panics() {
    let bytes = fixture(b'4');
    for length in 0..bytes.len() {
        assert!(Zone::parse(&bytes[..length]).is_err(), "length {length}");
    }
    let original = fixture(0);
    for (index, value) in [
        (0, b'X'),
        (4, b'9'),
        (56, 2),
        (63, 2),
        (64, 255),
        (78, b'X'),
    ] {
        let mut bytes = original.clone();
        bytes[index] = value;
        assert!(Zone::parse(&bytes).is_err(), "index {index}");
    }
    let mut bytes = original.clone();
    let duplicate = bytes[44..48].to_vec();
    bytes[48..52].copy_from_slice(&duplicate);
    assert!(Zone::parse(&bytes).is_err());
    let mut bytes = original.clone();
    bytes[32..36].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(Zone::parse(&bytes).is_err());
    let mut bytes = original.clone();
    bytes[28..32].copy_from_slice(&1u32.to_be_bytes());
    assert!(matches!(
        Zone::parse(&bytes),
        Err(Error::UnsupportedLeapSeconds)
    ));
    assert!(Zone::parse(&vec![0; 1024 * 1024 + 1]).is_err());
}

#[test]
fn system_database_and_path_validation() {
    let zone = Zone::system("America/New_York").unwrap();
    // 2026-03-08 07:00 UTC: spring transition.
    assert_eq!(zone.offset_at(1_772_953_199).unwrap().seconds, -18000);
    assert_eq!(zone.offset_at(1_772_953_200).unwrap().seconds, -14400);
    assert!(!zone.footer().is_empty());
    for name in [
        "",
        "../etc/passwd",
        "/etc/passwd",
        "America//New_York",
        "America/./New_York",
        "UTC\0",
    ] {
        assert!(matches!(Zone::system(name), Err(Error::Invalid)), "{name}");
    }
}
