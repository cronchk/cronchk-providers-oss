# cronchk-providers

The notification providers of [cronchk](https://cronchk.com), an open-source, self-hosted heartbeat monitor for scheduled jobs.

The cronchk engine sends alerts only through the `Provider` interface of this crate. Each install configures its own providers in the `[providers.*]` tables of `cronchk.toml`.

## Providers

| Provider | Settings | Receivers |
| --- | --- | --- |
| `telegram` | `bot_token`: the token of a bot from BotFather. | Chat IDs (such as `-1001234567890`) or public channel names (such as `@ops_alerts`). |
| `email` | `smtp_host`; `smtp_port` (optional); `tls`: `starttls` (default, port 587), `tls` (port 465) or `none` (port 25); `username` and `password` (optional, both or neither); `from`, such as `cronchk <cronchk@example.com>`. | Email addresses. The normal form has the domain in lowercase; the part before `@` keeps its case. |

Each HTTP provider also has an optional `api_url` setting. Tests use it to point the provider at a local server. It must be an `https` URL. `http` is accepted only for `localhost` and loopback addresses, because the requests carry tokens.

Telegram and email messages are plain text. An email has the title as its subject.

Each email has a Message-ID. An SMTP dialog has at most 60 seconds. When the time ends after the server got the message, the next try can send the email two times: a message two times is better than a lost alert. A receiver must have ASCII characters before `@`, because most servers do not accept other characters there. The password from the file is read as written; a password from an environment variable loses the spaces at its ends.

`tls = "none"` sends the password in clear text, so the email provider accepts it with a password only for `localhost`. With no password, `none` is accepted for any host (for a relay on the local network).

```toml
[providers.telegram]
bot_token_env = "CRONCHK_TELEGRAM_TOKEN"

[providers.email]
smtp_host = "smtp.example.com"
smtp_port = 587
username = "cronchk"
password_env = "CRONCHK_SMTP_PASSWORD"
from = "cronchk <cronchk@example.com>"
```

The engine reads a setting that ends in `_env` from the environment variable that it names. A value from the environment is always a string, so `smtp_port` also accepts a string. A string setting also accepts a whole number, for IDs written as numbers.

## Interface

- `kind()` gives the provider name.
- `check_settings()` tests the credentials with the provider (online).
- `check_receiver()` tests the format of one receiver (offline) and gives its normal form. Store the normal form.
- `send()` sends one `Message` to one receiver.

A `SendError` is `Retry` (a network error, a timeout, HTTP 429 or 5xx) or `Permanent` (a bad receiver, bad credentials, another 4xx, a redirect, or a success response that is not from the provider API). A `Retry` after HTTP 429 gives the wait time of the provider (`retry_after()`, at most 1 hour). Error texts never contain a token.

`Catalog::from_tables` builds the configured providers from the `[providers.*]` tables. It reports all the setting errors together.

The HTTP client uses rustls with the `ring` crypto provider and the certificate store of the system. It does not follow redirects. A request has at most 15 seconds.

## Development

You need the Rust toolchain from `rust-toolchain.toml`, cargo-nextest and Docker Compose.

| Command | Action |
| --- | --- |
| `make check` | Run the format check, clippy, the dependency check and the tests. |
| `make fmt` | Format the code. |
| `make test` | Start Mailpit if necessary, then run the tests. |
| `make deps-check` | Fail if a crate brings in `aws-lc-rs`. The catalog uses `ring` only. |
| `make mail-up`, `make mail-down` | Start or stop Mailpit (SMTP 1026, web and API 8026). It accepts any user name and password. The email tests send to it and read the messages from its API. |

## License

MIT. See `LICENSE`.
