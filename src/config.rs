use anyhow::{Context, Result, ensure};

pub const MODEL: &str = "claude-haiku-5-5";
pub const EFFORT: &str = "medium";
pub const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
pub const ANTHROPIC_VERSION: &str = "2026-10-21";

// Deliberately not Debug: credentials must never appear in diagnostic output.
pub struct Config {
    pub discord_token: String,
    pub anthropic_key: String,
    pub owners: Vec<u64>,
    pub database_url: String,
    pub test_guild: Option<u64>,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        dotenvy::dotenv().ok();
        let secret = |name: &str| -> Result<String> {
            let value = std::env::var(name).with_context(|| format!("Set {name} in .env"))?;
            ensure!(
                !value.trim().is_empty() && !value.starts_with("replace-"),
                "Set a valid {name}"
            );
            Ok(value)
        };
        Ok(Self {
            discord_token: secret("DISCORD_TOKEN")?,
            anthropic_key: secret("ANTHROPIC_API_KEY")?,
            owners: crate::security::parse_owners(&secret("OWNER_IDS")?)?,
            database_url: optional("DATABASE_URL")
                .unwrap_or_else(|| "sqlite://data/botai.db".into()),
            test_guild: test_guild(optional("TEST_GUILD_ID"))?,
        })
    }
}

/// An optional setting; left empty in `.env`, it counts as unset.
fn optional(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn test_guild(value: Option<String>) -> Result<Option<u64>> {
    value
        .map(|value| {
            value.parse().ok().filter(|id| *id > 0).with_context(|| {
                format!("TEST_GUILD_ID must be a Discord server ID, not {value:?}")
            })
        })
        .transpose()
}

pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut output = text.to_owned();
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        output = output.replace(secret, "[REDACTED]");
    }
    output = redact_webhooks(&output);
    // Replace only credential bytes, preserving surrounding JSON and Markdown.
    let mut cursor = 0;
    while let Some(offset) = output[cursor..].find("sk-") {
        let start = cursor + offset;
        if start > 0
            && (output.as_bytes()[start - 1].is_ascii_alphanumeric()
                || output.as_bytes()[start - 1] == b'_')
        {
            cursor = start + 3;
            continue;
        }
        let end = start
            + output[start..]
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                .count();
        if end - start >= 32 {
            output.replace_range(start..end, "[REDACTED]");
            cursor = start + "[REDACTED]".len();
        } else {
            cursor = end;
        }
    }
    // Also prevent accidentally teaching/storing common credential formats.
    // Check every run of token characters, so a token inside backticks, JSON,
    // `NAME=token` or brackets is found and only the token itself is replaced.
    let is_token_char = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_');
    let mut redacted = String::with_capacity(output.len());
    let mut rest = output.as_str();
    while let Some(start) = rest.bytes().position(is_token_char) {
        let end = start
            + rest[start..]
                .bytes()
                .take_while(|&c| is_token_char(c))
                .count();
        // Dots at either end (such as a sentence's full stop) stay outside the token.
        let run = &rest[start..end];
        let candidate = run.trim_matches('.');
        let lead = start + (run.len() - run.trim_start_matches('.').len());
        let parts: Vec<_> = candidate.split('.').collect();
        let discord_token = parts.len() == 3
            && parts[0].len() >= 20
            && parts[1].len() == 6
            && parts[2].len() >= 20
            && parts.iter().all(|part| {
                part.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            });
        redacted.push_str(&rest[..lead]);
        redacted.push_str(if discord_token {
            "[REDACTED]"
        } else {
            candidate
        });
        redacted.push_str(&rest[lead + candidate.len()..end]);
        rest = &rest[end..];
    }
    redacted.push_str(rest);
    redacted
}

/// Redact string values without damaging the structure or escaping of JSON journals.
pub fn redact_value(value: serde_json::Value, secrets: &[String]) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(text) => Value::String(redact(&text, secrets)),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|v| redact_value(v, secrets))
                .collect(),
        ),
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .map(|(key, v)| (key, redact_value(v, secrets)))
                .collect(),
        ),
        other => other,
    }
}

pub(crate) fn redact_webhooks(input: &str) -> String {
    let mut output = input.to_owned();
    for domain in [
        "discord.com",
        "discordapp.com",
        "canary.discord.com",
        "ptb.discord.com",
    ] {
        for version in ["/api/webhooks/", "/api/v10/webhooks/", "/api/v9/webhooks/"] {
            let marker = format!("{domain}{version}");
            let mut cursor = 0;
            while let Some(relative) = output[cursor..].find(&marker) {
                let start = cursor + relative;
                let path_start = start + marker.len();
                let length = output[path_start..]
                    .find(|c: char| {
                        c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '>' | ')' | ']')
                    })
                    .unwrap_or(output.len() - path_start);
                let end = path_start + length;
                let mut parts = output[path_start..end].split('/');
                let id = parts.next().unwrap_or_default();
                let token = parts.next().unwrap_or_default();
                if id.parse::<u64>().is_ok() && token.len() >= 16 {
                    let replacement = format!("{id}/[REDACTED]");
                    let after = path_start + replacement.len();
                    output.replace_range(path_start..end, &replacement);
                    cursor = after;
                } else {
                    cursor = path_start;
                }
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_guild_id_is_optional_and_errors_name_the_variable() {
        assert_eq!(test_guild(None).unwrap(), None);
        assert_eq!(
            test_guild(Some("123456789012345678".into())).unwrap(),
            Some(123456789012345678)
        );
        for bad in ["abc", "0", "-5"] {
            let error = test_guild(Some(bad.into())).unwrap_err().to_string();
            assert!(error.contains("TEST_GUILD_ID"), "{error}");
        }
    }
    #[test]
    fn discord_tokens_are_redacted_without_their_surrounding_punctuation() {
        let token = format!("{}.{}.{}", "A".repeat(24), "B".repeat(6), "C".repeat(27));
        assert_eq!(
            redact(&format!("token: \"{token}\", next"), &[]),
            "token: \"[REDACTED]\", next"
        );
        assert_eq!(redact(&format!("({token})"), &[]), "([REDACTED])");
        assert_eq!(redact(&format!("{token}\nok"), &[]), "[REDACTED]\nok");
        assert_eq!(redact("not.a.token", &[]), "not.a.token");
    }
    #[test]
    fn discord_tokens_inside_code_json_assignments_and_brackets_are_redacted() {
        let token = format!("{}.{}.{}", "A".repeat(24), "B".repeat(6), "C".repeat(27));
        for (text, expected) in [
            (format!("`{token}`"), "`[REDACTED]`"),
            (
                format!("{{\"token\":\"{token}\"}}"),
                "{\"token\":\"[REDACTED]\"}",
            ),
            (format!("DISCORD_TOKEN={token}"), "DISCORD_TOKEN=[REDACTED]"),
            (format!("<{token}>"), "<[REDACTED]>"),
            (format!("[{token}]"), "[[REDACTED]]"),
            (format!("my token is {token}."), "my token is [REDACTED]."),
        ] {
            assert_eq!(redact(&text, &[]), expected);
        }
    }
    #[test]
    fn ordinary_dotted_text_is_not_redacted() {
        let text = "v1.2.3 see https://docs.example.com/a.b.c, config.example.toml, \
                    id 123456789012345678, `x=a.b.c` [readme.md] <1.0.0>";
        assert_eq!(redact(text, &[]), text);
    }
    #[test]
    fn webhook_credentials_are_redacted_in_prose_markdown_and_json() {
        for domain in [
            "discord.com",
            "discordapp.com",
            "canary.discord.com",
            "ptb.discord.com",
        ] {
            for version in ["/api/webhooks/", "/api/v10/webhooks/", "/api/v9/webhooks/"] {
                let url = format!("https://{domain}{version}500/webhook-secret-1234567890");
                let text = format!("[hook]({url}) JSON {{\"url\":\"{url}\"}} and `{url}`");
                let cleaned = redact(&text, &[]);
                assert!(!cleaned.contains("webhook-secret"), "{cleaned}");
                assert_eq!(cleaned.matches("[REDACTED]").count(), 3);
                assert!(cleaned.contains("500/"));
            }
        }
    }
    #[test]
    fn secrets_are_removed_without_destroying_markdown() {
        assert_eq!(
            redact("hello\n```\nprivate-key\n```", &["private-key".into()]),
            "hello\n```\n[REDACTED]\n```"
        );
        assert!(
            !redact("key sk-ant-api03-000000000000000000000000000000000000", &[])
                .contains("sk-ant-api03-")
        );
        assert_eq!(
            redact("word.contains(\"sk-ant-api03-\")", &[]),
            "word.contains(\"sk-ant-api03-\")"
        );
        let value = serde_json::json!({"title":"Key example","description":"Key: sk-ant-api03-000000000000000000000000000000000000","footer":{"text":"Retain this"}});
        let clean = redact(&value.to_string(), &[]);
        let parsed: serde_json::Value = serde_json::from_str(&clean).unwrap();
        assert_eq!(parsed["description"], "Key: [REDACTED]");
        assert_eq!(parsed["footer"]["text"], "Retain this");
    }
}
