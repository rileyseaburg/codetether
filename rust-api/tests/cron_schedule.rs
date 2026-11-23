use codetether_api::{
    cron::schedule::{Error, Schedule},
    json::Value,
    timestamp::Timestamp,
};
fn next(expression: &str, after: &str) -> String {
    Schedule::parse(expression)
        .unwrap()
        .next_utc(&Timestamp::from_value(&Value::String(after.into())).unwrap())
        .unwrap()
        .json_string()
}
#[test]
fn utc_boundaries_and_offsets() {
    assert_eq!(
        next("* * * * *", "2026-01-01T12:00:00Z"),
        "2026-01-01T12:01:00Z"
    );
    assert_eq!(
        next("* * * * *", "2026-01-01T12:00:59.999999Z"),
        "2026-01-01T12:01:00Z"
    );
    assert_eq!(
        next("@daily", "2026-12-31T23:59:59Z"),
        "2027-01-01T00:00:00Z"
    );
    assert_eq!(
        next("@hourly", "2026-01-01T12:05:00+02:30"),
        "2026-01-01T10:00:00Z"
    );
    assert_eq!(
        next("* * * * *", "1969-12-31T23:58:59Z"),
        "1969-12-31T23:59:00Z"
    );
}
#[test]
fn lists_ranges_steps_and_names() {
    assert_eq!(
        next("5,20-30/5 8-10 * jan-mar mon-fri", "2026-01-02T08:05:00Z"),
        "2026-01-02T08:20:00Z"
    );
    assert_eq!(
        next("0 */23 * * *", "2026-01-01T00:00:00Z"),
        "2026-01-01T23:00:00Z"
    );
    assert_eq!(
        next("0 0 * * SUN", "2026-01-02T00:00:00Z"),
        "2026-01-04T00:00:00Z"
    );
    assert_eq!(
        next("0 0 * * 7", "2026-01-02T00:00:00Z"),
        "2026-01-04T00:00:00Z"
    );
    assert_eq!(
        next("0 0 * * 5-7", "2026-01-02T00:00:00Z"),
        "2026-01-03T00:00:00Z"
    );
}
#[test]
fn restricted_days_use_or_but_wildcards_keep_weekday_restriction() {
    assert_eq!(
        next("0 0 15 * mon", "2026-01-01T00:00:00Z"),
        "2026-01-05T00:00:00Z"
    );
    assert_eq!(
        next("0 0 15 * mon", "2026-01-13T00:00:00Z"),
        "2026-01-15T00:00:00Z"
    );
    assert_eq!(
        next("0 0 * * mon", "2026-01-01T00:00:00Z"),
        "2026-01-05T00:00:00Z"
    );
    assert_eq!(
        next("0 0 */2 * mon", "2026-01-01T00:00:00Z"),
        "2026-01-05T00:00:00Z"
    );
}
#[test]
fn leap_days_and_impossible_calendars() {
    assert_eq!(
        next("0 0 29 feb *", "2096-02-29T00:00:00Z"),
        "2104-02-29T00:00:00Z"
    );
    assert_eq!(
        next("0 0 29 feb *", "1999-01-01T00:00:00Z"),
        "2000-02-29T00:00:00Z"
    );
    let after = Timestamp::from_value(&Value::String("2026-01-01T00:00:00Z".into())).unwrap();
    assert_eq!(
        Schedule::parse("0 0 30 feb *").unwrap().next_utc(&after),
        Err(Error::NoOccurrence)
    );
    let end = Timestamp::from_value(&Value::String("9999-12-31T23:59:59Z".into())).unwrap();
    assert_eq!(
        Schedule::parse("* * * * *").unwrap().next_utc(&end),
        Err(Error::NoOccurrence)
    );
}
#[test]
fn invalid_or_unsupported_syntax_is_rejected() {
    for expression in [
        "",
        "* * * *",
        "* * * * * *",
        "60 * * * *",
        "0 24 * * *",
        "0 0 0 * *",
        "0 0 * 13 *",
        "0 0 * * 8",
        "*/0 * * * *",
        "5/10 * * * *",
        "10-5 * * * *",
        "1,,2 * * * *",
        "0 0 * banana *",
        "@reboot",
        "~ * * * *",
        "0 0 ? * *",
        "0 0 L * *",
        "0 0 * * mon#2",
        "0 0 * * * command",
    ] {
        assert!(
            matches!(Schedule::parse(expression), Err(Error::InvalidExpression)),
            "{expression}"
        );
    }
}

fn zoned(expression: &str, after: &str, name: &str) -> String {
    use codetether_api::cron::timezone::Zone;
    Schedule::parse(expression)
        .unwrap()
        .next_in_zone(
            &Timestamp::from_value(&Value::String(after.into())).unwrap(),
            &Zone::system(name).unwrap(),
        )
        .unwrap()
        .json_string()
}

#[test]
fn named_zones_skip_gaps_and_preserve_both_repeated_occurrences() {
    assert_eq!(
        zoned("30 2 * * *", "2026-03-08T00:00:00Z", "America/New_York"),
        "2026-03-09T06:30:00Z"
    );
    assert_eq!(
        zoned("30 1 * * *", "2026-11-01T00:00:00Z", "America/New_York"),
        "2026-11-01T05:30:00Z"
    );
    assert_eq!(
        zoned("30 1 * * *", "2026-11-01T05:30:00Z", "America/New_York"),
        "2026-11-01T06:30:00Z"
    );
    assert_eq!(
        zoned("30 1 * * *", "2026-11-01T06:30:00Z", "America/New_York"),
        "2026-11-02T06:30:00Z"
    );
    // After one wall time, a later UTC occurrence can have an earlier wall time.
    assert_eq!(
        zoned("15,45 1 * * *", "2026-11-01T05:45:00Z", "America/New_York"),
        "2026-11-01T06:15:00Z"
    );
}

#[test]
fn named_zones_use_recurring_rules_and_non_hour_offsets() {
    assert_eq!(
        zoned("30 2 * * *", "2050-03-13T00:00:00Z", "America/New_York"),
        "2050-03-14T06:30:00Z"
    );
    assert_eq!(
        zoned("0 0 * * *", "2050-01-01T00:00:00Z", "Asia/Kathmandu"),
        "2050-01-01T18:15:00Z"
    );
    assert_eq!(
        zoned("45 1 * * *", "2026-04-04T14:45:00Z", "Australia/Lord_Howe"),
        "2026-04-04T15:15:00Z"
    );
    // Samoa skipped December 30 in 2011 when crossing the international date line.
    assert_eq!(
        zoned("0 12 * * *", "2011-12-29T22:00:00Z", "Pacific/Apia"),
        "2011-12-30T22:00:00Z"
    );
}

#[test]
fn utc_zone_agrees_with_direct_utc_evaluation() {
    for (expression, after) in [
        ("* * * * *", "1969-12-31T23:59:59Z"),
        ("0 0 29 feb *", "2096-02-29T00:00:00Z"),
        ("5,20-30/5 8-10 * jan-mar mon-fri", "2026-01-02T08:05:00Z"),
        ("0 0 15 * mon", "2026-01-01T00:00:00Z"),
        ("@daily", "2026-12-31T23:59:59.999999Z"),
    ] {
        assert_eq!(zoned(expression, after, "UTC"), next(expression, after));
    }
}
