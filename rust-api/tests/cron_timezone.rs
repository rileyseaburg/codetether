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
            if version == 0 {
                Err(Error::Unspecified)
            } else {
                Ok(standard)
            }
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

fn recurring(text: &str, version: u8) -> Result<Zone, Error> {
    let mut block = header(version, 0, 1, 4);
    block.extend([0; 6]);
    block.extend(b"UTC\0");
    let mut bytes = block.clone();
    bytes.extend(block);
    bytes.extend(format!("\n{text}\n").as_bytes());
    Zone::parse(&bytes)
}
fn unix(text: &str) -> i64 {
    use codetether_api::{json::Value, timestamp::Timestamp};
    let timestamp = Timestamp::from_value(&Value::String(text.into())).unwrap();
    (timestamp.elapsed_utc_micros(&Timestamp::from_epoch_seconds(0.0).unwrap()) / 1_000_000) as i64
}
fn offset(zone: &Zone, text: &str) -> Offset {
    zone.offset_at(unix(text)).unwrap()
}

#[test]
fn recurring_offsets_both_hemispheres_and_fractional_changes() {
    let north = recurring("EST5EDT,M3.2.0,M11.1.0", b'2').unwrap();
    for (time, seconds, daylight) in [
        ("2050-03-13T06:59:59Z", -18000, false),
        ("2050-03-13T07:00:00Z", -14400, true),
        ("2050-11-06T05:59:59Z", -14400, true),
        ("2050-11-06T06:00:00Z", -18000, false),
    ] {
        assert_eq!(offset(&north, time), Offset { seconds, daylight }, "{time}");
    }
    let south = recurring("<+1030>-10:30<+11>-11,M10.1.0,M4.1.0", b'2').unwrap();
    assert_eq!(offset(&south, "2050-01-01T00:00:00Z").seconds, 39600);
    assert_eq!(offset(&south, "2050-07-01T00:00:00Z").seconds, 37800);
    // Ireland models winter as negative DST.
    let ireland = recurring("IST-1GMT0,M10.5.0,M3.5.0/1", b'2').unwrap();
    assert_eq!(
        offset(&ireland, "2050-01-01T00:00:00Z"),
        Offset {
            seconds: 0,
            daylight: true
        }
    );
    assert_eq!(
        offset(&ireland, "2050-07-01T00:00:00Z"),
        Offset {
            seconds: 3600,
            daylight: false
        }
    );
    let fixed = recurring("<+0545>-5:45", b'2').unwrap();
    assert_eq!(fixed.offset_at(i64::MAX).unwrap().seconds, 20700);
    assert_eq!(
        recurring("UTC0", b'2')
            .unwrap()
            .offset_at(i64::MIN)
            .unwrap()
            .seconds,
        0
    );
}

#[test]
fn julian_and_ordinal_leap_days_and_default_transition_time() {
    let julian = recurring("STD0DST,J60,J300", b'2').unwrap();
    let ordinal = recurring("STD0DST,59,300", b'2').unwrap();
    assert!(!offset(&julian, "2040-02-29T02:00:00Z").daylight);
    assert!(offset(&ordinal, "2040-02-29T02:00:00Z").daylight);
    assert!(!offset(&julian, "2040-03-01T01:59:59Z").daylight);
    assert!(offset(&julian, "2040-03-01T02:00:00Z").daylight);
    assert!(offset(&ordinal, "2041-03-01T02:00:00Z").daylight);
}

#[test]
fn extended_times_year_boundaries_and_perpetual_daylight() {
    // Start seven hours before January 1, even when queried in the prior year.
    let spill = recurring("STD0DST,J1/-7,J200/26", b'3').unwrap();
    assert!(!offset(&spill, "2049-12-31T16:59:59Z").daylight);
    assert!(offset(&spill, "2049-12-31T17:00:00Z").daylight);
    let all_year = recurring("XXX3EDT4,0/0,J365/23", b'3').unwrap();
    for time in [
        "2040-01-01T03:00:00Z",
        "2040-07-01T00:00:00Z",
        "2041-01-01T03:00:00Z",
    ] {
        assert_eq!(
            offset(&all_year, time),
            Offset {
                seconds: -14400,
                daylight: true
            }
        );
    }
    assert_eq!(spill.offset_at(i64::MAX), Err(Error::OutOfRange));
    assert!(spill.offset_at(unix("0001-01-01T00:00:00Z")).is_ok());
    assert!(spill.offset_at(unix("9999-12-31T23:59:59Z")).is_ok());
}

#[test]
fn invalid_footer_never_falls_back_to_old_offset() {
    for text in [
        "UTC",
        "UT0",
        "<>0",
        "<ab!>0",
        "UTC25",
        "UTC0DST",
        "UTC0DST,M0.1.0,M10.1.0",
        "UTC0DST,M3.6.0,M10.1.0",
        "UTC0DST,J0,J366",
        "UTC0DST,366,0",
        "UTC0DST,0/168,100",
        "UTC0DST,0/2:60,100",
        "UTC0DST,0/2:00:60,100",
        "UTC0 ",
        "UTC0DST,0,100junk",
        ":UTC0",
    ] {
        assert!(recurring(text, b'4').is_err(), "{text}");
    }
    for text in ["STD0DST,0/-1,100", "STD0DST,0/25,100", "STD0DST,0/+1,100"] {
        assert!(recurring(text, b'2').is_err(), "{text}");
        assert!(recurring(text, b'3').is_ok(), "{text}");
    }
}

#[test]
fn installed_timezones_resolve_beyond_explicit_history() {
    for (name, winter, summer) in [
        ("America/New_York", -18000, -14400),
        ("Australia/Lord_Howe", 39600, 37800),
        ("Europe/Dublin", 0, 3600),
        ("Asia/Kathmandu", 20700, 20700),
        ("Pacific/Auckland", 46800, 43200),
        ("UTC", 0, 0),
    ] {
        let zone = Zone::system(name).unwrap();
        assert_eq!(
            offset(&zone, "2050-01-15T12:00:00Z").seconds,
            winter,
            "{name}"
        );
        assert_eq!(
            offset(&zone, "2050-07-15T12:00:00Z").seconds,
            summer,
            "{name}"
        );
    }
}
