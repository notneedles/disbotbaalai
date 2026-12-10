use reqwest::Method;
use serde_json::{Value, json};
use std::fmt;

/// An explicit Discord rejection, distinct from an uncertain transport failure.
#[derive(Clone, Debug)]
pub struct DiscordHttpError {
    pub status: u16,
    pub code: Option<u64>,
    pub method: Method,
    pub route: String,
    reason: String,
    details: Vec<String>,
}
impl DiscordHttpError {
    pub(crate) fn new(
        status: u16,
        method: Method,
        path: &str,
        data: &Value,
        secrets: &[String],
    ) -> Self {
        let clean = |text: &str| {
            crate::config::redact(text, secrets)
                .chars()
                .take(300)
                .collect::<String>()
        };
        let mut segments = path
            .split('?')
            .next()
            .unwrap_or(path)
            .split('/')
            .map(str::to_owned)
            .collect::<Vec<_>>();
        for kind in ["webhooks", "interactions"] {
            if let Some(index) = segments.iter().position(|part| part == kind)
                && segments.len() > index + 2
            {
                segments[index + 2] = "[REDACTED]".into();
            }
        }
        let mut details = Vec::new();
        form_errors(&data["errors"], "", 0, &mut details);
        Self {
            status,
            code: data["code"].as_u64(),
            method,
            route: segments.join("/"),
            reason: clean(data["message"].as_str().unwrap_or("Request rejected")),
            details: details.iter().map(|detail| clean(detail)).collect(),
        }
    }
    pub fn missing_target(&self) -> bool {
        self.status == 404
            && matches!(
                self.code,
                Some(10003 | 10004 | 10007 | 10008 | 10011 | 10015)
            )
    }
    pub fn missing_channel(&self) -> bool {
        self.status == 404 && self.code == Some(10003)
    }
    pub fn missing_message(&self) -> bool {
        self.status == 404 && self.code == Some(10008)
    }
    pub fn diagnostic(&self) -> Value {
        json!({"http_status":self.status,"discord_code":self.code,"method":self.method.as_str(),"route":self.route,"reason":self.reason,"validation":self.details})
    }
}
impl fmt::Display for DiscordHttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Discord returned HTTP {}", self.status)?;
        if let Some(code) = self.code {
            write!(f, " (code {code})")?;
        }
        write!(f, " for {} {}: {}.", self.method, self.route, self.reason)?;
        if !self.details.is_empty() {
            write!(f, " {}.", self.details.join("; "))?;
        }
        if self.missing_target() {
            write!(
                f,
                " Inspect current targets; the saved ID may refer to a deleted resource."
            )?;
        }
        write!(f, " This response was not automatically retried.")
    }
}
impl std::error::Error for DiscordHttpError {}

/// Discord definitely applied nothing: the request was refused before any
/// attempt was handed to the HTTP client (not ready, a cooldown too long, or
/// the time budget ran out in the queue), or every attempt got HTTP 429.
#[derive(Clone, Debug)]
pub struct DiscordNotSent(String);
impl DiscordNotSent {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
    pub(crate) fn budget() -> Self {
        Self::new(
            "Discord request exceeded its time budget while waiting for the rate limit. It was never sent, so nothing was applied.",
        )
    }
}
impl fmt::Display for DiscordNotSent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for DiscordNotSent {}

fn form_errors(value: &Value, prefix: &str, depth: usize, output: &mut Vec<String>) {
    if depth > 8 || output.len() >= 8 {
        return;
    }
    if let Some(object) = value.as_object() {
        if let Some(errors) = object.get("_errors").and_then(Value::as_array) {
            for error in errors.iter().take(8 - output.len()) {
                let message = error["message"].as_str().unwrap_or("Invalid value");
                output.push(format!(
                    "{}: {}",
                    prefix.chars().take(150).collect::<String>(),
                    message.chars().take(200).collect::<String>()
                ));
            }
        }
        for (field, value) in object.iter().filter(|(key, _)| key.as_str() != "_errors") {
            let field = field.chars().take(64).collect::<String>();
            let path = if prefix.is_empty() {
                field
            } else {
                format!("{prefix}.{field}")
            };
            form_errors(value, &path, depth + 1, output);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinguishes_missing_targets_permissions_and_invalid_form_fields() {
        let missing = DiscordHttpError::new(
            404,
            Method::GET,
            "/channels/50/messages/70?token=hidden",
            &json!({"code":10008,"message":"Unknown Message"}),
            &[],
        );
        assert!(missing.missing_message() && missing.missing_target());
        assert!(!missing.to_string().contains("hidden"));
        assert!(missing.to_string().contains("GET /channels/50/messages/70"));
        let form = DiscordHttpError::new(
            400,
            Method::PATCH,
            "/channels/50/messages/70",
            &json!({"code":50035,"message":"Invalid Form Body","errors":{"embeds":{"0":{"description":{"_errors":[{"message":"Must be 4096 or fewer in length."}]}}}}}),
            &[],
        );
        assert_eq!(form.details.len(), 1);
        assert!(form.to_string().contains("embeds.0.description"));
        let denied = DiscordHttpError::new(
            403,
            Method::GET,
            "/guilds/10",
            &json!({"code":50001,"message":"Missing Access"}),
            &[],
        );
        assert!(!denied.missing_target());
        assert!(
            !DiscordHttpError::new(404, Method::GET, "/gone", &json!({}), &[]).missing_target()
        );
    }
    #[test]
    fn diagnostics_redact_tokens_and_bound_validation_details() {
        let error = DiscordHttpError::new(
            404,
            Method::GET,
            "/webhooks/500/secret-token",
            &json!({"code":10015,"message":"secret-token","errors":{"token":{"_errors":[{"message":"secret-token"}]}}}),
            &["secret-token".into()],
        );
        assert!(!format!("{error:?} {error} {}", error.diagnostic()).contains("secret-token"));
    }
}
