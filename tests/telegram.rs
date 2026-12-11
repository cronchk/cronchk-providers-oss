//! Telegram tests with a local Bot API server (wiremock).

mod common;

use common::{HARD_JOB_NAME, closed_port_url, late_message, provider};
use cronchk_providers::{Provider, SendError};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "123456:ABC-def_SECRET";
const SEND_PATH: &str = "/bot123456:ABC-def_SECRET/sendMessage";

fn telegram(server: &MockServer) -> Arc<dyn Provider> {
    provider(
        "telegram",
        &[("bot_token", TOKEN), ("api_url", &server.uri())],
    )
}

async fn answer_send(server: &MockServer, status: u16, body: Value) {
    Mock::given(method("POST"))
        .and(path(SEND_PATH))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .expect(1)
        .mount(server)
        .await;
}

async fn send(server: &MockServer) -> Result<(), SendError> {
    telegram(server)
        .send("-1001234567890", &late_message())
        .await
}

#[tokio::test]
async fn send_posts_plain_text() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(SEND_PATH))
        .and(body_json(json!({
            "chat_id": "-1001234567890",
            "text": format!(
                "Late: {HARD_JOB_NAME}\n\nRun r1 did not complete in 15 minutes.\n\n\
                 https://cronchk.example.com/o/acme/jobs/1"
            ),
            "link_preview_options": {"is_disabled": true},
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true, "result": {}})))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(send(&server).await, Ok(()));
}

#[tokio::test]
async fn the_request_has_no_parse_mode() {
    let server = MockServer::start().await;
    answer_send(&server, 200, json!({"ok": true})).await;
    send(&server).await.expect("send");
    let requests = server.received_requests().await.expect("requests");
    let body: Value = serde_json::from_slice(&requests[0].body).expect("json body");
    assert!(body.get("parse_mode").is_none());
}

#[tokio::test]
async fn too_many_requests_is_a_retry() {
    let server = MockServer::start().await;
    answer_send(
        &server,
        429,
        json!({"ok": false, "error_code": 429, "description": "Too Many Requests: retry after 5",
               "parameters": {"retry_after": 5}}),
    )
    .await;
    let error = send(&server).await.expect_err("429");
    assert_eq!(
        error,
        SendError::Retry {
            reason: "HTTP 429: Too Many Requests: retry after 5".into(),
            after: Some(Duration::from_secs(5)),
        }
    );
}

#[tokio::test]
async fn a_long_wait_time_is_cut_to_one_hour() {
    let server = MockServer::start().await;
    answer_send(
        &server,
        429,
        json!({"ok": false, "parameters": {"retry_after": 86400}}),
    )
    .await;
    let error = send(&server).await.expect_err("429");
    assert_eq!(error.retry_after(), Some(Duration::from_secs(3600)));
}

#[tokio::test]
async fn a_redirect_is_permanent() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(301).insert_header("location", "https://x.example/"))
        .expect(1)
        .mount(&server)
        .await;
    let error = send(&server).await.expect_err("301");
    assert_eq!(
        error,
        SendError::Permanent("the API answered with a redirect (HTTP 301); check api_url".into())
    );
}

#[tokio::test]
async fn a_server_error_is_a_retry() {
    let server = MockServer::start().await;
    answer_send(&server, 502, json!(null)).await;
    assert_eq!(send(&server).await, Err(SendError::retry("HTTP 502")));
}

#[tokio::test]
async fn an_unknown_chat_is_permanent() {
    let server = MockServer::start().await;
    answer_send(
        &server,
        400,
        json!({"ok": false, "error_code": 400, "description": "Bad Request: chat not found"}),
    )
    .await;
    assert_eq!(
        send(&server).await,
        Err(SendError::Permanent(
            "HTTP 400: Bad Request: chat not found".into()
        ))
    );
}

#[tokio::test]
async fn a_blocked_bot_is_permanent() {
    let server = MockServer::start().await;
    answer_send(
        &server,
        403,
        json!({"ok": false, "description": "Forbidden: bot was blocked by the user"}),
    )
    .await;
    assert!(!send(&server).await.expect_err("403").is_retry());
}

#[tokio::test]
async fn a_success_status_with_no_ok_field_is_permanent() {
    let server = MockServer::start().await;
    answer_send(&server, 200, json!({"result": {}})).await;
    assert_eq!(
        send(&server).await,
        Err(SendError::Permanent(
            "unexpected response (HTTP 200); check api_url".into()
        ))
    );
}

#[tokio::test]
async fn a_very_large_response_is_a_retry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(2 * 1024 * 1024)))
        .mount(&server)
        .await;
    assert!(send(&server).await.expect_err("too large").is_retry());
}

#[tokio::test]
async fn a_network_error_is_a_retry_with_no_token_in_the_text() {
    let telegram = provider(
        "telegram",
        &[("bot_token", TOKEN), ("api_url", &closed_port_url())],
    );
    let error = telegram
        .send("-1001234567890", &late_message())
        .await
        .expect_err("closed port");
    assert!(error.is_retry(), "{error}");
    assert!(!error.to_string().contains("SECRET"), "{error}");
}

#[tokio::test]
async fn a_bad_receiver_sends_nothing() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let error = telegram(&server)
        .send("ops channel", &late_message())
        .await
        .expect_err("bad receiver");
    assert!(!error.is_retry());
}

#[tokio::test]
async fn the_settings_check_calls_get_me() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/bot123456:ABC-def_SECRET/getMe"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"ok": true, "result": {"is_bot": true}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(telegram(&server).check_settings().await, Ok(()));
}

#[tokio::test]
async fn the_settings_check_finds_a_bad_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/bot123456:ABC-def_SECRET/getMe"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(
                json!({"ok": false, "error_code": 401, "description": "Unauthorized"}),
            ),
        )
        .mount(&server)
        .await;
    let error = telegram(&server).check_settings().await.expect_err("401");
    assert_eq!(
        error,
        SendError::Permanent("the bot token is not valid (HTTP 401: Unauthorized)".into())
    );
}

#[tokio::test]
async fn a_not_found_answer_points_to_the_token_or_the_api_url() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).set_body_string("Not Found"))
        .mount(&server)
        .await;
    assert_eq!(
        telegram(&server).check_settings().await,
        Err(SendError::Permanent(
            "the bot token or api_url is not valid (HTTP 404)".into()
        ))
    );
}

#[tokio::test]
async fn ok_false_with_a_success_status_shows_the_description() {
    let server = MockServer::start().await;
    answer_send(
        &server,
        200,
        json!({"ok": false, "description": "Bad Request: x"}),
    )
    .await;
    assert_eq!(
        send(&server).await,
        Err(SendError::Permanent("HTTP 200: Bad Request: x".into()))
    );
}
