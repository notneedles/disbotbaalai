//! The bot's own profile in one server: avatar, banner and bio.
//!
//! An image is downloaded from Discord's CDN and sent straight to Discord. It
//! never goes through the job journal, which would keep several copies of
//! every picture in the database.

use crate::{
    discord::DiscordApi,
    images,
    member_actions::{Outcome, failed_write},
    security::Actor,
    tools,
};
use anyhow::{Result, ensure};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Largest avatar or banner Discord accepts.
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_BIO_CHARS: usize = 190;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelfProfile {
    /// New avatar: the HTTPS Discord CDN URL of a PNG, JPEG or GIF image, normally the url of an attachment the owner sent. An empty string removes the server avatar.
    pub avatar: Option<String>,
    /// New banner, given like avatar. An empty string removes it.
    pub banner: Option<String>,
    /// New bio, at most 190 characters. An empty string removes it.
    pub bio: Option<String>,
}

pub fn tool() -> Value {
    tools::function(
        "self_profile",
        "Change YOUR OWN profile (the bot's) in the selected server only: avatar (profile picture, photo de profil), banner and bio. For an image, pass the url of the attachment the owner sent, exactly as given with its whole query string. It applies at once, without confirmation. Your nickname is server_actions self_nickname instead, and your global profile cannot be changed here. Example: {\"avatar\":\"https://cdn.discordapp.com/attachments/1/2/photo.png?ex=1&is=2&hm=3\"}. A refusal means nothing was changed; report it as it is.",
        tools::schema::<SelfProfile>(),
    )
}

pub async fn run(actor: Actor, api: &dyn DiscordApi, args: SelfProfile) -> Result<Outcome> {
    actor.require_owner()?;
    // Planning only reads, so a failure there is a clean refusal.
    let (guild, body, summary) = match plan(actor, api, args).await {
        Ok(plan) => plan,
        Err(error) => return Ok(Outcome::Refused(format!("{error:#}"))),
    };
    let sent = api
        .call_with_reason(
            Method::PATCH,
            &format!("/guilds/{guild}/members/@me"),
            Some(body),
            &format!("Requested by the bot owner ({})", actor.user),
        )
        .await;
    match sent {
        Ok(_) => Ok(Outcome::Done(summary)),
        Err(error) => failed_write(error, &summary),
    }
}

async fn plan(
    actor: Actor,
    api: &dyn DiscordApi,
    args: SelfProfile,
) -> Result<(u64, Value, String)> {
    let guild = actor.guild.ok_or_else(|| {
        anyhow::anyhow!("Select a server first: this profile belongs to one server.")
    })?;
    let mut body = Map::new();
    let mut changes = Vec::new();
    // CDN downloads skip the paced REST client, so both run at once. Results
    // are still read avatar first, so the same error wins as before.
    let (avatar, banner) = tokio::join!(
        fetch(api, args.avatar.as_deref()),
        fetch(api, args.banner.as_deref())
    );
    for (field, image) in [("avatar", avatar), ("banner", banner)] {
        let Some(image) = image? else { continue };
        let Some(image) = image else {
            body.insert(field.into(), Value::Null);
            changes.push(format!("removed its {field}"));
            continue;
        };
        body.insert(field.into(), json!(images::data_uri(&image)?));
        changes.push(format!(
            "set its {field} ({} KiB image)",
            image.len().div_ceil(1024)
        ));
    }
    if let Some(bio) = args.bio {
        let bio = bio.trim();
        ensure!(
            bio.chars().count() <= MAX_BIO_CHARS,
            "The bio must be at most {MAX_BIO_CHARS} characters."
        );
        if bio.is_empty() {
            body.insert("bio".into(), Value::Null);
            changes.push("removed its bio".into());
        } else {
            body.insert("bio".into(), json!(bio));
            changes.push("set its bio".into());
        }
    }
    ensure!(
        !changes.is_empty(),
        "Say what to change: avatar, banner or bio."
    );
    let summary = format!("The bot {} in server {guild}", changes.join(", "));
    Ok((guild, Value::Object(body), summary))
}

/// One image field: `None` leaves it alone, `Some(None)` removes it and
/// `Some(Some(bytes))` is the downloaded new image.
async fn fetch(api: &dyn DiscordApi, source: Option<&str>) -> Result<Option<Option<Vec<u8>>>> {
    let Some(source) = source.map(str::trim) else {
        return Ok(None);
    };
    if source.is_empty() {
        return Ok(Some(None));
    }
    images::cdn_url(source)?;
    Ok(Some(Some(api.cdn_file(source, MAX_IMAGE_BYTES).await?)))
}

#[cfg(test)]
mod tests;
