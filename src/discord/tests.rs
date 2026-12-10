use super::*;
#[tokio::test]
async fn rejected_requests_preserve_discord_codes_routes_and_form_fields_without_retry() {
    let (endpoint,task)=crate::test_http::server(vec![
        crate::test_http::Response::json(404,json!({"code":10008,"message":"Unknown Message"})),
        crate::test_http::Response::json(400,json!({"code":50035,"message":"Invalid Form Body","errors":{"embeds":{"0":{"description":{"_errors":[{"message":"Too long"}]}}}}})),
    ]).await;
    let api = client(&endpoint);
    let missing = api
        .call(Method::GET, "/channels/50/messages/999", None)
        .await
        .unwrap_err();
    assert!(
        missing
            .downcast_ref::<DiscordHttpError>()
            .unwrap()
            .missing_message()
    );
    assert!(missing.to_string().contains("10008") && missing.to_string().contains("/messages/999"));
    let invalid = api
        .call(
            Method::PATCH,
            "/channels/50/messages/70",
            Some(json!({"embeds":[]})),
        )
        .await
        .unwrap_err();
    assert!(invalid.to_string().contains("embeds.0.description"));
    let requests = task.await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[1].method, "PATCH");
}
use crate::test_http::{Response, server};
use std::sync::Arc;

fn client(endpoint: &str) -> DiscordRest {
    let client = DiscordRest::with_endpoint(
        "fixture-token".into(),
        endpoint,
        Duration::from_secs(2),
        Duration::ZERO,
    )
    .unwrap();
    client.set_bot_id(99);
    client
}
#[tokio::test]
async fn a_reason_is_sent_url_encoded_for_the_audit_log_only_when_given() {
    let (endpoint, task) = server(vec![Response::empty(), Response::empty()]).await;
    let api = client(&endpoint);
    api.call_with_reason(
        Method::DELETE,
        "/guilds/10/members/2",
        None,
        "Requested by léa (4): spam & ads",
    )
    .await
    .unwrap();
    api.call(Method::DELETE, "/guilds/10/members/3", None)
        .await
        .unwrap();
    let requests = task.await.unwrap();
    assert!(
        requests[0].headers.to_lowercase().contains(
            "x-audit-log-reason: requested%20by%20l%c3%a9a%20%284%29%3a%20spam%20%26%20ads"
        ),
        "{}",
        requests[0].headers
    );
    assert!(
        !requests[1]
            .headers
            .to_lowercase()
            .contains("x-audit-log-reason")
    );
    assert_eq!(audit_reason(&"é".repeat(400)).len(), 300 * 6);
}
#[tokio::test]
async fn explicit_429_rejection_retries_the_exact_body_after_the_longest_reported_delay() {
    let mut limited = Response::json(429, json!({"retry_after":0.025,"global":false}));
    limited.headers.push(("Retry-After".into(), "0.005".into()));
    let (endpoint, task) = server(vec![limited, Response::empty()]).await;
    let body = json!({"content":"hello","allowed_mentions":{"parse":[]}});
    client(&endpoint)
        .call(Method::POST, "/channels/50/messages", Some(body.clone()))
        .await
        .unwrap();
    let requests = task.await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/channels/50/messages");
        assert_eq!(request.body, body);
    }
    assert!(requests[1].at.duration_since(requests[0].at) >= Duration::from_millis(70));
}
#[tokio::test]
async fn a_429_with_a_non_json_body_still_retries_after_the_header_delay() {
    let limited = Response {
        status: 429,
        headers: vec![("Retry-After".into(), "0.01".into())],
        body: "<html>Too Many Requests</html>".into(),
        delay: Duration::ZERO,
    };
    let (endpoint, task) = server(vec![limited, Response::empty()]).await;
    client(&endpoint)
        .call(Method::DELETE, "/test", None)
        .await
        .unwrap();
    assert_eq!(task.await.unwrap().len(), 2);
}
#[tokio::test]
async fn repeated_429_stops_at_three_attempts_without_recursion() {
    let (endpoint, task) = server(
        (0..3)
            .map(|_| Response::json(429, json!({"retry_after":0.0})))
            .collect(),
    )
    .await;
    let error = client(&endpoint)
        .call(Method::DELETE, "/channels/50/messages/70", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("429") && error.contains("three attempts"));
    assert_eq!(task.await.unwrap().len(), 3);
}
#[tokio::test]
async fn global_cooldown_blocks_concurrent_requests_until_rejected_request_is_retried() {
    let (endpoint, task) = server(vec![
        Response::json(429, json!({"retry_after":0.02,"global":true})),
        Response::empty(),
        Response::empty(),
    ])
    .await;
    let client = Arc::new(client(&endpoint));
    let (first, second) = tokio::join!(
        client.call(Method::DELETE, "/first", None),
        client.call(Method::DELETE, "/second", None)
    );
    first.unwrap();
    second.unwrap();
    let requests = task.await.unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|request| request.path.as_str())
            .collect::<Vec<_>>(),
        vec!["/first", "/first", "/second"]
    );
    assert!(requests[1].at.duration_since(requests[0].at) >= Duration::from_millis(65));
}
#[tokio::test]
async fn successful_exhausted_bucket_delays_the_next_request() {
    let mut exhausted = Response::empty();
    exhausted.headers = vec![
        ("X-RateLimit-Remaining".into(), "0".into()),
        ("X-RateLimit-Reset-After".into(), "0.02".into()),
    ];
    let (endpoint, task) = server(vec![exhausted, Response::empty()]).await;
    let client = client(&endpoint);
    client.call(Method::DELETE, "/first", None).await.unwrap();
    client.call(Method::DELETE, "/second", None).await.unwrap();
    let requests = task.await.unwrap();
    assert!(requests[1].at.duration_since(requests[0].at) >= Duration::from_millis(65));
}
#[tokio::test]
async fn permission_errors_server_errors_and_malformed_successes_are_not_retried() {
    for status in [403, 500, 502, 200] {
        let mut response = Response::json(status, json!({}));
        response.body = "private-error-body".into();
        let (endpoint, task) = server(vec![response]).await;
        let error = client(&endpoint)
            .call(
                Method::POST,
                "/channels/50/messages",
                Some(json!({"content":"test"})),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-error-body"));
        if status != 200 {
            assert!(error.contains(&status.to_string()));
        }
        assert_eq!(task.await.unwrap().len(), 1);
    }
}
#[tokio::test]
async fn timeout_after_a_write_has_uncertain_outcome_and_is_not_retried() {
    let mut response = Response::empty();
    response.delay = Duration::from_millis(120);
    let (endpoint, task) = server(vec![response]).await;
    let client = DiscordRest::with_endpoint(
        "fixture-token".into(),
        &endpoint,
        Duration::from_millis(20),
        Duration::ZERO,
    )
    .unwrap();
    client.set_bot_id(99);
    let error = client
        .call(Method::DELETE, "/channels/50/messages/70", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown"));
    assert_eq!(task.await.unwrap().len(), 1);
}
#[tokio::test]
async fn a_request_still_waiting_for_a_cooldown_when_the_budget_ends_was_never_sent() {
    let mut exhausted = Response::empty();
    exhausted.headers = vec![
        ("X-RateLimit-Remaining".into(), "0".into()),
        ("X-RateLimit-Reset-After".into(), "0.5".into()),
    ];
    let (endpoint, task) = server(vec![exhausted]).await;
    let mut client = client(&endpoint);
    client.budget = Duration::from_millis(100);
    client.call(Method::DELETE, "/first", None).await.unwrap();
    let error = client
        .call(Method::DELETE, "/second", None)
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<DiscordNotSent>().is_some(), "{error}");
    assert!(!error.to_string().contains("unknown"));
    assert_eq!(task.await.unwrap().len(), 1);
}
#[tokio::test]
async fn a_request_the_server_never_answers_within_the_budget_stays_uncertain() {
    let mut response = Response::empty();
    response.delay = Duration::from_millis(300);
    let (endpoint, task) = server(vec![response]).await;
    let mut client = client(&endpoint);
    client.budget = Duration::from_millis(100);
    let error = client
        .call(Method::DELETE, "/channels/50/messages/70", None)
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<DiscordNotSent>().is_none());
    assert!(error.to_string().contains("may be unknown"), "{error}");
    assert_eq!(task.await.unwrap().len(), 1);
}
#[tokio::test]
async fn invalid_or_excessive_retry_delays_do_not_cause_early_retry_or_long_sleep() {
    for value in [
        json!({"retry_after":-1}),
        json!({"retry_after":3600}),
        json!({}),
    ] {
        let (endpoint, task) = server(vec![Response::json(429, value)]).await;
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            client(&endpoint).call(Method::DELETE, "/test", None),
        )
        .await
        .unwrap();
        assert!(result.unwrap_err().to_string().contains("429"));
        assert_eq!(task.await.unwrap().len(), 1);
    }
    assert!(valid_seconds(f64::NAN).is_none());
    assert!(valid_seconds(f64::INFINITY).is_none());
}

#[tokio::test]
async fn a_rate_limited_purge_resumes_at_the_rejected_message_without_replaying_completed_deletions()
 {
    let (endpoint, server) = server(vec![
        Response::empty(),
        Response::json(429, json!({"retry_after":0.0})),
        Response::empty(),
        Response::empty(),
    ])
    .await;
    let prepared = crate::tools::Prepared {
        guild: 10,
        operations: ["70", "71", "72"]
            .iter()
            .map(|id| crate::tools::Operation {
                method: "DELETE".into(),
                path: format!("/channels/50/messages/{id}"),
                body: None,
            })
            .collect(),
        guards: vec![],
        summary: "Delete three exact messages".into(),
        read_result: None,
    };
    let output = crate::tools::execute_operations(&prepared, &client(&endpoint))
        .await
        .unwrap();
    assert_eq!(output.len(), 3);
    let paths = server
        .await
        .unwrap()
        .into_iter()
        .map(|request| request.path)
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        vec![
            "/channels/50/messages/70",
            "/channels/50/messages/71",
            "/channels/50/messages/71",
            "/channels/50/messages/72"
        ]
    );
}
