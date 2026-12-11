//! Email tests with Mailpit (`make mail-up`: SMTP 1026, API 8026).

mod common;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{HARD_JOB_NAME, install_crypto_provider, late_message, provider};
use cronchk_providers::{Provider, SendError};
use serde_json::Value;

const MAILPIT_API: &str = "http://127.0.0.1:8026/api/v1";

/// An email provider for the local Mailpit, with no TLS.
fn email(extra: &[(&str, &str)]) -> Arc<dyn Provider> {
    let mut settings = vec![
        ("smtp_host", "127.0.0.1"),
        ("smtp_port", "1026"),
        ("tls", "none"),
        ("from", "cronchk <cronchk@example.com>"),
    ];
    settings.extend_from_slice(extra);
    provider("email", &settings)
}

/// An address that no other test uses.
fn unique_address(name: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    format!("{name}-{nanos}@example.com")
}

/// Read the message to `address` from the Mailpit API.
async fn read_message(address: &str) -> Value {
    install_crypto_provider();
    let client = reqwest::Client::new();
    for _ in 0..50 {
        let search = url::Url::parse_with_params(
            &format!("{MAILPIT_API}/search"),
            &[("query", format!("to:\"{address}\""))],
        )
        .expect("search URL");
        let found: Value = client
            .get(search)
            .send()
            .await
            .expect("Mailpit search (run make mail-up)")
            .json()
            .await
            .expect("search JSON");
        if let Some(id) = found["messages"][0]["ID"].as_str() {
            return client
                .get(format!("{MAILPIT_API}/message/{id}"))
                .send()
                .await
                .expect("Mailpit message")
                .json()
                .await
                .expect("message JSON");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no message to {address} in Mailpit");
}

#[tokio::test]
async fn send_delivers_a_plain_text_email() {
    let address = unique_address("ops");
    email(&[])
        .send(&address, &late_message())
        .await
        .expect("send");
    let message = read_message(&address).await;
    assert_eq!(message["Subject"], format!("Late: {HARD_JOB_NAME}"));
    assert_eq!(message["From"]["Address"], "cronchk@example.com");
    assert_eq!(message["From"]["Name"], "cronchk");
    assert_eq!(message["To"][0]["Address"], address.as_str());
    assert!(
        message["MessageID"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "{message}"
    );
    let text = message["Text"].as_str().expect("text body");
    assert!(
        text.contains("Run r1 did not complete in 15 minutes."),
        "{text}"
    );
    assert!(
        text.contains("https://cronchk.example.com/o/acme/jobs/1"),
        "{text}"
    );
}

#[tokio::test]
async fn a_subject_with_accents_arrives_whole() {
    let address = unique_address("acentos");
    let mut message = late_message();
    message.language = "pt-BR".into();
    message.title = "Atrasado: backup de produção às 3h".into();
    message.text = "A execução r1 não terminou.".into();
    email(&[]).send(&address, &message).await.expect("send");
    let received = read_message(&address).await;
    assert_eq!(received["Subject"], "Atrasado: backup de produção às 3h");
    assert!(
        received["Text"]
            .as_str()
            .expect("text")
            .contains("A execução r1 não terminou.")
    );
}

#[tokio::test]
async fn a_receiver_with_an_uppercase_domain_gets_the_email() {
    let address = unique_address("upper");
    let (user, domain) = address.split_once('@').expect("address");
    email(&[])
        .send(
            &format!("{user}@{}", domain.to_uppercase()),
            &late_message(),
        )
        .await
        .expect("send");
    let message = read_message(&address).await;
    assert_eq!(message["To"][0]["Address"], address.as_str());
}

#[tokio::test]
async fn the_settings_check_logs_in() {
    let provider = email(&[("username", "cronchk"), ("password", "secret")]);
    assert_eq!(provider.check_settings().await, Ok(()));
}

#[tokio::test]
async fn a_closed_port_is_a_retry() {
    let closed = common::closed_port_url();
    let port = closed.rsplit(':').next().expect("port");
    let provider = provider(
        "email",
        &[
            ("smtp_host", "127.0.0.1"),
            ("smtp_port", port),
            ("tls", "none"),
            ("from", "cronchk@example.com"),
        ],
    );
    let error = provider
        .send("ops@example.com", &late_message())
        .await
        .expect_err("closed port");
    assert!(error.is_retry(), "{error}");
    assert!(
        provider
            .check_settings()
            .await
            .expect_err("closed")
            .is_retry()
    );
}

#[tokio::test]
async fn a_bad_receiver_is_permanent() {
    let error = email(&[])
        .send("ops at example", &late_message())
        .await
        .expect_err("bad receiver");
    assert!(matches!(error, SendError::Permanent(_)), "{error}");
}

#[tokio::test]
async fn tls_to_a_server_with_no_tls_is_permanent() {
    // Mailpit on port 1026 does not speak TLS: the handshake fails.
    let provider = provider(
        "email",
        &[
            ("smtp_host", "127.0.0.1"),
            ("smtp_port", "1026"),
            ("tls", "tls"),
            ("from", "cronchk@example.com"),
        ],
    );
    let error = provider.check_settings().await.expect_err("no TLS");
    assert!(matches!(error, SendError::Permanent(_)), "{error}");
}

#[tokio::test]
async fn starttls_to_a_server_with_no_starttls_is_permanent() {
    let provider = provider(
        "email",
        &[
            ("smtp_host", "127.0.0.1"),
            ("smtp_port", "1026"),
            ("tls", "starttls"),
            ("from", "cronchk@example.com"),
        ],
    );
    let error = provider
        .send("ops@example.com", &late_message())
        .await
        .expect_err("no STARTTLS");
    assert!(matches!(error, SendError::Permanent(_)), "{error}");
}
