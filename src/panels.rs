//! Typed Discord Components V2 cards. No arbitrary custom IDs or executable button actions.
use crate::{
    config::{redact, redact_value},
    discord::{self, DiscordApi, HISTORY, SEND, VIEW, World},
    embeds::{self, Embed},
    security::{Actor, owner_ids_json},
    store::Store,
    tools::{Guard, Operation, Prepared},
};
use anyhow::{Result, ensure};
use reqwest::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
pub const FLAG: u64 = 1 << 15;
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    #[default]
    Gray,
    Primary,
    Success,
    Danger,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Button {
    Link {
        label: String,
        url: String,
    },
    /// Show this exact owner-configured text privately to the clicker. Does not call AI.
    Reply {
        label: String,
        text: String,
        #[serde(default)]
        style: ButtonStyle,
    },
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Panel {
    pub title: Option<String>,
    pub description: Option<String>,
    /// Extra Markdown text blocks, for example an italic instruction beneath the description.
    #[serde(default)]
    pub paragraphs: Vec<String>,
    pub footer: Option<String>,
    /// Omit for the screenshot's neutral gray card without an accent stripe.
    pub color: Option<u32>,
    pub thumbnail: Option<String>,
    pub image: Option<String>,
    /// Up to five working buttons. Reply requires the exact response; link requires an HTTP(S) URL.
    pub buttons: Option<Vec<Button>>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PanelArgs {
    /// Defaults to the authenticated conversation channel, never an unsolicited DM.
    pub channel: Option<String>,
    /// Omit to create; set an exact bot message ID to edit/upgrade its layout.
    pub message_id: Option<String>,
    pub panel: Panel,
}
fn text(value: &str, max: usize, name: &str) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && value.encode_utf16().count() <= max,
        "{name} must contain 1–{max} Discord characters"
    );
    Ok(())
}
fn url(value: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(value)?;
    ensure!(
        matches!(parsed.scheme(), "https" | "http")
            && parsed.host_str().is_some()
            && parsed.username().is_empty()
            && parsed.password().is_none(),
        "Panel URLs must be absolute HTTP(S) URLs without credentials"
    );
    Ok(())
}
fn display(content: String) -> Value {
    json!({"type":10,"content":content})
}
/// Layout-only builder shared with native ticket controls. Controls must come from our typed builders.
pub(crate) fn layout(panel: &Panel, controls: Vec<Value>, editing: bool) -> Result<Value> {
    ensure!(
        panel.color.is_none_or(|c| c <= 0xffffff),
        "Panel color must be a 24-bit RGB integer"
    );
    ensure!(panel.paragraphs.len() <= 12, "Use at most 12 paragraphs");
    let mut children = Vec::new();
    if let Some(title) = &panel.title {
        text(title, 256, "Panel title")?;
        children.push(display(format!("## {title}")));
    }
    if let Some(description) = &panel.description {
        text(description, 4000, "Panel description")?;
        children.push(display(description.clone()));
    }
    for paragraph in &panel.paragraphs {
        text(paragraph, 4000, "Panel paragraph")?;
        children.push(display(paragraph.clone()));
    }
    if let Some(footer) = &panel.footer {
        text(footer, 1024, "Panel footer")?;
        children.push(display(format!("-# {footer}")));
    }
    if let Some(thumbnail) = &panel.thumbnail {
        url(thumbnail)?;
        ensure!(!children.is_empty(), "A thumbnail needs visible text");
        let lead = children.remove(0);
        children.insert(
            0,
            json!({"type":9,"components":[lead],"accessory":{"type":11,"media":{"url":thumbnail}}}),
        );
    }
    if let Some(image) = &panel.image {
        url(image)?;
        children.push(json!({"type":12,"items":[{"media":{"url":image}}]}));
    }
    ensure!(
        !children.is_empty(),
        "A panel needs visible text or an image"
    );
    if !controls.is_empty() {
        children.push(json!({"type":14,"divider":true,"spacing":1}));
        children.extend(controls);
    }
    let mut container = json!({"type":17,"components":children});
    if let Some(color) = panel.color {
        container["accent_color"] = json!(color);
    }
    fn stats(value: &Value) -> (usize, usize) {
        let mut count = 1;
        let mut chars = value["content"]
            .as_str()
            .map_or(0, |s| s.encode_utf16().count());
        for child in value["components"].as_array().into_iter().flatten() {
            let (c, t) = stats(child);
            count += c;
            chars += t;
        }
        if let Some(child) = value.get("accessory") {
            let (c, t) = stats(child);
            count += c;
            chars += t;
        }
        (count, chars)
    }
    let (count, chars) = stats(&container);
    ensure!(count <= 40, "A panel supports at most 40 components");
    ensure!(
        chars <= 4000,
        "Panel text must total at most 4000 Discord characters"
    );
    let mut body = json!({"flags":FLAG,"components":[container],"allowed_mentions":{"parse":[],"replied_user":false}});
    // Discord requires old incompatible fields explicitly cleared when upgrading a message.
    if editing {
        body["content"] = Value::Null;
        body["embeds"] = json!([]);
        body["poll"] = Value::Null;
        body["sticker_ids"] = json!([]);
    }
    Ok(body)
}
pub(crate) fn from_embed(embed: &Embed, controls: Vec<Value>, editing: bool) -> Result<Value> {
    embeds::validate(std::slice::from_ref(embed))?;
    let mut panel = Panel {
        title: embed.title.clone(),
        description: embed.description.clone(),
        color: embed.color,
        image: embed.image.as_ref().map(|v| v.url.clone()),
        thumbnail: embed.thumbnail.as_ref().map(|v| v.url.clone()),
        footer: embed.footer.as_ref().map(|v| v.text.clone()),
        ..Default::default()
    };
    if let Some(author) = &embed.author {
        panel.paragraphs.push(format!("**{}**", author.name));
    }
    // One text block for all fields: an embed allows 25 fields, but a panel only 12 paragraphs.
    if !embed.fields.is_empty() {
        let fields: Vec<String> = embed
            .fields
            .iter()
            .map(|field| format!("### {}\n{}", field.name, field.value))
            .collect();
        panel.paragraphs.push(fields.join("\n"));
    }
    if let Some(url) = &embed.url {
        panel.paragraphs.push(format!("[Ouvrir le lien]({url})"));
    }
    layout(&panel, controls, editing)
}
pub async fn prepare(
    store: &Store,
    api: &dyn DiscordApi,
    actor: Actor,
    args: PanelArgs,
    secrets: &[String],
) -> Result<Prepared> {
    actor.require_owner()?;
    let guild = crate::jobs::guild(actor)?;
    let panel: Panel =
        serde_json::from_value(redact_value(serde_json::to_value(args.panel)?, secrets))?;
    let buttons = panel.buttons.as_deref().unwrap_or_default();
    ensure!(buttons.len() <= 5, "Use at most five buttons");
    // Validate every field and button before reserving any persistent handlers.
    layout(&panel, Vec::new(), false)?;
    for button in buttons {
        match button {
            Button::Link { label, url: target } => {
                text(label, 80, "Button label")?;
                url(target)?;
                ensure!(
                    target.encode_utf16().count() <= 512,
                    "Link button URLs must be at most 512 Discord characters"
                );
            }
            Button::Reply {
                label, text: reply, ..
            } => {
                text(label, 80, "Button label")?;
                text(reply, 1800, "Button reply")?;
            }
        }
    }
    let mut world = World::fetch(api, guild).await?;
    let channel = world
        .message_channel(
            api,
            args.channel
                .as_deref()
                .unwrap_or(&actor.channel.to_string()),
        )
        .await?;
    world.require(
        Some(channel),
        VIEW | SEND
            | if args.message_id.is_some()
                || buttons.iter().any(|b| matches!(b, Button::Reply { .. }))
            {
                HISTORY
            } else {
                0
            },
    )?;
    let message = args
        .message_id
        .as_deref()
        .map(discord::parse_id)
        .transpose()?;
    let mut preserved = Vec::new();
    if let Some(message) = message {
        let current = api
            .call(
                Method::GET,
                &format!("/channels/{channel}/messages/{message}"),
                None,
            )
            .await?;
        ensure!(
            current["author"]["id"].as_str() == Some(api.bot_id().to_string().as_str()),
            "Only the bot's own messages can be edited"
        );
        let native_ticket = has_prefix(&current["components"], "botai:ticket:");
        ensure!(
            !native_ticket || panel.buttons.is_none(),
            "Omit buttons to preserve ticket controls; use ticket_panel to change support topics or controls"
        );
        if panel.buttons.is_none() {
            collect_rows(&current["components"], &mut preserved);
        }
    }
    let mut controls = Vec::new();
    let mut handlers = Vec::new();
    for button in buttons {
        controls.push(match button {Button::Link{label,url}=>json!({"type":2,"style":5,"label":label,"url":url}),Button::Reply{label,text,style}=>{let id=uuid::Uuid::new_v4().simple().to_string();handlers.push((id.clone(),text.clone()));json!({"type":2,"style":match style {ButtonStyle::Gray=>2,ButtonStyle::Primary=>1,ButtonStyle::Success=>3,ButtonStyle::Danger=>4},"label":label,"custom_id":format!("botai:panel:{id}")})}});
    }
    let body = layout(
        &panel,
        if controls.is_empty() {
            preserved
        } else {
            vec![json!({"type":1,"components":controls})]
        },
        message.is_some(),
    )?;
    let mut tx = store.pool.begin().await?;
    for (id, reply) in handlers {
        sqlx::query(
            "INSERT INTO panel_replies(id,owner_id,guild_id,channel_id,reply) VALUES(?,?,?,?,?)",
        )
        .bind(id)
        .bind(actor.user.to_string())
        .bind(guild.to_string())
        .bind(channel.to_string())
        .bind(redact(&reply, secrets))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let mut guards = vec![Guard::Permission(
        Some(channel),
        VIEW | SEND
            | if message.is_some() || buttons.iter().any(|b| matches!(b, Button::Reply { .. })) {
                HISTORY
            } else {
                0
            },
    )];
    if let Some(message) = message {
        guards.push(Guard::Message(channel, message, true));
    }
    Ok(Prepared {
        guild,
        guards,
        operations: vec![Operation {
            method: if message.is_some() { "PATCH" } else { "POST" }.into(),
            path: if let Some(message) = message {
                format!("/channels/{channel}/messages/{message}")
            } else {
                format!("/channels/{channel}/messages")
            },
            body: Some(body),
            reason: None,
        }],
        summary: format!(
            "{} Components V2 panel in channel {channel}",
            if message.is_some() { "Edit" } else { "Send" }
        ),
        read_result: None,
    })
}
fn collect_rows(value: &Value, out: &mut Vec<Value>) {
    if value["type"] == 1 {
        out.push(value.clone());
        return;
    }
    if let Some(items) = value.as_array() {
        for item in items {
            collect_rows(item, out)
        }
    }
    if let Some(items) = value.get("components") {
        collect_rows(items, out)
    }
}
fn has_prefix(value: &Value, prefix: &str) -> bool {
    match value {
        Value::Array(values) => values.iter().any(|v| has_prefix(v, prefix)),
        Value::Object(values) => {
            value["custom_id"]
                .as_str()
                .is_some_and(|id| id.starts_with(prefix))
                || values
                    .get("components")
                    .is_some_and(|v| has_prefix(v, prefix))
        }
        _ => false,
    }
}
fn contains_button(value: &Value, id: &str) -> bool {
    match value {
        Value::Array(values) => values.iter().any(|v| contains_button(v, id)),
        Value::Object(values) => {
            (value["type"] == 2 && value["custom_id"].as_str() == Some(id))
                || values
                    .get("components")
                    .is_some_and(|v| contains_button(v, id))
        }
        _ => false,
    }
}
/// Serenity 0.12 omits V2 container layouts from parsed messages. Fetch the exact
/// current message through REST before validating the registered button.
pub async fn resolve(
    store: &Store,
    api: &dyn DiscordApi,
    actor: Actor,
    message: &Value,
    custom_id: &str,
) -> Result<String> {
    ensure!(
        message["author"]["id"].as_str() == Some(api.bot_id().to_string().as_str()),
        "Button message is not authored by this bot"
    );
    let id = discord::id(message)?;
    let current = api
        .call(
            Method::GET,
            &format!("/channels/{}/messages/{id}", actor.channel),
            None,
        )
        .await?;
    ensure!(
        discord::id(&current)? == id
            && current["channel_id"]
                .as_str()
                .is_none_or(|c| c == actor.channel.to_string()),
        "Button message belongs to another channel"
    );
    reply(store, actor, &current, custom_id, api.bot_id()).await
}
pub async fn reply(
    store: &Store,
    actor: Actor,
    message: &Value,
    custom_id: &str,
    bot: u64,
) -> Result<String> {
    ensure!(
        message["author"]["id"].as_str() == Some(bot.to_string().as_str())
            && contains_button(&message["components"], custom_id),
        "This button does not belong to this bot message"
    );
    let id = custom_id
        .strip_prefix("botai:panel:")
        .ok_or_else(|| anyhow::anyhow!("Unknown panel button"))?;
    let row = sqlx::query(
        "SELECT reply FROM panel_replies WHERE id=? AND owner_id IN (SELECT value FROM json_each(?)) AND guild_id=? AND channel_id=?",
    )
    .bind(id)
    .bind(owner_ids_json())
    .bind(actor.guild.map(|v| v.to_string()))
    .bind(actor.channel.to_string())
    .fetch_optional(&store.pool)
    .await?
    .ok_or_else(|| anyhow::anyhow!("Button not configured in this server/channel"))?;
    Ok(row.get("reply"))
}
