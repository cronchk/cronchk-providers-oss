//! The HTTP client and the helpers that the HTTP providers share.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use reqwest::header::RETRY_AFTER;
use reqwest::{Client, Response, StatusCode};
use rustls_platform_verifier::BuilderVerifierExt;
use serde_json::Value;

use crate::SendError;

/// The longest time of one request to a provider, connection included.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// The longest time to open a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The most bytes read from a response body. A success response can repeat
/// the message, so the limit is much larger than a message.
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// The longest wait time that a provider can ask for.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);

/// The most characters of a provider error text in a `SendError`.
const MAX_DETAIL_CHARS: usize = 200;

/// Build the HTTP client. It uses rustls with the `ring` crypto provider and
/// the certificate store of the system. It does not follow redirects.
pub(crate) fn client() -> Result<Client, String> {
    client_with_redirects(0)
}

/// Build the HTTP client, which follows at most `redirects` redirects (0:
/// none).
pub(crate) fn client_with_redirects(redirects: usize) -> Result<Client, String> {
    // rustls 0.23.48 marks `ring` deprecated. The project keeps `ring` (see
    // the open problems in PLAN.md of the engine).
    #[allow(deprecated)]
    let crypto = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(crypto)
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .with_platform_verifier()
        .map_err(|error| error.to_string())?
        .with_no_client_auth();
    Client::builder()
        .tls_backend_preconfigured(tls)
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(if redirects == 0 {
            reqwest::redirect::Policy::none()
        } else {
            reqwest::redirect::Policy::limited(redirects)
        })
        .user_agent(concat!("cronchk-providers/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| error.without_url().to_string())
}

/// A request that did not get a response: a network error or a timeout.
/// The text has no URL, because a URL can hold a token.
pub(crate) fn transport_error(error: reqwest::Error) -> SendError {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    SendError::retry(clean_detail(&text))
}

/// A provider response.
pub(crate) struct Reply {
    pub(crate) status: StatusCode,
    /// The wait time from the `Retry-After` header (seconds only).
    pub(crate) retry_after: Option<Duration>,
    /// The JSON body. A body that is not JSON gives `Value::Null`.
    pub(crate) json: Value,
}

/// Read the status, the `Retry-After` header and the JSON body.
pub(crate) async fn read_reply(mut response: Response) -> Result<Reply, SendError> {
    let status = response.status();
    let retry_after = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| parse_retry_after(text, SystemTime::now()));
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            // Do not read a cut body as a wrong answer: try again.
            return Err(SendError::retry(format!(
                "the response is larger than {MAX_BODY_BYTES} bytes ({})",
                status_text(status)
            )));
        }
        body.extend_from_slice(&chunk);
    }
    let json = serde_json::from_slice(&body).unwrap_or(Value::Null);
    Ok(Reply {
        status,
        retry_after,
        json,
    })
}

/// The wait time of a `Retry-After` value: whole seconds or an HTTP date.
fn parse_retry_after(text: &str, now: SystemTime) -> Option<Duration> {
    let text = text.trim();
    if let Ok(seconds) = text.parse::<u64>() {
        return Some(wait_seconds(seconds));
    }
    let at = httpdate::parse_http_date(text).ok()?;
    let wait = at.duration_since(now).unwrap_or(Duration::ZERO);
    Some(wait.min(MAX_RETRY_AFTER))
}

/// A wait time in seconds from a provider, at most `MAX_RETRY_AFTER`.
pub(crate) fn wait_seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds).min(MAX_RETRY_AFTER)
}

/// The error for a redirect. The client does not follow redirects, so a
/// redirect shows a wrong `api_url` (for example http in place of https).
pub(crate) fn redirect_error(status: StatusCode) -> SendError {
    SendError::Permanent(format!(
        "the API answered with a redirect ({}); check api_url",
        status_text(status)
    ))
}

/// A provider text for an error message: one line, no control characters,
/// at most `MAX_DETAIL_CHARS` characters.
pub(crate) fn clean_detail(text: &str) -> String {
    let one_line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cut_chars(one_line.trim(), MAX_DETAIL_CHARS)
}

/// Cut a text to at most `max` characters. A cut text ends with "…".
pub(crate) fn cut_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The HTTP status of a response, for error texts.
pub(crate) fn status_text(status: StatusCode) -> String {
    format!("HTTP {}", status.as_u16())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_client_starts() {
        assert!(client().is_ok());
    }

    #[test]
    fn a_detail_is_one_short_line() {
        assert_eq!(clean_detail(" bad\nchat\u{1b}[31m "), "bad chat [31m");
        let long = "x".repeat(500);
        assert_eq!(clean_detail(&long).chars().count(), MAX_DETAIL_CHARS);
    }

    #[test]
    fn retry_after_reads_seconds_and_dates() {
        let now = httpdate::parse_http_date("Wed, 09 Dec 2026 12:00:00 GMT").expect("date");
        assert_eq!(
            parse_retry_after(" 30 ", now),
            Some(Duration::from_secs(30))
        );
        assert_eq!(parse_retry_after("999999", now), Some(MAX_RETRY_AFTER));
        assert_eq!(
            parse_retry_after("Wed, 09 Dec 2026 12:01:30 GMT", now),
            Some(Duration::from_secs(90))
        );
        assert_eq!(
            parse_retry_after("Wed, 09 Dec 2026 11:00:00 GMT", now),
            Some(Duration::ZERO)
        );
        assert_eq!(parse_retry_after("soon", now), None);
    }

    #[test]
    fn cut_keeps_whole_characters() {
        assert_eq!(cut_chars("ação", 4), "ação");
        assert_eq!(cut_chars("ações", 4), "açõ…");
    }
}
