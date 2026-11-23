use codetether_api::http::event_decoder::{Decoder, Error, Message};
fn feed(decoder: &mut Decoder, bytes: &[u8]) -> Vec<Message> {
    bytes
        .iter()
        .filter_map(|&b| decoder.push(b).unwrap())
        .collect()
}
#[test]
fn mixed_endings_multiline_unicode_and_split_bom() {
    let wire = "\u{feff}: comment\r\nevent: update\rdata: héllo\ndata: 世界\r\nid: one\r\n\r\ndata: next\n\n";
    // Every possible split models transport chunks crossing fields, UTF-8,
    // the leading BOM, CRLF pairs, and event boundaries.
    for split in 0..=wire.len() {
        let mut decoder = Decoder::new(4096).unwrap();
        let mut messages = feed(&mut decoder, &wire.as_bytes()[..split]);
        messages.extend(feed(&mut decoder, &wire.as_bytes()[split..]));
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].event, "update");
        assert_eq!(messages[0].data, "héllo\n世界");
        assert_eq!(messages[0].last_event_id, "one");
        assert_eq!(messages[1].event, "message");
        assert_eq!(messages[1].data, "next");
        assert_eq!(messages[1].last_event_id, "one");
    }
}
#[test]
fn field_rules_id_commit_reset_retry_and_empty_data() {
    let mut decoder = Decoder::new(4096).unwrap();
    assert!(feed(&mut decoder, b"id: first\n").is_empty());
    assert_eq!(decoder.last_event_id(), "");
    assert!(feed(&mut decoder, b"\nevent: ignored\n\n").is_empty());
    assert_eq!(decoder.last_event_id(), "first");
    let messages=feed(&mut decoder,b"data\n\nretry: 42\nretry: +5\nretry: 1 2\nretry: 999999999999999999999999\nid: bad\0id\nData: ignored\nunknown: ignored\ndata:  one-space\n\nid\ndata:last\n\n");
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].data, "");
    assert_eq!(messages[0].event, "message");
    assert_eq!(messages[1].data, " one-space");
    assert_eq!(messages[1].last_event_id, "first");
    assert_eq!(messages[2].last_event_id, "");
    assert_eq!(decoder.last_event_id(), "");
    assert_eq!(decoder.retry_millis(), Some(42));
}
#[test]
fn eof_discards_partial_events_and_errors_close_decoder() {
    let mut decoder = Decoder::new(32).unwrap();
    assert!(feed(&mut decoder, b"data: incomplete\n").is_empty());
    decoder.finish();
    assert!(matches!(decoder.push(b'\n'), Err(Error::Closed)));
    let mut decoder = Decoder::new(16).unwrap();
    assert!(feed(&mut decoder, b"data: 123456789\n").is_empty());
    let result = b"data: 123456789\n"
        .iter()
        .try_for_each(|&b| decoder.push(b).map(|_| ()));
    assert_eq!(result, Err(Error::TooLarge));
    assert!(matches!(decoder.push(b'\n'), Err(Error::Closed)));
    let mut decoder = Decoder::new(8).unwrap();
    assert!(feed(&mut decoder, b"12345678").is_empty());
    assert!(matches!(decoder.push(b'9'), Err(Error::TooLarge)));
    assert!(matches!(Decoder::new(0), Err(Error::InvalidLimit)));
    assert!(matches!(
        Decoder::new(2 * 1024 * 1024 + 1),
        Err(Error::InvalidLimit)
    ));
}
#[test]
fn malformed_utf8_replaced_and_later_bom_preserved() {
    let mut decoder = Decoder::new(4096).unwrap();
    let messages = feed(&mut decoder, b"data: \xff\n\ndata: \xef\xbb\xbfkept\n\n");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].data, "\u{fffd}");
    assert_eq!(messages[1].data, "\u{feff}kept");
    for (name, size) in [("event", 129), ("id", 513)] {
        let mut decoder = Decoder::new(4096).unwrap();
        let field = format!("{name}: {}\n", "x".repeat(size));
        assert_eq!(
            field.bytes().try_for_each(|b| decoder.push(b).map(|_| ())),
            Err(Error::TooLarge)
        );
    }
}
