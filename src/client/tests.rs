//! Admin client tests against a local stub. No network, no Shopify.

#![allow(clippy::expect_used, clippy::panic)]

use std::time::Duration;

use serde_json::json;

use super::*;
use crate::error::ErrorKind;
use crate::test_support::{Stub, StubResponse};

fn shop() -> ShopDomain {
    ShopDomain::parse("my-store.myshopify.com").expect("valid shop")
}

fn fast_retry(max_retries: u32) -> RetryPolicy {
    RetryPolicy::new(max_retries, Duration::from_millis(5))
        .with_initial_backoff(Duration::from_millis(1))
}

fn client(stub: &Stub) -> ShopifyClient {
    ShopifyClient::new(shop(), ApiVersion::default(), "shpat_secret_token")
        .expect("client builds")
        .with_base_url(format!("{}/", stub.base_url))
        .with_retry(fast_retry(2))
}

/// A client with a 100 ms timeout, so a slow stub reply is a lost reply.
fn short_timeout_client(stub: &Stub) -> ShopifyClient {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_millis(100))
        .build()
        .expect("http client builds");
    ShopifyClient::from_parts(http, shop(), ApiVersion::default(), "tok".to_owned())
        .with_base_url(&stub.base_url)
        .with_retry(fast_retry(2))
}

fn throttled(requested: f64, available: f64, restore: f64) -> serde_json::Value {
    json!({
        "errors": [{"message": "Throttled", "extensions": {"code": "THROTTLED"}}],
        "extensions": {"cost": {
            "requestedQueryCost": requested,
            "actualQueryCost": null,
            "throttleStatus": {
                "maximumAvailable": 1000.0,
                "currentlyAvailable": available,
                "restoreRate": restore
            }
        }}
    })
}

#[test]
fn new_rejects_a_blank_token() {
    let err = ShopifyClient::new(shop(), ApiVersion::default(), " ").expect_err("blank token");
    assert_eq!(err.kind(), ErrorKind::Config);
}

#[test]
fn endpoint_defaults_to_the_shop_host() {
    let client = ShopifyClient::new(shop(), ApiVersion::default(), "t").expect("client builds");
    assert_eq!(
        client.endpoint(),
        "https://my-store.myshopify.com/admin/api/2026-10/graphql.json"
    );
    assert_eq!(client.shop().as_str(), "my-store.myshopify.com");
    assert_eq!(client.api_version().as_str(), "2026-10");
}

#[test]
fn debug_redacts_the_token() {
    let client = ShopifyClient::new(shop(), ApiVersion::default(), "shpat_secret_token")
        .expect("client builds");
    let debug = format!("{client:?}");
    assert!(!debug.contains("shpat_secret_token"), "{debug}");
}

#[tokio::test]
async fn graphql_posts_query_and_returns_data() {
    let stub = Stub::start(vec![StubResponse::json(
        200,
        &json!({"data": {"shop": {"name": "Test"}}}),
    )])
    .await;
    let data = client(&stub)
        .graphql("query { shop { name } }", json!({"a": 1}))
        .await
        .expect("query works");
    assert_eq!(data, json!({"shop": {"name": "Test"}}));

    let seen = stub.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, "/admin/api/2026-10/graphql.json");
    assert_eq!(
        seen[0].header(ACCESS_TOKEN_HEADER),
        Some("shpat_secret_token")
    );
    assert_eq!(
        seen[0].json(),
        json!({"query": "query { shop { name } }", "variables": {"a": 1}})
    );
}

#[tokio::test]
async fn graphql_errors_surface_their_messages() {
    let stub = Stub::start(vec![StubResponse::json(
        200,
        &json!({"errors": [{"message": "Field 'x' doesn't exist"}, {"message": "second"}]}),
    )])
    .await;
    let err = client(&stub)
        .graphql("query { x }", json!({}))
        .await
        .expect_err("graphql error");
    match err {
        Error::GraphQl(messages) => {
            assert_eq!(messages, vec!["Field 'x' doesn't exist", "second"]);
        }
        other => panic!("expected GraphQl, got {other:?}"),
    }
}

#[tokio::test]
async fn http_errors_keep_status_and_truncate_body() {
    let long = "x".repeat(2_000);
    let stub = Stub::start(vec![StubResponse::text(401, &long)]).await;
    let err = client(&stub)
        .graphql("query { shop { name } }", json!({}))
        .await
        .expect_err("401");
    match &err {
        Error::ShopifyApi { status, body } => {
            assert_eq!(*status, 401);
            assert_eq!(body.chars().count(), MAX_ERROR_BODY_CHARS);
        }
        other => panic!("expected ShopifyApi, got {other:?}"),
    }
    assert!(!err.to_string().contains("shpat_secret_token"));
    assert_eq!(stub.requests().len(), 1, "a 401 does not retry");
}

#[tokio::test]
async fn mutation_is_not_sent_again_after_a_server_error() {
    let stub = Stub::start(vec![
        StubResponse::text(503, "down"),
        StubResponse::json(200, &json!({"data": {"x": 1}})),
    ])
    .await;
    let err = client(&stub)
        .graphql("mutation OrderCreate { x }", json!({}))
        .await
        .expect_err("503");
    assert_eq!(err.kind(), ErrorKind::OutcomeUnknown);
    match err {
        Error::OutcomeUnknown { operation } => assert_eq!(operation, "OrderCreate"),
        other => panic!("expected OutcomeUnknown, got {other:?}"),
    }
    assert_eq!(stub.requests().len(), 1, "sent two times");
}

#[tokio::test]
async fn mutation_is_not_sent_again_after_a_lost_reply() {
    let stub = Stub::start(vec![
        StubResponse::json(200, &json!({"data": {"x": 1}})).delayed(Duration::from_millis(500)),
        StubResponse::json(200, &json!({"data": {"x": 1}})),
    ])
    .await;
    let err = short_timeout_client(&stub)
        .graphql("mutation { x }", json!({}))
        .await
        .expect_err("timeout");
    assert_eq!(err.kind(), ErrorKind::OutcomeUnknown);
    assert_eq!(stub.requests().len(), 1, "sent two times");
}

#[tokio::test]
async fn query_retries_a_server_error() {
    let stub = Stub::start(vec![
        StubResponse::text(502, "bad gateway"),
        StubResponse::json(200, &json!({"data": {"ok": true}})),
    ])
    .await;
    let data = client(&stub)
        .graphql("query { ok }", json!({}))
        .await
        .expect("retry works");
    assert_eq!(data, json!({"ok": true}));
    assert_eq!(stub.requests().len(), 2);
}

#[tokio::test]
async fn query_retries_a_lost_reply() {
    let stub = Stub::start(vec![
        StubResponse::json(200, &json!({"data": {"ok": 1}})).delayed(Duration::from_millis(500)),
        StubResponse::json(200, &json!({"data": {"ok": true}})),
    ])
    .await;
    let data = short_timeout_client(&stub)
        .graphql("{ ok }", json!({}))
        .await
        .expect("retry works");
    assert_eq!(data, json!({"ok": true}));
    assert_eq!(stub.requests().len(), 2);
}

#[tokio::test]
async fn server_error_on_a_query_stops_when_retries_run_out() {
    let stub = Stub::start(vec![
        StubResponse::text(500, "a"),
        StubResponse::text(500, "b"),
        StubResponse::text(500, "c"),
    ])
    .await;
    let err = client(&stub)
        .graphql("query { ok }", json!({}))
        .await
        .expect_err("500");
    assert!(matches!(err, Error::ShopifyApi { status: 500, .. }));
    assert_eq!(stub.requests().len(), 3);
}

#[tokio::test]
async fn idempotent_mutation_retries_a_server_error() {
    let stub = Stub::start(vec![
        StubResponse::text(500, "oops"),
        StubResponse::json(
            200,
            &json!({"data": {"refundCreate": {"refund": {"id": "1"}}}}),
        ),
    ])
    .await;
    let doc = r#"mutation Refund($input: RefundInput!) { refundCreate(input: $input) @idempotent(key: "k-1") { refund { id } } }"#;
    let data = client(&stub)
        .graphql_idempotent(doc, json!({"input": {}}))
        .await
        .expect("retry works");
    assert_eq!(data["refundCreate"]["refund"]["id"], "1");
    let requests = stub.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].body, requests[1].body,
        "the retry sends the same key"
    );
}

#[tokio::test]
async fn idempotent_mutation_waits_for_a_concurrent_first_send() {
    let concurrent = json!({
        "errors": [{"message": "busy", "extensions": {"code": "IDEMPOTENCY_CONCURRENT_REQUEST"}}]
    });
    let stub = Stub::start(vec![
        StubResponse::json(200, &concurrent),
        StubResponse::json(200, &json!({"data": {"ok": true}})),
    ])
    .await;
    let data = client(&stub)
        .with_retry(RetryPolicy::new(2, Duration::from_secs(2)))
        .graphql_idempotent("mutation { ok }", json!({}))
        .await
        .expect("retry works");
    assert_eq!(data, json!({"ok": true}));
    assert_eq!(stub.requests().len(), 2);
}

#[tokio::test]
async fn connect_error_is_reported_without_an_unknown_outcome() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("binds")
        .local_addr()
        .expect("addr")
        .port();
    let err = ShopifyClient::new(shop(), ApiVersion::default(), "tok")
        .expect("client builds")
        .with_base_url(format!("http://127.0.0.1:{port}"))
        .with_retry(fast_retry(2))
        .graphql("mutation { x }", json!({}))
        .await
        .expect_err("refused");
    // Nothing was sent, so the outcome is known.
    assert_eq!(err.kind(), ErrorKind::Http);
}

#[tokio::test]
async fn long_throttle_stops_with_the_wait() {
    let stub = Stub::start(vec![StubResponse::json(200, &throttled(1000.0, 0.0, 50.0))]).await;
    let err = client(&stub)
        .graphql("query { ok }", json!({}))
        .await
        .expect_err("20 s is longer than the 5 ms cap");
    match err {
        Error::Throttled {
            retries,
            retry_after,
        } => {
            assert_eq!(retries, 0);
            assert_eq!(retry_after, Duration::from_secs(20));
        }
        other => panic!("expected Throttled, got {other:?}"),
    }
    assert_eq!(stub.requests().len(), 1);
}

#[test]
fn documents_are_classified() {
    for query in [
        "{ shop { name } }",
        "query { ok }",
        "query Q($a: ID) { ok }",
        "  # comment\n query{ok}",
        "\u{feff}query{ok}",
        ",{ok}",
    ] {
        assert!(is_query(query), "{query:?}");
    }
    for mutation in [
        "mutation { x }",
        "mutation M { x }",
        "queryX { x }",
        "# query\nmutation { x }",
        "subscription { x }",
        "",
        "garbage",
    ] {
        assert!(!is_query(mutation), "{mutation:?}");
    }
    assert_eq!(
        operation_name("mutation OrderCreate($a: ID) { x }"),
        "OrderCreate"
    );
    assert_eq!(operation_name("query Shop { x }"), "Shop");
    assert_eq!(operation_name("mutation { x }"), "anonymous");
    assert_eq!(operation_name("{ x }"), "anonymous");
    assert_eq!(
        operation_name(&format!("mutation {}", "a".repeat(100))).len(),
        64
    );
}

#[test]
fn retry_policy_is_clamped() {
    assert_eq!(RetryPolicy::new(0, Duration::ZERO).rule().max_attempts, 1);
    assert_eq!(RetryPolicy::new(2, Duration::ZERO).rule().max_attempts, 3);
    assert_eq!(
        RetryPolicy::new(u32::MAX, Duration::MAX)
            .rule()
            .max_attempts,
        policy::MAX_ATTEMPTS
    );
    assert_eq!(
        RetryPolicy::new(1, Duration::MAX).rule().max_wait_ms,
        u64::MAX
    );
}

#[tokio::test]
async fn subscribe_webhook_refuses_compliance_and_bad_topics() {
    let stub = Stub::start(vec![]).await;
    let err = client(&stub)
        .subscribe_webhook(Topic::SHOP_REDACT, "https://a.example.com")
        .await
        .expect_err("compliance");
    assert_eq!(err.kind(), ErrorKind::Config);
    let err = client(&stub)
        .subscribe_webhook("Orders", "https://a.example.com")
        .await
        .expect_err("malformed");
    assert_eq!(err.kind(), ErrorKind::InvalidRequest);
    assert!(stub.requests().is_empty());
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let target = Stub::start(vec![StubResponse::json(200, &json!({"data": {}}))]).await;
    let stub = Stub::start(vec![
        StubResponse::text(307, "").header("location", &format!("{}/steal", target.base_url)),
    ])
    .await;
    let err = client(&stub)
        .graphql("{ ok }", json!({}))
        .await
        .expect_err("redirect is an error");
    assert_eq!(err.kind(), ErrorKind::ShopifyApi);
    assert!(target.requests().is_empty(), "the token never leaves");
}

#[tokio::test]
async fn throttled_graphql_retries_then_succeeds() {
    let stub = Stub::start(vec![
        // (100 - 99) / 50 = 20 ms, raised to the 100 ms floor.
        StubResponse::json(200, &throttled(100.0, 99.0, 50.0)),
        StubResponse::json(200, &json!({"data": {"ok": true}})),
    ])
    .await;
    let data = client(&stub)
        .with_retry(RetryPolicy::new(2, Duration::from_secs(1)))
        .graphql("query { ok }", json!({}))
        .await
        .expect("retry works");
    assert_eq!(data, json!({"ok": true}));
    assert_eq!(stub.requests().len(), 2);
}

#[tokio::test]
async fn throttled_mutation_retries_because_shopify_did_not_run_it() {
    let stub = Stub::start(vec![
        StubResponse::text(429, "slow down").header("retry-after", "0.001"),
        StubResponse::json(200, &json!({"data": {"x": 1}})),
    ])
    .await;
    client(&stub)
        .graphql("mutation { x }", json!({}))
        .await
        .expect("retry works");
    assert_eq!(stub.requests().len(), 2);
}

#[tokio::test]
async fn http_429_retries_then_succeeds() {
    let stub = Stub::start(vec![
        StubResponse::text(429, "slow down").header("retry-after", "0.001"),
        StubResponse::json(200, &json!({"data": {"ok": true}})),
    ])
    .await;
    client(&stub)
        .graphql("query { ok }", json!({}))
        .await
        .expect("retry works");
    assert_eq!(stub.requests().len(), 2);
}

#[tokio::test]
async fn throttle_retries_run_out() {
    let stub = Stub::start(vec![
        StubResponse::json(200, &throttled(100.0, 99.0, 50.0)),
        StubResponse::json(200, &throttled(100.0, 99.0, 50.0)),
        StubResponse::json(200, &throttled(100.0, 99.0, 50.0)),
    ])
    .await;
    let err = client(&stub)
        .with_retry(RetryPolicy::new(2, Duration::from_secs(1)))
        .graphql("query { ok }", json!({}))
        .await
        .expect_err("retries run out");
    match err {
        Error::Throttled {
            retries,
            retry_after,
        } => {
            assert_eq!(retries, 2);
            assert_eq!(retry_after, Duration::from_millis(100));
        }
        other => panic!("expected Throttled, got {other:?}"),
    }
    assert_eq!(stub.requests().len(), 3);
}

#[tokio::test]
async fn zero_retries_fail_on_the_first_throttle() {
    let stub = Stub::start(vec![StubResponse::text(429, "slow down")]).await;
    let err = client(&stub)
        .with_retry(fast_retry(0))
        .graphql("query { ok }", json!({}))
        .await
        .expect_err("no retries");
    assert_eq!(err.kind(), ErrorKind::Throttled);
    assert_eq!(stub.requests().len(), 1);
}

#[tokio::test]
async fn query_deserializes_data() {
    #[derive(Debug, serde::Deserialize)]
    struct Data {
        count: u32,
    }
    let stub = Stub::start(vec![
        StubResponse::json(200, &json!({"data": {"count": 7}})),
        StubResponse::json(200, &json!({"data": {"count": "seven"}})),
    ])
    .await;
    let data: Data = client(&stub)
        .query("query { count }", json!({}))
        .await
        .expect("typed query");
    assert_eq!(data.count, 7);
    let err = client(&stub)
        .query::<Data>("query { count }", json!({}))
        .await
        .expect_err("wrong shape");
    assert_eq!(err.kind(), ErrorKind::UnexpectedResponse);
}

#[tokio::test]
async fn missing_data_is_an_error() {
    let stub = Stub::start(vec![StubResponse::json(200, &json!({}))]).await;
    let err = client(&stub)
        .graphql("query { x }", json!({}))
        .await
        .expect_err("no data");
    assert_eq!(err.kind(), ErrorKind::UnexpectedResponse);
}

#[tokio::test]
async fn non_json_success_is_an_error() {
    let stub = Stub::start(vec![StubResponse::text(200, "<html>")]).await;
    let err = client(&stub)
        .graphql("query { x }", json!({}))
        .await
        .expect_err("not json");
    assert_eq!(err.kind(), ErrorKind::UnexpectedResponse);
}

#[tokio::test]
async fn shop_info_reads_name_and_domain() {
    let stub = Stub::start(vec![StubResponse::json(
        200,
        &json!({"data": {"shop": {"name": "Test Store", "myshopifyDomain": "my-store.myshopify.com"}}}),
    )])
    .await;
    let info = client(&stub).shop_info().await.expect("shop info");
    assert_eq!(info.name, "Test Store");
    assert_eq!(info.myshopify_domain, "my-store.myshopify.com");
}

#[tokio::test]
async fn subscribe_webhook_sends_enum_topic_and_returns_id() {
    let stub = Stub::start(vec![StubResponse::json(
        200,
        &json!({"data": {"webhookSubscriptionCreate": {
            "webhookSubscription": {"id": "gid://shopify/WebhookSubscription/1"},
            "userErrors": []
        }}}),
    )])
    .await;
    let id = client(&stub)
        .subscribe_webhook("orders/create", "https://app.example.com/shopify/webhooks")
        .await
        .expect("subscribed");
    assert_eq!(id, "gid://shopify/WebhookSubscription/1");
    let body = stub.requests()[0].json();
    assert_eq!(body["variables"]["topic"], "ORDERS_CREATE");
    assert_eq!(
        body["variables"]["webhookSubscription"]["uri"],
        "https://app.example.com/shopify/webhooks"
    );
    assert!(
        body["query"]
            .as_str()
            .expect("query")
            .contains("webhookSubscriptionCreate")
    );
}

#[tokio::test]
async fn subscribe_webhook_surfaces_user_errors() {
    let stub = Stub::start(vec![StubResponse::json(
        200,
        &json!({"data": {"webhookSubscriptionCreate": {
            "webhookSubscription": null,
            "userErrors": [{"field": ["uri"], "message": "Address is invalid"}]
        }}}),
    )])
    .await;
    let err = client(&stub)
        .subscribe_webhook("orders/create", "nope")
        .await
        .expect_err("user error");
    match err {
        Error::GraphQl(messages) => assert_eq!(messages, vec!["Address is invalid"]),
        other => panic!("expected GraphQl, got {other:?}"),
    }
}

#[test]
fn throttle_wait_uses_cost_and_restore_rate() {
    assert_eq!(
        throttle_wait(&throttled(100.0, 50.0, 50.0)),
        Some(Duration::from_secs(1))
    );
    assert_eq!(
        throttle_wait(&throttled(300.0, 50.0, 100.0)),
        Some(Duration::from_millis(2_500))
    );
    // Enough capacity already: a short floor wait, not zero.
    assert_eq!(
        throttle_wait(&throttled(10.0, 50.0, 50.0)),
        Some(Duration::from_millis(100))
    );
}

#[test]
fn throttle_wait_defaults_to_one_second() {
    let bare = json!({"errors": [{"message": "Throttled", "extensions": {"code": "THROTTLED"}}]});
    assert_eq!(throttle_wait(&bare), Some(Duration::from_secs(1)));
    let zero_rate = throttled(100.0, 0.0, 0.0);
    assert_eq!(throttle_wait(&zero_rate), Some(Duration::from_secs(1)));
}

#[test]
fn throttle_wait_ignores_other_errors() {
    assert_eq!(throttle_wait(&json!({"data": {}})), None);
    assert_eq!(
        throttle_wait(&json!({"errors": [{"message": "bad", "extensions": {"code": "OTHER"}}]})),
        None
    );
}

#[test]
fn retry_after_reads_seconds() {
    let mut headers = reqwest::header::HeaderMap::new();
    assert_eq!(retry_after(&headers), Duration::from_secs(1));
    headers.insert("retry-after", "2.5".parse().expect("header"));
    assert_eq!(retry_after(&headers), Duration::from_millis(2_500));
    headers.insert("retry-after", "soon".parse().expect("header"));
    assert_eq!(retry_after(&headers), Duration::from_secs(1));
    headers.insert("retry-after", "-3".parse().expect("header"));
    assert_eq!(retry_after(&headers), Duration::from_secs(1));
}
