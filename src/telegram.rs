//! Telegram: a bot sends plain text messages through the Bot API.
//!
//! Settings: `bot_token` (from BotFather) and `api_url` (optional, for
//! tests). Receivers: chat IDs (such as `-1001234567890`) or public channel
//! names (such as `@ops_alerts`).

use std::fmt;

use async_trait::async_trait;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use toml::Table;
use url::Url;

use crate::http::{
    Reply, clean_detail, read_reply, redirect_error, status_text, transport_error, wait_seconds,
};
use crate::settings::{ConfigErrors, Reader};
use crate::{Message, Provider, ReceiverError, SendError};

/// The provider name.
pub const KIND: &str = "telegram";

/// The Bot API address.
pub const DEFAULT_API_URL: &str = "https://api.telegram.org";

/// The most UTF-16 code units in one message.
const MAX_TEXT_UNITS: usize = 4096;

/// The settings of the Telegram provider.
#[derive(Clone)]
pub struct TelegramConfig {
    bot_token: String,
    api_url: Url,
}

impl TelegramConfig {
    /// Read the `[providers.telegram]` table.
    pub fn from_table(table: &Table) -> Result<TelegramConfig, ConfigErrors> {
        let mut reader = Reader::new(KIND, table);
        let bot_token = reader.required_string("bot_token");
        if let Some(token) = &bot_token
            && !is_bot_token(token)
        {
            reader.error(
                "bot_token",
                "is not a Telegram bot token (digits, a colon, then letters, digits, - and _)",
            );
        }
        let api_url = reader.url("api_url", DEFAULT_API_URL);
        reader.finish()?;
        match (bot_token, api_url) {
            (Some(bot_token), Some(api_url)) => Ok(TelegramConfig { bot_token, api_url }),
            _ => Err(ConfigErrors::one(
                "providers.telegram: the settings are not complete".to_string(),
            )),
        }
    }
}

impl fmt::Debug for TelegramConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TelegramConfig")
            .field("bot_token", &"<hidden>")
            .field("api_url", &self.api_url.as_str())
            .finish()
    }
}

/// A bot token is `<bot id>:<secret>`. The check also keeps the token safe
/// to put in a URL path.
fn is_bot_token(token: &str) -> bool {
    let Some((id, secret)) = token.split_once(':') else {
        return false;
    };
    !id.is_empty()
        && id.len() <= 20
        && id.bytes().all(|b| b.is_ascii_digit())
        && !secret.is_empty()
        && secret.len() <= 100
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The Telegram provider.
#[derive(Debug)]
pub struct Telegram {
    config: TelegramConfig,
    client: Client,
}

impl Telegram {
    pub fn new(config: TelegramConfig, client: Client) -> Telegram {
        Telegram { config, client }
    }

    /// The URL of a Bot API method. It holds the token: never log it.
    fn method_url(&self, method: &str) -> String {
        format!(
            "{}/bot{}/{method}",
            self.config.api_url.as_str().trim_end_matches('/'),
            self.config.bot_token
        )
    }

    async fn call(&self, method: &str, body: Option<&Value>) -> Result<(), SendError> {
        let request = match body {
            Some(body) => self.client.post(self.method_url(method)).json(body),
            None => self.client.get(self.method_url(method)),
        };
        let response = request.send().await.map_err(transport_error)?;
        check_response(&read_reply(response).await?)
    }
}

/// Classify a Bot API response.
fn check_response(reply: &Reply) -> Result<(), SendError> {
    let (status, json) = (reply.status, &reply.json);
    let ok = json.get("ok").and_then(Value::as_bool) == Some(true);
    if status.is_success() && ok {
        return Ok(());
    }
    let description = json
        .get("description")
        .and_then(Value::as_str)
        .map(clean_detail)
        .unwrap_or_default();
    let detail = if description.is_empty() {
        status_text(status)
    } else {
        format!("{}: {description}", status_text(status))
    };
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        // A 429 gives the wait time in `parameters.retry_after`.
        let after = json
            .pointer("/parameters/retry_after")
            .and_then(Value::as_u64)
            .map(wait_seconds)
            .or(reply.retry_after);
        Err(SendError::Retry {
            reason: detail,
            after,
        })
    } else if status.is_redirection() {
        Err(redirect_error(status))
    } else if status == StatusCode::UNAUTHORIZED {
        Err(SendError::Permanent(format!(
            "the bot token is not valid ({detail})"
        )))
    } else if status == StatusCode::NOT_FOUND {
        Err(SendError::Permanent(format!(
            "the bot token or api_url is not valid ({detail})"
        )))
    } else if status.is_client_error() {
        Err(SendError::Permanent(detail))
    } else if status.is_success() && json.get("ok").is_some() {
        // A Bot API answer with `"ok": false`.
        Err(SendError::Permanent(detail))
    } else if status.is_success() {
        // A success status with no `ok` field: the server is not the Bot
        // API, so the setting is wrong.
        Err(SendError::Permanent(format!(
            "unexpected response ({detail}); check api_url"
        )))
    } else {
        Err(SendError::retry(format!("unexpected response ({detail})")))
    }
}

#[async_trait]
impl Provider for Telegram {
    fn kind(&self) -> &'static str {
        KIND
    }

    async fn check_settings(&self) -> Result<(), SendError> {
        self.call("getMe", None).await
    }

    fn check_receiver(&self, receiver: &str) -> Result<String, ReceiverError> {
        check_receiver(receiver)
    }

    async fn send(&self, receiver: &str, message: &Message) -> Result<(), SendError> {
        let chat_id = check_receiver(receiver)
            .map_err(|error| SendError::Permanent(format!("bad receiver: {error}")))?;
        // Plain text: no `parse_mode`, so `_`, `*`, `<` and `&` in job names
        // need no escape.
        let body = json!({
            "chat_id": chat_id,
            "text": cut_utf16(&message.plain_text(), MAX_TEXT_UNITS),
            "link_preview_options": {"is_disabled": true},
        });
        self.call("sendMessage", Some(&body)).await
    }
}

/// A chat ID (a whole number that is not 0, in the 64-bit range) or a public
/// channel name (`@` and 5 to 32 letters, digits and `_`, with a letter
/// first, no `_` at the end and no `__`). Names do not depend on case, so
/// the normal form of a name is lowercase.
pub fn check_receiver(receiver: &str) -> Result<String, ReceiverError> {
    let receiver = receiver.trim();
    if receiver.is_empty() {
        return Err(ReceiverError::Empty);
    }
    if let Some(name) = receiver.strip_prefix('@') {
        let valid = (5..=32).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_alphabetic())
            && !name.ends_with('_')
            && !name.contains("__")
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        return if valid {
            Ok(receiver.to_ascii_lowercase())
        } else {
            Err(ReceiverError::Format)
        };
    }
    // The normal form of a chat ID is the number with no leading zeros.
    let digits = receiver.strip_prefix('-').unwrap_or(receiver);
    match receiver.parse::<i64>() {
        Ok(id) if id != 0 && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
            Ok(id.to_string())
        }
        _ => Err(ReceiverError::Format),
    }
}

/// Cut a text to at most `max` UTF-16 code units (the Telegram limit). A cut
/// text ends with "…".
fn cut_utf16(text: &str, max: usize) -> String {
    if text.encode_utf16().count() <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut units = 0;
    for c in text.chars() {
        // Keep 1 unit for "…".
        if units + c.len_utf16() > max.saturating_sub(1) {
            break;
        }
        units += c.len_utf16();
        out.push(c);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receivers() {
        assert_eq!(
            check_receiver(" -1001234567890 "),
            Ok("-1001234567890".into())
        );
        assert_eq!(check_receiver("123456"), Ok("123456".into()));
        assert_eq!(
            check_receiver("-001001234567890"),
            Ok("-1001234567890".into())
        );
        assert_eq!(check_receiver("@ops_alerts"), Ok("@ops_alerts".into()));
        assert_eq!(check_receiver("@Ops_Alerts"), Ok("@ops_alerts".into()));
        assert_eq!(check_receiver(""), Err(ReceiverError::Empty));
        assert_eq!(check_receiver("  "), Err(ReceiverError::Empty));
        for bad in [
            "@ops_alerts_",
            "@ops__alerts",
            "0",
            "-0",
            "99999999999999999999",
            "+123",
            "@abc",
            "@_ops_alerts",
            "@ops-alerts",
            "-",
            "12a",
            "ops",
            "@",
            "1 2",
        ] {
            assert_eq!(check_receiver(bad), Err(ReceiverError::Format), "{bad}");
        }
    }

    #[test]
    fn bot_tokens() {
        assert!(is_bot_token("123456:ABC-def_123"));
        for bad in [
            "", "123456", ":abc", "abc:def", "123:", "123:a/b", "123:a b", "123:a?b",
        ] {
            assert!(!is_bot_token(bad), "{bad}");
        }
    }

    #[test]
    fn cut_counts_utf16_units() {
        assert_eq!(cut_utf16("abc", 3), "abc");
        assert_eq!(cut_utf16("abcd", 3), "ab…");
        // An emoji is 2 UTF-16 units: it does not fit in the 2 units left.
        assert_eq!(cut_utf16("a😀bc", 3), "a…");
    }

    #[test]
    fn debug_hides_the_token() {
        let mut table = Table::new();
        table.insert("bot_token".into(), "123:secretvalue".into());
        let config = TelegramConfig::from_table(&table).expect("config");
        assert!(!format!("{config:?}").contains("secretvalue"));
    }
}
