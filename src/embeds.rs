use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A real Discord rich embed, sent in the message's `embeds` array, never as text.
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Embed {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Decimal RGB color, from 0 to 16777215.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<EmbedField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub footer: Option<EmbedFooter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<EmbedAuthor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<EmbedImage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<EmbedImage>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmbedField {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub inline: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmbedFooter {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmbedAuthor {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmbedImage {
    /// An absolute HTTP(S) URL. File uploads are not supported by this tool.
    pub url: String,
}

pub fn validate(embeds: &[Embed]) -> Result<()> {
    ensure!(embeds.len() <= 10, "A message supports at most 10 embeds.");
    let mut total = 0;
    for embed in embeds {
        if let Some(title) = &embed.title {
            total += text(title, 256, "Embed title")?;
        }
        if let Some(description) = &embed.description {
            total += text(description, 4096, "Embed description")?;
        }
        ensure!(
            embed.color.is_none_or(|color| color <= 0xffffff),
            "Embed color must be a decimal RGB integer from 0 to 16777215."
        );
        ensure!(
            embed.fields.len() <= 25,
            "An embed supports at most 25 fields."
        );
        for field in &embed.fields {
            total += text(&field.name, 256, "Embed field name")?;
            total += text(&field.value, 1024, "Embed field value")?;
        }
        if let Some(footer) = &embed.footer {
            total += text(&footer.text, 2048, "Embed footer")?;
            optional_url(&footer.icon_url)?;
        }
        if let Some(author) = &embed.author {
            total += text(&author.name, 256, "Embed author name")?;
            optional_url(&author.url)?;
            optional_url(&author.icon_url)?;
        }
        optional_url(&embed.url)?;
        if let Some(timestamp) = &embed.timestamp {
            poise::serenity_prelude::Timestamp::parse(timestamp)
                .map_err(|_| anyhow::anyhow!("Embed timestamp must be RFC3339."))?;
        }
        if let Some(image) = &embed.image {
            valid_url(&image.url)?;
        }
        if let Some(image) = &embed.thumbnail {
            valid_url(&image.url)?;
        }
        ensure!(
            embed.title.is_some()
                || embed.description.is_some()
                || !embed.fields.is_empty()
                || embed.footer.is_some()
                || embed.author.is_some()
                || embed.image.is_some()
                || embed.thumbnail.is_some(),
            "Each embed needs visible text or an image; a color or URL alone is not a panel."
        );
    }
    ensure!(
        total <= 6000,
        "All embeds in a message must total at most 6000 Discord characters."
    );
    Ok(())
}

/// Project Discord's received rich embed into writable fields. REST responses
/// also contain scan flags, proxy URLs and image sizes, which are not payload fields.
pub fn from_received(value: &serde_json::Value) -> Result<Embed> {
    use serde_json::{Value, json};
    ensure!(
        value["type"].as_str().is_none_or(|kind| kind == "rich"),
        "Only rich embeds can be copied; link previews are not rich-message payloads."
    );
    let mut payload = json!({});
    for key in ["title", "description", "color", "url", "timestamp"] {
        if let Some(value) = value.get(key) {
            payload[key] = value.clone();
        }
    }
    for (key, allowed) in [
        ("footer", &["text", "icon_url"][..]),
        ("author", &["name", "url", "icon_url"][..]),
        ("image", &["url"][..]),
        ("thumbnail", &["url"][..]),
    ] {
        if let Some(object) = value[key].as_object() {
            payload[key] = Value::Object(
                object
                    .iter()
                    .filter(|(name, _)| allowed.contains(&name.as_str()))
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect(),
            );
        }
    }
    if let Some(fields) = value["fields"].as_array() {
        payload["fields"] = Value::Array(
            fields
                .iter()
                .map(|field| {
                    let mut value = json!({});
                    for name in ["name", "value", "inline"] {
                        if let Some(v) = field.get(name) {
                            value[name] = v.clone();
                        }
                    }
                    value
                })
                .collect(),
        );
    }
    let embed: Embed = serde_json::from_value(payload)?;
    validate(std::slice::from_ref(&embed))?;
    Ok(embed)
}

fn text(value: &str, max: usize, name: &str) -> Result<usize> {
    let length = value.trim().encode_utf16().count();
    ensure!(
        (1..=max).contains(&length),
        "{name} must contain 1–{max} Discord characters."
    );
    Ok(length)
}

fn optional_url(value: &Option<String>) -> Result<()> {
    if let Some(value) = value {
        valid_url(value)?;
    }
    Ok(())
}

fn valid_url(value: &str) -> Result<()> {
    let url = reqwest::Url::parse(value)
        .map_err(|_| anyhow::anyhow!("Embed URLs must be absolute HTTP(S) URLs."))?;
    ensure!(
        matches!(url.scheme(), "https" | "http") && url.host_str().is_some(),
        "Embed URLs must be absolute HTTP(S) URLs."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_invalid_embed_limits_and_media_before_sending() {
        for value in [
            json!({}),
            json!({"color":123}),
            json!({"title":"x".repeat(257)}),
            json!({"description":"x".repeat(4097)}),
            json!({"title":"Panel","color":16777216}),
            json!({"title":"Panel","url":"javascript:alert(1)"}),
            json!({"image":{"url":"file:///etc/passwd"}}),
            json!({"title":"Panel","footer":{"text":" "}}),
            json!({"fields": [{"name":"x","value":"x".repeat(1025)}]}),
            json!({"fields": vec![json!({"name":"x","value":"y"});26]}),
        ] {
            let embed: Embed = serde_json::from_value(value.clone()).unwrap();
            assert!(validate(&[embed]).is_err(), "accepted {value}");
        }
        let panel: Embed = serde_json::from_value(json!({"title":"Panel"})).unwrap();
        assert!(validate(&vec![panel; 11]).is_err());
    }

    #[test]
    fn counts_limits_across_embeds_including_unicode_and_nested_fields() {
        let embed: Embed = serde_json::from_value(json!({
            "description":"x".repeat(3000),
            "footer":{"text":"footer"},
            "author":{"name":"author"},
            "fields":[{"name":"Type","value":"Support"}]
        }))
        .unwrap();
        assert!(validate(std::slice::from_ref(&embed)).is_ok());
        assert!(validate(&[embed.clone(), embed]).is_err());
        let emoji: Embed = serde_json::from_value(json!({"title":"😀".repeat(129)})).unwrap();
        assert!(validate(&[emoji]).is_err());
        let boundary: Embed =
            serde_json::from_value(json!({"description":"x".repeat(3000)})).unwrap();
        assert!(validate(&[boundary.clone(), boundary]).is_ok());
    }
}
