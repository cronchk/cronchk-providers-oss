//! Email: plain text messages through an SMTP server.
//!
//! Settings: `smtp_host`, `smtp_port` (optional), `tls` (`starttls`, `tls`
//! or `none`; default `starttls`), `username` and `password` (optional, both
//! or none) and `from` (such as `cronchk <cronchk@example.com>`).
//! Receivers: email addresses.

use std::fmt;
use std::str::FromStr;

use async_trait::async_trait;
use lettre::message::header::ContentType;
use lettre::message::{Mailbox, Message as Mail};
use lettre::transport::smtp::Error as SmtpError;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{Address, AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use toml::Table;

use std::time::Duration;

use rustls::CertificateError;

use crate::http::{REQUEST_TIMEOUT, clean_detail};
use crate::settings::{ConfigErrors, Reader, is_loopback_host};
use crate::{Message, Provider, ReceiverError, SendError};

/// The provider name.
pub const KIND: &str = "email";

/// The longest time of one SMTP dialog (connect, TLS, log-in and message).
/// A server can wait on purpose before its greeting, and each step has
/// `REQUEST_TIMEOUT` too.
pub const SMTP_TIMEOUT: Duration = Duration::from_secs(60);

/// Enhanced status codes of 5xx answers that go away later.
const TEMPORARY_STATUS_CODES: &[&str] = &["5.2.2", "5.4.5"];

/// Words in a 5xx answer that show a limit that goes away later (a quota or
/// a rate limit). Some large providers give these with a 5xx code.
const TEMPORARY_ANSWER_WORDS: &[&str] = &[
    "rate limit",
    "ratelimit",
    "too many",
    "quota",
    "sending limit",
    "try again later",
    "temporarily",
];

/// The most bytes in an email address.
const MAX_ADDRESS_BYTES: usize = 254;

/// The TLS mode of the SMTP connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsMode {
    /// Plain connection, then STARTTLS. TLS is required. Default port 587.
    StartTls,
    /// TLS from the start. Default port 465.
    Tls,
    /// No TLS. Default port 25. With a password, only for a loopback host.
    None,
}

impl TlsMode {
    fn default_port(self) -> u16 {
        match self {
            TlsMode::StartTls => 587,
            TlsMode::Tls => 465,
            TlsMode::None => 25,
        }
    }
}

/// The settings of the email provider.
#[derive(Clone)]
pub struct EmailConfig {
    host: String,
    port: u16,
    tls: TlsMode,
    credentials: Option<(String, String)>,
    from: Mailbox,
}

impl EmailConfig {
    /// Read the `[providers.email]` table.
    pub fn from_table(table: &Table) -> Result<EmailConfig, ConfigErrors> {
        let mut reader = Reader::new(KIND, table);
        let host_text = reader.required_string("smtp_host");
        let parsed_host = host_text.as_deref().and_then(parse_smtp_host);
        if host_text.is_some() && parsed_host.is_none() {
            reader.error("smtp_host", "must be a host name or an IP address");
        }
        let port = reader.optional_port("smtp_port");
        let tls = reader
            .choice("tls", &["starttls", "tls", "none"], "starttls")
            .map(|mode| match mode {
                "tls" => TlsMode::Tls,
                "none" => TlsMode::None,
                _ => TlsMode::StartTls,
            });
        let username = reader.optional_string("username");
        // The password is read as written: spaces at the ends are kept.
        let password = reader.optional_secret("password");
        let credentials = match (username, password) {
            (Some(username), Some(password)) => Some((username, password)),
            (None, None) => None,
            (Some(_), None) => {
                reader.error(
                    "password",
                    "is not set (set username and password, or neither)",
                );
                None
            }
            (None, Some(_)) => {
                reader.error(
                    "username",
                    "is not set (set username and password, or neither)",
                );
                None
            }
        };
        if tls == Some(TlsMode::None)
            && credentials.is_some()
            && parsed_host.as_ref().is_some_and(|(_, loopback)| !loopback)
        {
            reader.error(
                "tls",
                "\"none\" sends the password in clear text: use it with a password only for localhost",
            );
        }
        let from = reader.required_string("from");
        let from_mailbox = from.as_deref().and_then(sender_mailbox);
        if from.is_some() && from_mailbox.is_none() {
            reader.error(
                "from",
                "must be an email address with ASCII characters before @, with an optional name \
                 (such as cronchk <cronchk@example.com>)",
            );
        }
        reader.finish()?;
        match (parsed_host, tls, from_mailbox) {
            (Some((host, _)), Some(tls), Some(from)) => Ok(EmailConfig {
                host,
                port: port.unwrap_or_else(|| tls.default_port()),
                tls,
                credentials,
                from,
            }),
            _ => Err(ConfigErrors::one(
                "providers.email: the settings are not complete".to_string(),
            )),
        }
    }
}

impl fmt::Debug for EmailConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmailConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field(
                "username",
                &self.credentials.as_ref().map(|(username, _)| username),
            )
            .field("password", &self.credentials.as_ref().map(|_| "<hidden>"))
            .field("from", &self.from.to_string())
            .finish()
    }
}

/// The email provider.
pub struct Email {
    config: EmailConfig,
    transport: AsyncSmtpTransport<Tokio1Executor>,
}

impl Email {
    /// Make the SMTP transport. It opens a connection for each message.
    pub fn new(config: EmailConfig) -> Result<Email, String> {
        let builder = match config.tls {
            TlsMode::StartTls => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&config.host)
                .map_err(|error| error.to_string())?,
            TlsMode::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&config.host)
                .map_err(|error| error.to_string())?,
            TlsMode::None => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&config.host),
        };
        let mut builder = builder.port(config.port).timeout(Some(REQUEST_TIMEOUT));
        if let Some((username, password)) = &config.credentials {
            builder = builder.credentials(Credentials::new(username.clone(), password.clone()));
        }
        Ok(Email {
            transport: builder.build(),
            config,
        })
    }
}

impl fmt::Debug for Email {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Email")
            .field("config", &self.config)
            .finish()
    }
}

/// The texts of lettre client errors that can go away. lettre gives these
/// errors no kind of their own.
const TEMPORARY_CLIENT_ERRORS: &[&str] = &["Connection is closed"];

/// Classify an SMTP error.
///
/// - Permanent: a 5xx answer (such as a bad password or an unknown
///   receiver), a TLS error (such as a bad certificate, or a server that
///   does not speak TLS) and a client error that shows a setting problem
///   (such as no STARTTLS on the server).
/// - Temporary: a 4xx answer, a timeout, a network error and a closed
///   connection.
fn smtp_error(error: &SmtpError) -> SendError {
    let text = error.to_string();
    let detail = clean_detail(&text);
    let permanent = if let Some(tls_error) = find_rustls_error(error) {
        !tls_error_can_go_away(tls_error)
    } else if error.is_permanent() {
        !answer_can_go_away(&text)
    } else if error.is_client() {
        !TEMPORARY_CLIENT_ERRORS
            .iter()
            .any(|known| text.contains(known))
    } else {
        error.is_tls()
    };
    if permanent {
        SendError::Permanent(detail)
    } else {
        SendError::retry(detail)
    }
}

/// True for a 5xx answer that can go away: a full mailbox (5.2.2), system
/// congestion or a sending quota (5.4.5), or a text about a quota or a rate
/// limit. Only the enhanced status code at the start of the server text
/// counts: Microsoft 365, for example, gives 5.4.1 for an unknown address.
fn answer_can_go_away(text: &str) -> bool {
    let text = text.to_lowercase();
    let server_text = text
        .split_once("): ")
        .map_or(text.as_str(), |(_, rest)| rest);
    let status = server_text.split_whitespace().next().unwrap_or("");
    TEMPORARY_STATUS_CODES.contains(&status)
        || TEMPORARY_ANSWER_WORDS
            .iter()
            .any(|word| server_text.contains(word))
}

/// The sender mailbox: the same address rules as a receiver (ASCII before
/// `@`, the domain in its ASCII form), with an optional name.
fn sender_mailbox(text: &str) -> Option<Mailbox> {
    let mailbox = Mailbox::from_str(text).ok()?;
    let address = check_receiver(mailbox.email.as_ref()).ok()?;
    Some(Mailbox::new(
        mailbox.name,
        Address::from_str(&address).ok()?,
    ))
}

/// True for a TLS error that can go away: a certificate that expired (and
/// is soon renewed), that is not valid yet, or whose revocation status is
/// not known. A wrong name, an unknown issuer, another verifier error and a
/// server that does not speak TLS are setting problems.
fn tls_error_can_go_away(error: &rustls::Error) -> bool {
    matches!(
        error,
        rustls::Error::InvalidCertificate(
            CertificateError::Expired
                | CertificateError::ExpiredContext { .. }
                | CertificateError::NotValidYet
                | CertificateError::NotValidYetContext { .. }
                | CertificateError::UnknownRevocationStatus
                | CertificateError::ExpiredRevocationList
                | CertificateError::ExpiredRevocationListContext { .. }
        )
    )
}

/// The rustls error (a failed TLS handshake) in the source chain, if any.
/// lettre gives a failed handshake the kind "connection", inside an
/// `io::Error`. `io::Error::source` skips its inner error, so read it with
/// `get_ref`.
fn find_rustls_error<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a rustls::Error> {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(found) = error.downcast_ref::<rustls::Error>() {
            return Some(found);
        }
        if let Some(found) = error
            .downcast_ref::<std::io::Error>()
            .and_then(|io_error| io_error.get_ref())
            .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        {
            return Some(found);
        }
        current = error.source();
    }
    None
}

/// Run an SMTP step with a time limit for the whole step. lettre's own
/// timeout applies to each read and write only.
///
/// A time limit that ends after the server got the message gives a Retry,
/// so the receiver can get the email two times. This is accepted: a message
/// two times is better than a lost alert.
async fn with_time_limit<T>(
    step: impl Future<Output = Result<T, SmtpError>>,
) -> Result<T, SendError> {
    match tokio::time::timeout(SMTP_TIMEOUT, step).await {
        Ok(result) => result.map_err(|error| smtp_error(&error)),
        Err(_) => Err(SendError::retry(format!(
            "the SMTP server did not complete in {} seconds",
            SMTP_TIMEOUT.as_secs()
        ))),
    }
}

/// The host to connect to and whether it is a loopback host. A bare IPv6
/// address and one in brackets are both accepted; lettre gets it with no
/// brackets.
fn parse_smtp_host(text: &str) -> Option<(String, bool)> {
    let bare = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(text);
    if let Ok(address) = bare.parse::<std::net::IpAddr>() {
        return Some((address.to_string(), address.is_loopback()));
    }
    let host = url::Host::parse(text).ok()?;
    let loopback = is_loopback_host(&host);
    let name = match host {
        url::Host::Domain(name) => name,
        url::Host::Ipv4(address) => address.to_string(),
        url::Host::Ipv6(address) => address.to_string(),
    };
    Some((name, loopback))
}

/// A subject line: no control characters.
fn subject(title: &str) -> String {
    title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

#[async_trait]
impl Provider for Email {
    fn kind(&self) -> &'static str {
        KIND
    }

    /// Open a connection, start TLS and log in.
    async fn check_settings(&self) -> Result<(), SendError> {
        match with_time_limit(self.transport.test_connection()).await? {
            true => Ok(()),
            false => Err(SendError::retry("the SMTP server did not answer")),
        }
    }

    fn check_receiver(&self, receiver: &str) -> Result<String, ReceiverError> {
        check_receiver(receiver)
    }

    async fn send(&self, receiver: &str, message: &Message) -> Result<(), SendError> {
        let address = check_receiver(receiver)
            .map_err(|error| SendError::Permanent(format!("bad receiver: {error}")))?;
        let to = Address::from_str(&address)
            .map_err(|error| SendError::Permanent(format!("bad receiver: {error}")))?;
        let mut body = message.text.clone();
        if let Some(link) = &message.link {
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(link);
        }
        let email = Mail::builder()
            .from(self.config.from.clone())
            .to(Mailbox::new(None, to))
            .subject(subject(&message.title))
            .message_id(None)
            .header(ContentType::TEXT_PLAIN)
            .body(body)
            .map_err(|error| SendError::Permanent(clean_detail(&error.to_string())))?;
        with_time_limit(self.transport.send(email))
            .await
            .map(|_| ())
    }
}

/// An email address with no name, with ASCII characters before `@`. The
/// normal form has the domain in its ASCII form, in lowercase. The part
/// before `@` keeps its case.
pub fn check_receiver(receiver: &str) -> Result<String, ReceiverError> {
    let receiver = receiver.trim();
    if receiver.is_empty() {
        return Err(ReceiverError::Empty);
    }
    let Ok(parsed) = Address::from_str(receiver) else {
        return Err(ReceiverError::Format);
    };
    // Most servers do not accept other characters before `@` (no SMTPUTF8).
    if !parsed.user().is_ascii() {
        return Err(ReceiverError::Format);
    }
    // The ASCII form of the domain, in lowercase: `bücher.de` and
    // `xn--bcher-kva.de` give the same normal form. An IP address is refused.
    let Ok(url::Host::Domain(domain)) = url::Host::parse(parsed.domain()) else {
        return Err(ReceiverError::Format);
    };
    // A server can treat the part before `@` as case-sensitive, so keep it.
    let address = format!("{}@{domain}", parsed.user());
    if address.len() <= MAX_ADDRESS_BYTES && domain.contains('.') {
        Ok(address)
    } else {
        Err(ReceiverError::Format)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(pairs: &[(&str, toml::Value)]) -> Table {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect()
    }

    fn errors(pairs: &[(&str, toml::Value)]) -> Vec<String> {
        EmailConfig::from_table(&table(pairs))
            .expect_err("bad settings")
            .lines()
            .to_vec()
    }

    #[test]
    fn receivers() {
        assert_eq!(
            check_receiver(" Ops@Example.COM "),
            Ok("Ops@example.com".into())
        );
        assert_eq!(
            check_receiver("ops@Bücher.de"),
            Ok("ops@xn--bcher-kva.de".into())
        );
        assert_eq!(
            check_receiver("ops@[127.0.0.1]"),
            Err(ReceiverError::Format)
        );
        assert_eq!(
            check_receiver("joão@example.com"),
            Err(ReceiverError::Format)
        );
        let long = format!("{}@example.com", "a".repeat(250));
        assert_eq!(check_receiver(&long), Err(ReceiverError::Format));
        assert_eq!(check_receiver(""), Err(ReceiverError::Empty));
        for bad in [
            "ops",
            "ops@",
            "@example.com",
            "ops@example",
            "Ops <ops@example.com>",
            "a b@example.com",
        ] {
            assert_eq!(check_receiver(bad), Err(ReceiverError::Format), "{bad}");
        }
    }

    #[test]
    fn the_port_comes_from_the_tls_mode() {
        let base = [
            ("smtp_host", "smtp.example.com".into()),
            ("from", "cronchk <cronchk@example.com>".into()),
        ];
        let config = EmailConfig::from_table(&table(&base)).expect("config");
        assert_eq!((config.tls, config.port), (TlsMode::StartTls, 587));
        let mut tls = base.to_vec();
        tls.push(("tls", "tls".into()));
        let config = EmailConfig::from_table(&table(&tls)).expect("config");
        assert_eq!((config.tls, config.port), (TlsMode::Tls, 465));
        // A port from an `_env` setting is a string.
        let mut port = base.to_vec();
        port.push(("smtp_port", "2525".into()));
        assert_eq!(
            EmailConfig::from_table(&table(&port)).expect("config").port,
            2525
        );
    }

    #[test]
    fn setting_errors() {
        assert_eq!(
            errors(&[
                ("smtp_host", "smtp example".into()),
                ("smtp_port", 70000.into()),
                ("tls", "ssl".into()),
                ("username", "cronchk".into()),
                ("from", "not an address".into()),
            ]),
            [
                "providers.email.smtp_host: must be a host name or an IP address",
                "providers.email.smtp_port: must be a port number from 1 to 65535",
                "providers.email.tls: must be one of \"starttls\", \"tls\", \"none\"",
                "providers.email.password: is not set (set username and password, or neither)",
                "providers.email.from: must be an email address with ASCII characters before @, with an optional name (such as cronchk <cronchk@example.com>)",
            ]
        );
    }

    #[test]
    fn no_tls_with_a_password_is_only_for_localhost() {
        let settings = |host: &str| {
            vec![
                ("smtp_host", toml::Value::from(host)),
                ("tls", "none".into()),
                ("username", "cronchk".into()),
                ("password", "secret".into()),
                ("from", "cronchk@example.com".into()),
            ]
        };
        assert!(EmailConfig::from_table(&table(&settings("127.0.0.1"))).is_ok());
        assert!(EmailConfig::from_table(&table(&settings("localhost"))).is_ok());
        let lines = errors(&settings("smtp.example.com"));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("providers.email.tls: \"none\" sends the password"));
        // With no password, no TLS is allowed (a relay on the local network).
        let relay = [
            ("smtp_host", "relay.internal".into()),
            ("tls", "none".into()),
            ("from", "cronchk@example.com".into()),
        ];
        assert!(EmailConfig::from_table(&table(&relay)).is_ok());
    }

    #[test]
    fn debug_hides_the_password() {
        let config = EmailConfig::from_table(&table(&[
            ("smtp_host", "smtp.example.com".into()),
            ("username", "cronchk".into()),
            ("password", "secretvalue".into()),
            ("from", "cronchk@example.com".into()),
        ]))
        .expect("config");
        let text = format!("{:?}", Email::new(config).expect("email"));
        assert!(!text.contains("secretvalue"), "{text}");
    }

    #[test]
    fn answers_that_can_go_away() {
        for text in [
            "permanent error (550): 5.4.5 Daily user sending limit exceeded.",
            "permanent error (552): 5.2.2 The mailbox is full",
            "permanent error (554): 5.7.0 Too many messages, try again later",
            "permanent error (550): Rate limit reached",
        ] {
            assert!(answer_can_go_away(text), "{text}");
        }
        for text in [
            "permanent error (550): 5.1.1 The email account does not exist",
            "permanent error (550): 5.4.1 Recipient address rejected: Access denied",
            "permanent error (550): 5.7.1 Client host 192.5.4.10 blocked",
            "permanent error (535): 5.7.8 Username and Password not accepted",
        ] {
            assert!(!answer_can_go_away(text), "{text}");
        }
    }

    #[test]
    fn tls_errors_that_can_go_away() {
        let certificate = |error| rustls::Error::InvalidCertificate(error);
        assert!(tls_error_can_go_away(&certificate(
            CertificateError::Expired
        )));
        assert!(tls_error_can_go_away(&certificate(
            CertificateError::NotValidYet
        )));
        assert!(!tls_error_can_go_away(&certificate(
            CertificateError::NotValidForName
        )));
        assert!(!tls_error_can_go_away(&certificate(
            CertificateError::UnknownIssuer
        )));
        assert!(!tls_error_can_go_away(&certificate(
            CertificateError::Other(rustls::OtherError(std::sync::Arc::new(std::fmt::Error)))
        )));
        assert!(!tls_error_can_go_away(&rustls::Error::InvalidMessage(
            rustls::InvalidMessage::InvalidContentType
        )));
    }

    #[test]
    fn the_password_keeps_its_spaces() {
        let config = EmailConfig::from_table(&table(&[
            ("smtp_host", "smtp.example.com".into()),
            ("username", "cronchk".into()),
            ("password", " s3cret ".into()),
            ("from", "cronchk@example.com".into()),
        ]))
        .expect("config");
        assert_eq!(
            config.credentials.map(|(_, password)| password).as_deref(),
            Some(" s3cret ")
        );
    }

    #[test]
    fn the_sender_follows_the_receiver_rules() {
        let mailbox = sender_mailbox("cronchk <Alerts@Bücher.de>").expect("sender");
        assert_eq!(mailbox.to_string(), "cronchk <Alerts@xn--bcher-kva.de>");
        assert!(sender_mailbox("João <joão@example.com>").is_none());
        assert!(sender_mailbox("not an address").is_none());
    }

    #[test]
    fn smtp_hosts() {
        assert_eq!(parse_smtp_host("::1"), Some(("::1".into(), true)));
        assert_eq!(parse_smtp_host("[::1]"), Some(("::1".into(), true)));
        assert_eq!(
            parse_smtp_host("2001:db8::25"),
            Some(("2001:db8::25".into(), false))
        );
        assert_eq!(
            parse_smtp_host("127.0.0.1"),
            Some(("127.0.0.1".into(), true))
        );
        assert_eq!(
            parse_smtp_host("LocalHost"),
            Some(("localhost".into(), true))
        );
        assert_eq!(
            parse_smtp_host("SMTP.Example.com"),
            Some(("smtp.example.com".into(), false))
        );
        assert_eq!(parse_smtp_host("smtp example"), None);
    }

    #[test]
    fn a_subject_has_no_line_breaks() {
        assert_eq!(subject(" Late:\r\nbackup\t1 "), "Late:  backup 1");
    }
}
