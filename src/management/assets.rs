use super::*;
use std::time::Duration;

pub(super) async fn prepare(
    p: &mut Prepared,
    w: &World,
    api: &dyn DiscordApi,
    action: Action,
) -> Result<()> {
    let guild = w.id;
    match action {
        Action::CreateEmoji { name, image, roles } => {
            emoji_name(&name)?;
            w.require(None, CREATE_EXPRESSIONS)?;
            p.guards.push(Guard::Permission(None, CREATE_EXPRESSIONS));
            let roles = role_ids(p, w, &roles)?;
            let image = image_data(&image).await?;
            write(
                p,
                Method::POST,
                format!("/guilds/{guild}/emojis"),
                Some(json!({"name":name,"image":image,"roles":roles})),
                format!("Create custom emoji {name}"),
            );
        }
        Action::EditEmoji {
            emoji_id,
            name,
            roles,
        } => {
            let id = discord::parse_id(&emoji_id)?;
            entity(w, api, Entity::Emoji, id).await?;
            guard(p, ExtendedGuard::ExpressionPermission { id });
            let mut body = json!({});
            if let Some(name) = name {
                emoji_name(&name)?;
                body["name"] = json!(name);
            }
            if let Some(roles) = roles {
                body["roles"] = json!(role_ids(p, w, &roles)?);
            }
            ensure!(
                body.as_object().is_some_and(|body| !body.is_empty()),
                "Specify an emoji change."
            );
            write(
                p,
                Method::PATCH,
                format!("/guilds/{guild}/emojis/{id}"),
                Some(body),
                format!("Edit emoji {id}"),
            );
        }
        Action::DeleteEmoji { emoji_id } => {
            let id = discord::parse_id(&emoji_id)?;
            entity(w, api, Entity::Emoji, id).await?;
            guard(p, ExtendedGuard::ExpressionPermission { id });
            write(
                p,
                Method::DELETE,
                format!("/guilds/{guild}/emojis/{id}"),
                None,
                format!("Delete emoji {id}"),
            );
        }
        Action::CreateWebhook { channel, name } => {
            webhook_name(&name)?;
            let channel = w.channel_id(&channel)?;
            webhook_channel(w, channel)?;
            p.guards
                .push(Guard::Permission(Some(channel), VIEW | MANAGE_WEBHOOKS));
            write(
                p,
                Method::POST,
                format!("/channels/{channel}/webhooks"),
                Some(json!({"name":name})),
                format!(
                    "Create webhook {name} in channel {channel}; credentials omitted from result"
                ),
            );
        }
        Action::EditWebhook {
            webhook_id,
            name,
            channel,
        } => {
            let id = discord::parse_id(&webhook_id)?;
            entity(w, api, Entity::Webhook, id).await?;
            guard(
                p,
                ExtendedGuard::Entity {
                    kind: Entity::Webhook,
                    id,
                },
            );
            let mut body = json!({});
            if let Some(name) = name {
                webhook_name(&name)?;
                body["name"] = json!(name);
            }
            if let Some(channel) = channel {
                let channel = w.channel_id(&channel)?;
                webhook_channel(w, channel)?;
                p.guards
                    .push(Guard::Permission(Some(channel), VIEW | MANAGE_WEBHOOKS));
                body["channel_id"] = json!(channel.to_string());
            }
            ensure!(
                body.as_object().is_some_and(|body| !body.is_empty()),
                "Specify a webhook change."
            );
            write(
                p,
                Method::PATCH,
                format!("/webhooks/{id}"),
                Some(body),
                format!("Edit webhook {id}; credentials omitted from result"),
            );
        }
        Action::DeleteWebhook { webhook_id } => {
            let id = discord::parse_id(&webhook_id)?;
            entity(w, api, Entity::Webhook, id).await?;
            guard(
                p,
                ExtendedGuard::Entity {
                    kind: Entity::Webhook,
                    id,
                },
            );
            write(
                p,
                Method::DELETE,
                format!("/webhooks/{id}"),
                None,
                format!("Delete webhook {id}"),
            );
        }
        _ => bail!("Expected an emoji/webhook action."),
    }
    Ok(())
}
fn emoji_name(name: &str) -> Result<()> {
    ensure!(
        (2..=32).contains(&name.len())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "Emoji names require 2–32 letters, digits or underscores."
    );
    Ok(())
}
fn webhook_name(name: &str) -> Result<()> {
    text(name, 80, "Webhook name")?;
    ensure!(
        name.chars().count() >= 2 && !name.chars().any(char::is_control),
        "Webhook names require 2–80 visible characters."
    );
    Ok(())
}
fn webhook_channel(w: &World, id: u64) -> Result<()> {
    ensure!(
        matches!(w.channel(id)?["type"].as_u64(), Some(0 | 5 | 15 | 16)),
        "Webhooks require a text/news/forum/media channel."
    );
    Ok(())
}
fn role_ids(p: &mut Prepared, w: &World, roles: &[String]) -> Result<Vec<String>> {
    ensure!(roles.len() <= 100, "Too many emoji roles.");
    let mut output = Vec::new();
    for role in roles {
        let id = w.role_id(role)?;
        guard(p, ExtendedGuard::Role(id));
        ensure!(!output.contains(&id.to_string()), "Duplicate emoji role.");
        output.push(id.to_string());
    }
    Ok(output)
}

async fn image_data(source: &str) -> Result<String> {
    if source.starts_with("data:") {
        validate_image_data(source)?;
        return Ok(source.into());
    }
    let url = reqwest::Url::parse(source).map_err(|_| {
        anyhow::anyhow!("Provide a PNG/JPEG/GIF data URI or HTTPS Discord CDN image URL.")
    })?;
    ensure!(
        url.scheme() == "https"
            && matches!(
                url.host_str(),
                Some("cdn.discordapp.com" | "media.discordapp.net")
            )
            && url.port().is_none_or(|port| port == 443)
            && url.username().is_empty()
            && url.password().is_none(),
        "Only HTTPS Discord CDN image URLs are supported; other hosts and redirects are not fetched."
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()?;
    let mut response =
        client.get(url).send().await.map_err(|_| {
            anyhow::anyhow!("Could not fetch the Discord image; no emoji was created.")
        })?;
    ensure!(
        response.status().is_success(),
        "Discord image download failed with HTTP {}.",
        response.status().as_u16()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 262144,
            "Emoji image must be at most 256 KiB."
        );
        bytes.extend_from_slice(&chunk);
    }
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else {
        bail!("Emoji uploads require PNG, JPEG or GIF image bytes.")
    };
    let encoded = poise::serenity_prelude::CreateAttachment::bytes(bytes, "emoji").to_base64();
    Ok(format!(
        "data:{mime};base64,{}",
        encoded
            .strip_prefix("data:image/png;base64,")
            .expect("Serenity base64 prefix")
    ))
}
fn validate_image_data(value: &str) -> Result<()> {
    let (prefix, data) = value
        .split_once(',')
        .ok_or_else(|| anyhow::anyhow!("Invalid image data URI."))?;
    ensure!(
        matches!(
            prefix,
            "data:image/png;base64" | "data:image/jpeg;base64" | "data:image/gif;base64"
        ),
        "Emoji data URI requires PNG/JPEG/GIF base64."
    );
    ensure!(
        !data.is_empty() && data.len() % 4 == 0 && data.len() <= 349528,
        "Invalid or oversized image base64."
    );
    let padding = data.len() - data.trim_end_matches('=').len();
    ensure!(
        padding <= 2
            && data[..data.len() - padding]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/')),
        "Invalid image base64 characters."
    );
    ensure!(
        data.len() / 4 * 3 - padding <= 262144,
        "Emoji image must be at most 256 KiB."
    );
    ensure!(
        match prefix {
            "data:image/png;base64" => data.starts_with("iVBORw0KGgo"),
            "data:image/jpeg;base64" => data.starts_with("/9j/"),
            _ => data.starts_with("R0lGOD"),
        },
        "Image data does not match its declared file type."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn assets_reject_untrusted_urls_and_invalid_image_data_before_fetching() {
        for url in [
            "http://127.0.0.1/image.png",
            "https://example.com/image.png",
            "https://cdn.discordapp.com:444/image.png",
            "https://cdn.discordapp.com@127.0.0.1/image.png",
            "data:text/html;base64,AAAA",
            "data:image/png;base64,AAAA",
            "data:image/gif;base64,R0lGOD$=",
        ] {
            assert!(image_data(url).await.is_err(), "accepted {url}");
        }
        assert!(
            image_data("data:image/png;base64,iVBORw0KGgo=")
                .await
                .is_ok()
        );
    }
}
