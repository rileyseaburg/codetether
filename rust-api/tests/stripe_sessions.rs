use codetether_api::{
    billing::stripe_sessions::{self as stripe, Checkout, Error},
    http::{self, client::LocalClient},
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread::JoinHandle,
    time::Duration,
};
fn gateway(status: u16, body: &str) -> (LocalClient, JoinHandle<http::Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(3))
        .unwrap()
        .with_bearer("test-gateway")
        .unwrap();
    let body = body.to_owned();
    let task = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let request = http::read_request(&mut BufReader::new(&mut stream)).unwrap();
        write!(
            stream,
            "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        request
    });
    (client, task)
}
fn request() -> Checkout<'static> {
    Checkout {
        customer: "cus_one",
        user: "user&one",
        price: "price_pro",
        success_url: "https://app.example/success?session={CHECKOUT_SESSION_ID}&x=1",
        cancel_url: "http://localhost:3000/billing",
    }
}
#[test]
fn sends_stripe_forms_and_checks_returned_ownership() {
    let (client, server) = gateway(
        200,
        r#"{"id":"cus_one","object":"customer","email":"one+test@example.invalid","metadata":{"user_id":"user&one"}}"#,
    );
    assert_eq!(
        stripe::customer(
            &client,
            "customer-1",
            "user&one",
            "one+test@example.invalid",
            Some("Zoë User")
        )
        .unwrap(),
        "cus_one"
    );
    let req = server.join().unwrap();
    assert_eq!(req.target, "/v1/customers");
    assert_eq!(
        req.header_values("Content-Type").collect::<Vec<_>>(),
        vec![b"application/x-www-form-urlencoded".as_slice()]
    );
    assert_eq!(
        req.header_values("Idempotency-Key").collect::<Vec<_>>(),
        vec![b"customer-1".as_slice()]
    );
    assert_eq!(
        req.header_values("Authorization").collect::<Vec<_>>(),
        vec![b"Bearer test-gateway".as_slice()]
    );
    assert_eq!(
        String::from_utf8(req.body).unwrap(),
        "email=one%2Btest%40example.invalid&metadata%5Buser_id%5D=user%26one&name=Zo%C3%AB%20User"
    );
    let (client, server) = gateway(
        200,
        r#"{"id":"cs_one","object":"checkout.session","customer":"cus_one","client_reference_id":"user&one","mode":"subscription","url":"https://checkout.stripe.com/c/pay/test"}"#,
    );
    let session = stripe::checkout(&client, "checkout-1", request()).unwrap();
    assert_eq!(session.id, "cs_one");
    let req = server.join().unwrap();
    assert_eq!(req.target, "/v1/checkout/sessions");
    let body = String::from_utf8(req.body).unwrap();
    assert!(
        body.contains("line_items%5B0%5D%5Bprice%5D=price_pro&line_items%5B0%5D%5Bquantity%5D=1")
    );
    assert!(body.contains("subscription_data%5Bmetadata%5D%5Buser_id%5D=user%26one"));
    assert!(body.contains("%7BCHECKOUT_SESSION_ID%7D%26x%3D1"));
    let (client, server) = gateway(
        200,
        r#"{"id":"bps_one","object":"billing_portal.session","customer":"cus_one","url":"https://billing.stripe.com/p/session/test"}"#,
    );
    assert!(
        stripe::portal(
            &client,
            "portal-1",
            "cus_one",
            "https://app.example/account"
        )
        .unwrap()
        .url
        .starts_with("https://")
    );
    assert_eq!(server.join().unwrap().target, "/v1/billing_portal/sessions");
}
#[test]
fn uncertain_or_mismatched_responses_never_become_success() {
    for (status, body, expected) in [
        (500, "{}", Error::OutcomeUnknown),
        (302, "{}", Error::OutcomeUnknown),
        (429, "{}", Error::Rejected(429)),
        (200, "not json", Error::OutcomeUnknown),
        (
            200,
            r#"{"id":"bps_one","object":"billing_portal.session","customer":"cus_other","url":"https://billing.stripe.com/test"}"#,
            Error::OutcomeUnknown,
        ),
        (
            200,
            r#"{"id":"bps_one","object":"billing_portal.session","customer":"cus_one","url":"javascript:alert(1)"}"#,
            Error::OutcomeUnknown,
        ),
        (
            200,
            r#"{"id":"bps_one","object":"customer","customer":"cus_one","url":"https://billing.stripe.com/test"}"#,
            Error::OutcomeUnknown,
        ),
    ] {
        let (client, server) = gateway(status, body);
        assert!(
            matches!(stripe::portal(&client,"portal-1","cus_one","https://app.example/account"),Err(e) if e==expected)
        );
        server.join().unwrap();
    }
}
#[test]
fn invalid_inputs_do_not_open_a_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
    for url in [
        "javascript:alert(1)",
        "https://",
        "https://user@app.example/",
        "https://app.example/\r\nx",
        "https://app.example\\@evil/",
    ] {
        assert!(matches!(
            stripe::portal(&client, "key", "cus_one", url),
            Err(Error::Invalid)
        ));
    }
    assert!(matches!(
        stripe::portal(&client, "bad\r\nkey", "cus_one", "https://app.example/"),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        stripe::customer(&client, "key", "user", "email", Some("")),
        Err(Error::Invalid)
    ));
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}

#[test]
fn refuses_cross_user_customers_and_checkout_sessions() {
    let (client, server) = gateway(
        200,
        r#"{"id":"cus_one","object":"customer","email":"one@example.invalid","metadata":{"user_id":"someone-else"}}"#,
    );
    assert!(matches!(
        stripe::customer(
            &client,
            "customer-1",
            "user&one",
            "one@example.invalid",
            None
        ),
        Err(Error::OutcomeUnknown)
    ));
    server.join().unwrap();
    for body in [
        r#"{"id":"cs_one","object":"checkout.session","customer":"cus_other","client_reference_id":"user&one","mode":"subscription","url":"https://checkout.stripe.com/test"}"#,
        r#"{"id":"cs_one","object":"checkout.session","customer":"cus_one","client_reference_id":"someone-else","mode":"subscription","url":"https://checkout.stripe.com/test"}"#,
        r#"{"id":"cs_one","object":"checkout.session","customer":"cus_one","client_reference_id":"user&one","mode":"payment","url":"https://checkout.stripe.com/test"}"#,
    ] {
        let (client, server) = gateway(200, body);
        assert!(matches!(
            stripe::checkout(&client, "checkout-1", request()),
            Err(Error::OutcomeUnknown)
        ));
        server.join().unwrap();
    }
}

#[test]
fn tenant_customers_preserve_ownership_and_distinguish_missing_from_failure() {
    let (client, server) = gateway(
        200,
        r#"{"id":"cus_tenant","object":"customer","email":"a@example.invalid","metadata":{"tenant_id":"tenant&one"}}"#,
    );
    assert_eq!(
        stripe::create_tenant_customer(
            &client,
            "tenant-create",
            "tenant&one",
            "a@example.invalid",
            Some("Tenant One")
        )
        .unwrap(),
        "cus_tenant"
    );
    let req = server.join().unwrap();
    assert_eq!(req.target, "/v1/customers");
    assert_eq!(
        String::from_utf8(req.body).unwrap(),
        "email=a%40example.invalid&metadata%5Btenant_id%5D=tenant%26one&name=Tenant%20One"
    );
    for (status, body, expected) in [
        (
            200,
            r#"{"id":"cus_tenant","object":"customer","metadata":{"tenant_id":"tenant&one"},"default_source":"card_one"}"#,
            Ok(Some(true)),
        ),
        (
            200,
            r#"{"id":"cus_tenant","object":"customer","metadata":{},"default_source":null}"#,
            Ok(Some(false)),
        ),
        (
            200,
            r#"{"id":"cus_tenant","object":"customer","deleted":true}"#,
            Ok(None),
        ),
        (404, r#"{"error":{"code":"resource_missing"}}"#, Ok(None)),
        (
            200,
            r#"{"id":"cus_other","object":"customer","deleted":true}"#,
            Err(Error::OutcomeUnknown),
        ),
        (
            200,
            r#"{"id":"cus_tenant","object":"customer","metadata":{"tenant_id":"other"}}"#,
            Err(Error::OutcomeUnknown),
        ),
        (
            500,
            r#"{"error":{"code":"resource_missing"}}"#,
            Err(Error::OutcomeUnknown),
        ),
        (
            404,
            r#"{"error":{"code":"api_key_expired"}}"#,
            Err(Error::Rejected(404)),
        ),
        (
            200,
            r#"{"id":"cus_tenant","object":"customer","deleted":"true"}"#,
            Err(Error::OutcomeUnknown),
        ),
    ] {
        let (client, server) = gateway(status, body);
        assert_eq!(
            stripe::tenant_customer(&client, "cus_tenant", "tenant&one"),
            expected
        );
        let req = server.join().unwrap();
        assert_eq!(req.method, "GET");
        assert_eq!(req.target, "/v1/customers/cus_tenant");
    }
    let (client, server) = gateway(
        200,
        r#"{"id":"cus_tenant","object":"customer","email":"a@example.invalid","metadata":{"tenant_id":"other"}}"#,
    );
    assert_eq!(
        stripe::create_tenant_customer(
            &client,
            "tenant-create",
            "tenant&one",
            "a@example.invalid",
            None
        ),
        Err(Error::OutcomeUnknown)
    );
    server.join().unwrap();
}

#[test]
fn subscription_mutations_reject_wrong_ownership_and_unapplied_changes() {
    use codetether_api::billing::subscription::{self, Mutation};
    let original = r#"{"id":"sub_one","object":"subscription","customer":"cus_one","status":"active","cancel_at_period_end":false,"items":{"data":[{"id":"si_one","price":"price_old"}]}}"#;
    let (client, server) = gateway(200, original);
    assert!(subscription::prepare(&client, "sub_one", "cus_other").is_err());
    server.join().unwrap();
    let (client, server) = gateway(200, original);
    let owned = subscription::prepare(&client, "sub_one", "cus_one").unwrap();
    server.join().unwrap();
    for action in [
        Mutation::Cancel {
            at_period_end: true,
        },
        Mutation::Cancel {
            at_period_end: false,
        },
        Mutation::Change { price: "price_new" },
    ] {
        let (client, server) = gateway(200, original);
        assert!(matches!(
            subscription::mutate(&client, "change-one", &owned, action, "free"),
            Err(Error::OutcomeUnknown)
        ));
        server.join().unwrap();
    }
    let (client, server) = gateway(
        200,
        &original
            .replace("cus_one", "cus_other")
            .replace("false", "true"),
    );
    assert!(matches!(
        subscription::mutate(
            &client,
            "cancel-one",
            &owned,
            Mutation::Cancel {
                at_period_end: true
            },
            "free"
        ),
        Err(Error::OutcomeUnknown)
    ));
    server.join().unwrap();
}
