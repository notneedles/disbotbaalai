use crate::{
    config::redact,
    discord::{self, DiscordApi, EMBED_LINKS, HISTORY, SEND, VIEW, World},
    embeds,
    security::Actor,
    tools::{Guard, Operation, Prepared},
};
use anyhow::{Result, ensure};
use reqwest::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Serialize)]
pub struct MessageLink {
    pub guild_id: u64,
    pub channel_id: u64,
    pub message_id: u64,
}
impl MessageLink {
    pub fn parse(value: &str) -> Result<Self> {
        let url = reqwest::Url::parse(value.trim().trim_matches(['<', '>']))?;
        ensure!(
            url.scheme() == "https"
                && url.host_str().is_some_and(|host| matches!(
                    host,
                    "discord.com"
                        | "www.discord.com"
                        | "canary.discord.com"
                        | "ptb.discord.com"
                        | "discordapp.com"
                ))
                && url.username().is_empty()
                && url.password().is_none()
                && url.port_or_known_default() == Some(443),
            "Use a Discord HTTPS message link."
        );
        let parts = url
            .path()
            .trim_end_matches('/')
            .split('/')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        ensure!(
            parts.len() == 4 && parts[0] == "channels",
            "Use a complete Discord message link: /channels/server/channel/message."
        );
        Ok(Self {
            guild_id: discord::parse_id(parts[1])?,
            channel_id: discord::parse_id(parts[2])?,
            message_id: discord::parse_id(parts[3])?,
        })
    }
    pub fn canonical(&self) -> String {
        format!(
            "https://discord.com/channels/{}/{}/{}",
            self.guild_id, self.channel_id, self.message_id
        )
    }
}
pub fn references(text: &str) -> Vec<Value> {
    let mut links = Vec::new();
    for token in text
        .split("\nQuoted earlier bot reply")
        .next()
        .unwrap_or(text)
        .split_whitespace()
    {
        let Some(start) = token.find("https://") else {
            continue;
        };
        if let Ok(link) =
            MessageLink::parse(token[start..].trim_end_matches(['>', '.', ',', ')', ']', ';']))
        {
            let value = json!({"guild_id":link.guild_id.to_string(),"channel_id":link.channel_id.to_string(),"message_id":link.message_id.to_string(),"url":link.canonical()});
            if !links.contains(&value) {
                links.push(value);
            }
        }
        if links.len() == 5 {
            break;
        }
    }
    links
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkAddition {
    pub label: String,
    pub url: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CopyEmbed {
    /// Paste the entire owner-referenced Discord message URL unchanged.
    pub source_message_link: String,
    /// Destination channel ID or name. Omit to post in this conversation's channel.
    pub channel: Option<String>,
    /// Link rows appended to the first embed. Existing matching link emoji style is reused.
    #[serde(default)]
    pub append_links: Vec<LinkAddition>,
    pub append_description: Option<String>,
}

fn link_row(description: &str, addition: &LinkAddition) -> Result<String> {
    ensure!(
        !addition.label.trim().is_empty() && addition.label.encode_utf16().count() <= 256,
        "Link labels need 1–256 characters."
    );
    let url = reqwest::Url::parse(&addition.url)?;
    ensure!(
        matches!(url.scheme(), "https" | "http")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none(),
        "Links require an HTTP(S) URL without credentials."
    );
    let mut prefix = "";
    for line in description.lines() {
        let matches_host = line
            .split_whitespace()
            .filter_map(|word| reqwest::Url::parse(word.trim_matches(['(', ')', '[', ']'])).ok())
            .any(|other| other.host_str() == url.host_str());
        if matches_host && let Some((candidate, _)) = line.split_once("**") {
            let candidate = candidate.trim();
            if candidate.len() <= 100
                && (candidate.starts_with("<:") || candidate.starts_with("<a:"))
                && candidate.ends_with('>')
                && !candidate.contains(['\n', ' '])
            {
                prefix = candidate;
                break;
            }
        }
    }
    let label = addition.label.replace('\\', "\\\\").replace('*', "\\*");
    Ok(format!(
        "{}**{}** : {}",
        if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix} ")
        },
        label,
        addition.url
    ))
}

pub async fn prepare(
    actor: Actor,
    api: &dyn DiscordApi,
    args: CopyEmbed,
    secrets: &[String],
) -> Result<Prepared> {
    actor.require_owner()?;
    let guild = actor
        .guild
        .ok_or_else(|| anyhow::anyhow!("Select a server before copying embeds from DMs."))?;
    let link = MessageLink::parse(&args.source_message_link)?;
    ensure!(
        link.guild_id == guild,
        "The message link is from server {}, but the selected server is {}. Select the correct server; no message was copied.",
        link.guild_id,
        guild
    );
    let mut world = World::fetch(api, guild).await?;
    let source = world
        .message_channel(api, &link.channel_id.to_string())
        .await?;
    let destination = world
        .message_channel(
            api,
            args.channel
                .as_deref()
                .unwrap_or(&actor.channel.to_string()),
        )
        .await?;
    world.require(Some(source), VIEW | HISTORY)?;
    world.require(Some(destination), VIEW | SEND | EMBED_LINKS)?;
    let message = api
        .call(
            Method::GET,
            &format!("/channels/{source}/messages/{}", link.message_id),
            None,
        )
        .await?;
    ensure!(
        discord::id(&message)? == link.message_id
            && message["channel_id"].as_str() == Some(source.to_string().as_str()),
        "Discord returned a different source message."
    );
    let source_embeds = message["embeds"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Source message has no embeds."))?;
    let mut copied = Vec::<embeds::Embed>::new();
    for value in source_embeds
        .iter()
        .filter(|e| e["type"].as_str().is_none_or(|kind| kind == "rich"))
    {
        let embed = embeds::from_received(value)?;
        copied.push(serde_json::from_str(&redact(
            &serde_json::to_string(&embed)?,
            secrets,
        ))?);
    }
    ensure!(
        !copied.is_empty(),
        "Source message has no rich embed to copy."
    );
    ensure!(args.append_links.len() <= 25, "Append at most 25 links.");
    for addition in &args.append_links {
        let row = link_row(copied[0].description.as_deref().unwrap_or(""), addition)?;
        let description = copied[0].description.get_or_insert_with(String::new);
        if !description.is_empty() && !description.ends_with('\n') {
            description.push('\n');
        }
        description.push_str(&row);
    }
    if let Some(extra) = args.append_description {
        ensure!(extra.len() <= 16000, "Appended description is too long.");
        let description = copied[0].description.get_or_insert_with(String::new);
        if !description.is_empty() && !description.ends_with('\n') {
            description.push('\n');
        }
        description.push_str(&extra);
    }
    // Redact appended owner-provided text as well as the source payload.
    let copied: Vec<embeds::Embed> =
        serde_json::from_str(&redact(&serde_json::to_string(&copied)?, secrets))?;
    let body = crate::tools::message_body(None, Some(copied), false)?;
    Ok(Prepared {
        guild,
        summary: format!(
            "Copy embed from message {} in channel {source} to channel {destination}",
            link.message_id
        ),
        operations: vec![Operation {
            method: "POST".into(),
            path: format!("/channels/{destination}/messages"),
            body: Some(body),
            reason: None,
        }],
        guards: vec![
            Guard::Permission(Some(source), VIEW | HISTORY),
            Guard::Permission(Some(destination), VIEW | SEND | EMBED_LINKS),
            Guard::Message(source, link.message_id, false),
        ],
        read_result: None,
    })
}

#[cfg(test)]
mod tests;
