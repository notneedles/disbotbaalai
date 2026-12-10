use crate::{
    discord::{
        self, ADMIN, DiscordApi, DiscordHttpError, EMBED_LINKS, HISTORY, MANAGE_CHANNELS,
        MANAGE_MESSAGES, MANAGE_ROLES, SEND, VIEW, World,
    },
    embeds::{self, Embed},
    security::{Actor, is_owner_record, owner_ids, owner_ids_json},
    store::Store,
};
use anyhow::{Result, bail, ensure};
use reqwest::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PanelStyle {
    #[default]
    Select,
    Buttons,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TicketPanel {
    /// Existing text channel ID/name. Create it with server_actions first if necessary.
    pub channel: String,
    /// Category for newly opened private tickets. Defaults to the panel channel's category.
    pub category: Option<String>,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub style: PanelStyle,
    /// New panels use Components V2. Set true only for an explicitly requested classic embed.
    #[serde(default)]
    pub classic_embed: bool,
    /// Labels of selectable support topics. Defaults to Support. Up to 25 for a menu, 5 for buttons.
    #[serde(default)]
    pub topics: Vec<String>,
    /// Existing staff role IDs/names that may see and close tickets. Empty means administrators/owner only.
    #[serde(default)]
    pub support_roles: Vec<String>,
    /// Attach controls to an existing bot message instead of posting a duplicate panel.
    pub message_id: Option<String>,
    /// Template for future channel names: {type_of_ticket}, {username}, {user_id}, {short_id}.
    pub name_template: Option<String>,
    /// Rich welcome embed sent INSIDE newly opened tickets, separate from the panel embed.
    pub welcome_embed: Option<Embed>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConfigureOperation {
    List,
    Update,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigurePanel {
    pub operation: ConfigureOperation,
    /// Exact active panel ID, or an unambiguous existing panel channel ID/name.
    pub panel_id: Option<String>,
    pub channel: Option<String>,
    /// Use {type_of_ticket}-{username} for topic-name followed by the Discord username.
    pub name_template: Option<String>,
    /// Replace the welcome embed for future tickets. Text supports {type_of_ticket}, {username}, {user_id}.
    pub welcome_embed: Option<Embed>,
    /// Change only the welcome description, preserving title, color, fields and other embed settings.
    pub welcome_description: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TicketOperation {
    List,
    Close,
    Reconcile,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManageTicket {
    pub operation: TicketOperation,
    pub ticket_id: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Config {
    #[serde(default)]
    modern_layout: bool,
    category: u64,
    topics: Vec<String>,
    roles: Vec<u64>,
    #[serde(default = "default_name_template")]
    name_template: String,
    #[serde(default)]
    welcome_embed: Option<Embed>,
}
struct ActivePanel {
    id: String,
    channel: u64,
    message: u64,
    config: Config,
}
#[derive(PartialEq)]
enum ChannelPresence {
    Visible,
    Unlisted,
    Inaccessible,
    Missing,
}

pub struct TicketService {
    store: Store,
    api: Arc<dyn DiscordApi>,
    lock: Mutex<()>,
}
impl TicketService {
    pub fn new(store: Store, api: Arc<dyn DiscordApi>) -> Self {
        Self {
            store,
            api,
            lock: Mutex::new(()),
        }
    }
    pub async fn configure(&self, actor: Actor, args: ConfigurePanel) -> Result<Value> {
        actor.require_owner()?;
        let _lock = self.lock.lock().await;
        let guild = actor
            .guild
            .ok_or_else(|| anyhow::anyhow!("Select a server before configuring tickets."))?;
        let world = World::fetch(self.api.as_ref(), guild).await?;
        let channel = args
            .channel
            .as_deref()
            .map(|target| discord::parse_id(target).or_else(|_| world.channel_id(target)))
            .transpose()?;
        let targeted = matches!(args.operation, ConfigureOperation::Update);
        let (panels, unavailable) = self
            .active_panels(
                actor,
                &world,
                targeted.then_some(args.panel_id.as_deref()).flatten(),
                if targeted { channel } else { None },
            )
            .await?;
        if matches!(args.operation, ConfigureOperation::List) {
            let panels = panels.iter().map(|panel|json!({"panel_id":panel.id,"channel_id":panel.channel.to_string(),"message_id":panel.message.to_string(),"category":panel.config.category.to_string(),"topics":panel.config.topics,"modern_layout":panel.config.modern_layout,"name_template":panel.config.name_template,"welcome_embed":panel.config.welcome_embed.clone().unwrap_or_else(default_welcome)})).collect::<Vec<_>>();
            return Ok(
                json!({"panels":panels,"unavailable_panels":unavailable,"checked_against_discord":true}),
            );
        }
        ensure!(
            args.panel_id.is_some()
                || args.channel.is_some()
                || (panels.len() == 1
                    && unavailable.iter().all(|panel| panel["status"] == "missing")),
            "Specify an active panel ID or panel channel when multiple panels exist; list panels first."
        );
        ensure!(
            args.name_template.is_some()
                || args.welcome_embed.is_some()
                || args.welcome_description.is_some(),
            "Specify a name_template, welcome_embed or welcome_description to change."
        );
        ensure!(
            args.welcome_embed.is_none() || args.welcome_description.is_none(),
            "Use welcome_embed for a full replacement or welcome_description for a partial edit, not both."
        );
        let targets = panels
            .iter()
            .filter(|row| {
                args.panel_id.as_ref().is_none_or(|id| row.id == *id)
                    && channel.is_none_or(|id| row.channel == id)
            })
            .collect::<Vec<_>>();
        ensure!(
            targets.len() == 1,
            "Expected exactly one active panel in this server; list panels and specify its panel_id."
        );
        let selected = targets[0];
        let panel = &selected.id;
        let channel = selected.channel;
        world.require(Some(channel), VIEW)?;
        let mut config = selected.config.clone();
        if let Some(template) = args.name_template {
            validate_name_template(&template)?;
            config.name_template = template;
        }
        if let Some(embed) = args.welcome_embed {
            embeds::validate(std::slice::from_ref(&embed))?;
            config.welcome_embed = Some(embed);
        }
        if let Some(description) = args.welcome_description {
            ensure!(
                !description.trim().is_empty(),
                "Ticket welcome description cannot be blank."
            );
            let mut embed = config.welcome_embed.take().unwrap_or_else(default_welcome);
            embed.description = Some(description);
            embeds::validate(std::slice::from_ref(&embed))?;
            config.welcome_embed = Some(embed);
        }
        if config.modern_layout {
            crate::panels::from_embed(
                config.welcome_embed.as_ref().unwrap_or(&default_welcome()),
                vec![],
                false,
            )?;
        }
        self.store
            .audit(
                actor,
                &format!("Configure ticket panel {panel}: naming and/or welcome embed"),
                None,
                "attempting",
            )
            .await?;
        sqlx::query(
            "UPDATE ticket_panels SET config=? WHERE id=? AND guild_id=? AND status='active'",
        )
        .bind(serde_json::to_string(&config)?)
        .bind(panel)
        .bind(guild.to_string())
        .execute(&self.store.pool)
        .await?;
        self.store
            .audit(
                actor,
                &format!("Configure ticket panel {panel}"),
                None,
                "success",
            )
            .await?;
        Ok(
            json!({"panel_id":panel,"channel_id":channel.to_string(),"name_template":config.name_template,"welcome_embed":config.welcome_embed.unwrap_or_else(default_welcome),"status":"configured","future_tickets_only":true}),
        )
    }
    async fn active_panels(
        &self,
        actor: Actor,
        world: &World,
        panel_filter: Option<&str>,
        channel_filter: Option<u64>,
    ) -> Result<(Vec<ActivePanel>, Vec<Value>)> {
        let rows = sqlx::query("SELECT id,channel_id,message_id,config FROM ticket_panels WHERE guild_id=? AND created_by IN (SELECT value FROM json_each(?)) AND status='active' ORDER BY created_at DESC LIMIT 100")
            .bind(world.id.to_string()).bind(owner_ids_json()).fetch_all(&self.store.pool).await?;
        let mut active = Vec::new();
        let mut unavailable = Vec::new();
        for row in rows {
            let id: String = row.get("id");
            let channel: u64 = row.get::<String, _>("channel_id").parse()?;
            let message: u64 = row.get::<String, _>("message_id").parse()?;
            if panel_filter.is_some_and(|filter| filter != id)
                || channel_filter.is_some_and(|filter| filter != channel)
            {
                continue;
            }
            let presence = self.channel_presence(world, channel).await?;
            if presence == ChannelPresence::Inaccessible || presence == ChannelPresence::Unlisted {
                unavailable.push(json!({"panel_id":id,"channel_id":channel.to_string(),"message_id":message.to_string(),"status":"inaccessible","reason":"Channel is not currently visible; its record was preserved."}));
                continue;
            }
            let reason = if presence == ChannelPresence::Missing {
                Some("channel_deleted")
            } else {
                if world.require(Some(channel), VIEW | HISTORY).is_err() {
                    unavailable.push(json!({"panel_id":id,"channel_id":channel.to_string(),"message_id":message.to_string(),"status":"inaccessible","reason":"Missing channel read permissions; its record was preserved."}));
                    continue;
                }
                match self
                    .api
                    .call(
                        Method::GET,
                        &format!("/channels/{channel}/messages/{message}"),
                        None,
                    )
                    .await
                {
                    Ok(value) => {
                        ensure!(
                            discord::id(&value)? == message
                                && value["author"]["id"].as_str()
                                    == Some(world.bot.to_string().as_str()),
                            "Stored panel message is not the expected bot-authored message."
                        );
                        None
                    }
                    Err(error)
                        if error
                            .downcast_ref::<DiscordHttpError>()
                            .is_some_and(|error| {
                                error.missing_channel() || error.missing_message()
                            }) =>
                    {
                        Some("message_or_channel_deleted")
                    }
                    Err(error) => {
                        unavailable.push(json!({"panel_id":id,"channel_id":channel.to_string(),"message_id":message.to_string(),"status":"inaccessible","reason":error.to_string()}));
                        continue;
                    }
                }
            };
            if let Some(reason) = reason {
                sqlx::query("UPDATE ticket_panels SET status='missing' WHERE id=? AND guild_id=? AND status='active'").bind(&id).bind(world.id.to_string()).execute(&self.store.pool).await?;
                self.store
                    .audit(
                        actor,
                        &format!("Reconcile absent ticket panel {id}: {reason}"),
                        None,
                        "marked missing; no Discord mutation",
                    )
                    .await?;
                unavailable.push(json!({"panel_id":id,"channel_id":channel.to_string(),"message_id":message.to_string(),"status":"missing","reason":reason}));
            } else {
                active.push(ActivePanel {
                    id,
                    channel,
                    message,
                    config: serde_json::from_str(&row.get::<String, _>("config"))?,
                });
            }
        }
        Ok((active, unavailable))
    }
    async fn channel_presence(&self, world: &World, channel: u64) -> Result<ChannelPresence> {
        if world
            .channels
            .iter()
            .any(|value| discord::id(value).ok() == Some(channel))
        {
            return Ok(if world.permissions(Some(channel))? & VIEW != 0 {
                ChannelPresence::Visible
            } else {
                ChannelPresence::Inaccessible
            });
        }
        // Obfuscation can omit existing channels from Get Guild Channels.
        // Only a direct unknown-channel response confirms absence.
        match self
            .api
            .call(Method::GET, &format!("/channels/{channel}"), None)
            .await
        {
            Ok(value) => {
                ensure!(
                    discord::id(&value)? == channel
                        && value["guild_id"].as_str() == Some(world.id.to_string().as_str()),
                    "Channel probe returned a different server/target."
                );
                Ok(ChannelPresence::Unlisted)
            }
            Err(error)
                if error
                    .downcast_ref::<DiscordHttpError>()
                    .is_some_and(DiscordHttpError::missing_channel) =>
            {
                Ok(ChannelPresence::Missing)
            }
            Err(error)
                if error
                    .downcast_ref::<DiscordHttpError>()
                    .is_some_and(|error| error.status == 403) =>
            {
                Ok(ChannelPresence::Inaccessible)
            }
            Err(error) => Err(error),
        }
    }
    pub async fn manage(&self, actor: Actor, args: ManageTicket) -> Result<Value> {
        actor.require_owner()?;
        let _lock = self.lock.lock().await;
        let guild = actor
            .guild
            .ok_or_else(|| anyhow::anyhow!("Select a server before managing tickets."))?;
        if matches!(args.operation, TicketOperation::List) {
            let world = World::fetch(self.api.as_ref(), guild).await?;
            let missing=sqlx::query("SELECT id,channel_id FROM tickets WHERE guild_id=? AND status='open' AND channel_id IS NOT NULL").bind(guild.to_string()).fetch_all(&self.store.pool).await?;
            for row in missing {
                let channel: String = row.get("channel_id");
                if self.channel_presence(&world, channel.parse()?).await?
                    == ChannelPresence::Missing
                {
                    let id: String = row.get("id");
                    self.ticket_state(
                        &id,
                        "closed",
                        Some("Reconciled: ticket channel no longer exists; no deletion attempted"),
                    )
                    .await?;
                }
            }
            let rows=sqlx::query("SELECT id,panel_id,requester,channel_id,message_id,status,detail FROM tickets WHERE guild_id=? ORDER BY created_at DESC LIMIT 50").bind(guild.to_string()).fetch_all(&self.store.pool).await?;
            return Ok(json!(rows.iter().map(|row|json!({"id":row.get::<String,_>("id"),"panel_id":row.get::<String,_>("panel_id"),"requester":row.get::<String,_>("requester"),"channel_id":row.get::<Option<String>,_>("channel_id"),"message_id":row.get::<Option<String>,_>("message_id"),"status":row.get::<String,_>("status"),"detail":row.get::<Option<String>,_>("detail")})).collect::<Vec<_>>()));
        }
        let id = args.ticket_id.ok_or_else(|| {
            anyhow::anyhow!("Specify an exact ticket ID from ticket_manage list.")
        })?;
        let row = sqlx::query("SELECT channel_id,status FROM tickets WHERE id=? AND guild_id=?")
            .bind(&id)
            .bind(guild.to_string())
            .fetch_optional(&self.store.pool)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Ticket does not belong to this server."))?;
        if row.get::<String, _>("status") == "closed" {
            return Ok(json!({"id":id,"status":"closed","already_closed":true}));
        }
        let world = World::fetch(self.api.as_ref(), guild).await?;
        let known: Option<String> = row.get("channel_id");
        let targets = world
            .channels
            .iter()
            .filter(|channel| {
                known
                    .as_ref()
                    .is_some_and(|id| channel["id"].as_str() == Some(id.as_str()))
                    || channel["topic"]
                        .as_str()
                        .is_some_and(|topic| topic.ends_with(&format!("ticket {id}")))
            })
            .collect::<Vec<_>>();
        ensure!(
            targets.len() <= 1,
            "More than one channel matches this ticket; inspect exact channels before proceeding."
        );
        let Some(channel) = targets.first() else {
            let confirmed_missing = if let Some(channel) = &known {
                self.channel_presence(&world, channel.parse()?).await? == ChannelPresence::Missing
            } else {
                world.base_permissions()? & ADMIN != 0
            };
            ensure!(
                confirmed_missing,
                "The ticket channel is not visible, so its absence cannot be confirmed. Its record was preserved; restore access before reconciling."
            );
            self.ticket_state(
                &id,
                "closed",
                Some("Owner inspection: channel no longer exists"),
            )
            .await?;
            return Ok(json!({"id":id,"status":"closed","already_absent":true}));
        };
        let channel = discord::id(channel)?;
        match args.operation {
            TicketOperation::Reconcile => {
                let mut transaction = self.store.pool.begin().await?;
                sqlx::query("UPDATE tickets SET channel_id=?,status='open',detail='Owner reconciled existing channel; no creation retried' WHERE id=?").bind(channel.to_string()).bind(&id).execute(&mut *transaction).await?;
                crate::ticket_ops::start_activity(&mut *transaction, &id).await?;
                transaction.commit().await?;
                Ok(
                    json!({"id":id,"status":"open","channel_id":channel.to_string(),"mutations_retried":false}),
                )
            }
            TicketOperation::Close => {
                world.require(Some(channel), VIEW | MANAGE_CHANNELS)?;
                self.ticket_state(&id, "closing", None).await?;
                self.audit_interaction(
                    guild,
                    actor.user,
                    &format!("Close ticket {id} channel {channel}"),
                    "attempting",
                )
                .await?;
                match self
                    .api
                    .call(Method::DELETE, &format!("/channels/{channel}"), None)
                    .await
                {
                    Ok(_) => {
                        self.ticket_state(&id, "closed", None).await?;
                        self.audit_interaction(
                            guild,
                            actor.user,
                            &format!("Close ticket {id}"),
                            "success",
                        )
                        .await?;
                        Ok(json!({"id":id,"status":"closed","channel_id":channel.to_string()}))
                    }
                    Err(error) => {
                        self.ticket_state(&id, "unknown", Some(&error.to_string()))
                            .await?;
                        Err(error)
                    }
                }
            }
            TicketOperation::List => unreachable!(),
        }
    }

    pub async fn panel(&self, actor: Actor, args: TicketPanel) -> Result<Value> {
        actor.require_owner()?;
        let _lock = self.lock.lock().await;
        let guild = actor
            .guild
            .ok_or_else(|| anyhow::anyhow!("Select a server before creating a ticket panel."))?;
        let world = World::fetch(self.api.as_ref(), guild).await?;
        let channel = world.channel_id(&args.channel)?;
        ensure!(
            matches!(world.channel(channel)?["type"].as_u64(), Some(0 | 5)),
            "Ticket panels require a text or announcement channel."
        );
        world.require(Some(channel), VIEW | SEND | EMBED_LINKS)?;
        world.require(None, MANAGE_CHANNELS | MANAGE_ROLES)?;
        let category = if let Some(category) = &args.category {
            world.channel_id(category)?
        } else {
            world.channel(channel)?["parent_id"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Specify a category for private tickets."))?
                .parse()?
        };
        ensure!(
            world.channel(category)?["type"] == 4,
            "The ticket destination must be a category in this server."
        );
        world.require(Some(category), VIEW | MANAGE_CHANNELS | MANAGE_ROLES)?;
        let mut topics = args.topics.clone();
        if topics.is_empty() {
            topics.push("Support".into());
        }
        let max = if matches!(args.style, PanelStyle::Buttons) {
            5
        } else {
            25
        };
        ensure!(
            topics.len() <= max,
            "Too many ticket topics for the selected control style."
        );
        for label in &topics {
            ensure!(
                !label.trim().is_empty() && label.encode_utf16().count() <= 80,
                "Ticket topic labels must contain 1–80 characters."
            );
        }
        let mut roles = Vec::new();
        ensure!(
            args.support_roles.len() <= 20,
            "Specify at most 20 staff roles."
        );
        for role in &args.support_roles {
            let role = world.role_id(role)?;
            ensure!(
                role != guild,
                "The everyone role cannot be a ticket staff role."
            );
            if !roles.contains(&role) {
                roles.push(role);
            }
        }
        let embed = Embed {
            title: Some(args.title),
            description: Some(args.description),
            color: args.classic_embed.then_some(5793266),
            ..Default::default()
        };
        embeds::validate(std::slice::from_ref(&embed))?;
        let message = if let Some(message) = &args.message_id {
            let id = discord::parse_id(message)?;
            let current = self
                .api
                .call(
                    Method::GET,
                    &format!("/channels/{channel}/messages/{id}"),
                    None,
                )
                .await?;
            ensure!(
                current["author"]["id"].as_str() == Some(self.api.bot_id().to_string().as_str()),
                "Only a bot-authored message can become a ticket panel."
            );
            ensure!(
                !args.classic_embed
                    || current["flags"].as_u64().unwrap_or(0) & crate::panels::FLAG == 0,
                "Discord V2 messages cannot be downgraded to classic embeds; use the modern layout"
            );
            Some(id)
        } else {
            None
        };
        let id = uuid::Uuid::new_v4().simple().to_string();
        let config = Config {
            modern_layout: !args.classic_embed,
            category,
            topics: topics.clone(),
            roles,
            name_template: args.name_template.unwrap_or_else(default_name_template),
            welcome_embed: args.welcome_embed,
        };
        validate_name_template(&config.name_template)?;
        if let Some(embed) = &config.welcome_embed {
            embeds::validate(std::slice::from_ref(embed))?;
            if config.modern_layout {
                crate::panels::from_embed(embed, vec![], false)?;
            }
        }
        let controls = controls(&id, &topics, args.style);
        let body = if config.modern_layout {
            crate::panels::from_embed(
                &embed,
                controls.as_array().unwrap().clone(),
                message.is_some(),
            )?
        } else {
            json!({"content":"","embeds":[embed],"components":controls,"allowed_mentions":{"parse":[],"replied_user":false}})
        };
        sqlx::query(
            "INSERT INTO ticket_panels(id,guild_id,channel_id,config,created_by) VALUES(?,?,?,?,?)",
        )
        .bind(&id)
        .bind(guild.to_string())
        .bind(channel.to_string())
        .bind(serde_json::to_string(&config)?)
        .bind(actor.user.to_string())
        .execute(&self.store.pool)
        .await?;
        self.store
            .audit(
                actor,
                &format!("Create interactive ticket panel {id} in channel {channel}"),
                None,
                "attempting",
            )
            .await?;
        let (method, path) = if let Some(message) = message {
            (
                Method::PATCH,
                format!("/channels/{channel}/messages/{message}"),
            )
        } else {
            (Method::POST, format!("/channels/{channel}/messages"))
        };
        let result = self.api.call(method, &path, Some(body)).await;
        let output = match result {
            Ok(output) => output,
            Err(error) => {
                sqlx::query("UPDATE ticket_panels SET status='unknown' WHERE id=?")
                    .bind(&id)
                    .execute(&self.store.pool)
                    .await?;
                self.store
                    .audit(
                        actor,
                        &format!("Ticket panel {id}"),
                        None,
                        &error.to_string(),
                    )
                    .await?;
                return Err(error);
            }
        };
        let message = message.unwrap_or(discord::id(&output)?);
        let mut transaction = self.store.pool.begin().await?;
        sqlx::query("UPDATE ticket_panels SET status='superseded' WHERE guild_id=? AND channel_id=? AND message_id=? AND id<>? AND status='active'")
            .bind(guild.to_string()).bind(channel.to_string()).bind(message.to_string()).bind(&id).execute(&mut *transaction).await?;
        sqlx::query("UPDATE ticket_panels SET message_id=?,status='active' WHERE id=?")
            .bind(message.to_string())
            .bind(&id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        self.store
            .audit(
                actor,
                &format!("Ticket panel {id} message {message}"),
                None,
                "success",
            )
            .await?;
        Ok(
            json!({"panel_id":id,"channel_id":channel.to_string(),"message_id":message.to_string(),"status":"active","interactive":true,"topics":topics}),
        )
    }

    /// This is a narrow, owner-installed public interaction, never an AI administration tool.
    pub async fn interact(
        &self,
        actor: Actor,
        message: u64,
        custom_id: &str,
        values: &[String],
    ) -> Result<String> {
        let _lock = self.lock.lock().await;
        let parts = custom_id.split(':').collect::<Vec<_>>();
        ensure!(
            parts.len() >= 4 && parts[0] == "botai" && parts[1] == "ticket",
            "Invalid ticket control."
        );
        let guild = actor
            .guild
            .ok_or_else(|| anyhow::anyhow!("Tickets can only be used in a server."))?;
        if parts[2] == "claim" {
            ensure!(
                parts.len() == 4 && values.is_empty(),
                "Invalid claim control"
            );
            return crate::ticket_ops::claim(
                &self.store,
                self.api.as_ref(),
                actor,
                message,
                parts[3],
            )
            .await;
        }
        if parts[2] == "close" {
            ensure!(
                parts.len() == 4 && values.is_empty(),
                "Invalid close control."
            );
            return self.close(actor, message, parts[3]).await;
        }
        let panel=sqlx::query("SELECT * FROM ticket_panels WHERE id=? AND guild_id=? AND channel_id=? AND message_id=? AND status='active'")
            .bind(parts[3]).bind(guild.to_string()).bind(actor.channel.to_string()).bind(message.to_string()).fetch_optional(&self.store.pool).await?.ok_or_else(||anyhow::anyhow!("This ticket panel is not active in this channel."))?;
        ensure!(
            is_owner_record(&panel.get::<String, _>("created_by")),
            "This panel was not installed by the owner."
        );
        let config: Config = serde_json::from_str(&panel.get::<String, _>("config"))?;
        let index: usize = match parts[2] {
            "select" => {
                ensure!(
                    parts.len() == 4 && values.len() == 1,
                    "Choose one ticket topic."
                );
                values[0].parse()?
            }
            "open" => {
                ensure!(
                    parts.len() == 5 && values.is_empty(),
                    "Invalid ticket button."
                );
                parts[4].parse()?
            }
            _ => bail!("Unknown ticket control."),
        };
        let topic = config
            .topics
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("Unknown ticket topic."))?;
        if let Some(active)=sqlx::query("SELECT id,channel_id,status FROM tickets WHERE guild_id=? AND requester=? AND status IN ('creating','open','closing','unknown')")
            .bind(guild.to_string()).bind(actor.user.to_string()).fetch_optional(&self.store.pool).await? {
            let channel = active.get::<Option<String>, _>("channel_id");
            // A ticket channel deleted by hand leaves the record open. Only a
            // confirmed unknown-channel response frees the requester; a
            // permission or transient error still refuses the duplicate.
            let deleted = match channel.as_deref().map(str::parse::<u64>) {
                Some(Ok(channel)) if active.get::<String, _>("status") == "open" => {
                    let world = World::fetch(self.api.as_ref(), guild).await?;
                    matches!(
                        self.channel_presence(&world, channel).await,
                        Ok(ChannelPresence::Missing)
                    )
                }
                _ => false,
            };
            if !deleted {
                return Ok(if let Some(channel)=channel {format!("Tu as déjà un ticket : <#{channel}>.")} else {"Ton ticket est en cours de création ou son état doit être vérifié par le propriétaire. Aucun doublon n'a été créé.".into()});
            }
            self.ticket_state(
                &active.get::<String, _>("id"),
                "closed",
                Some("Reconciled: ticket channel no longer exists; no deletion attempted"),
            )
            .await?;
        }
        let recent:i64=sqlx::query_scalar("SELECT COUNT(*) FROM tickets WHERE guild_id=? AND requester=? AND created_at>unixepoch()-60")
            .bind(guild.to_string()).bind(actor.user.to_string()).fetch_one(&self.store.pool).await?;
        ensure!(
            recent == 0,
            "Patiente une minute avant d'ouvrir un autre ticket."
        );
        let world = World::fetch(self.api.as_ref(), guild).await?;
        world.require(None, MANAGE_CHANNELS | MANAGE_ROLES)?;
        world.require(Some(config.category), VIEW | MANAGE_CHANNELS | MANAGE_ROLES)?;
        ensure!(
            world.channel(config.category)?["type"] == 4,
            "The ticket category no longer exists."
        );
        let member = world
            .member(self.api.as_ref(), &actor.user.to_string())
            .await?;
        for role in &config.roles {
            world.role(*role)?;
        }
        let member_bits = VIEW | SEND | HISTORY | EMBED_LINKS;
        let bot_bits = member_bits | MANAGE_CHANNELS | MANAGE_MESSAGES;
        ensure!(
            world.base_permissions()? & bot_bits == bot_bits,
            "The bot lacks permissions needed for private tickets."
        );
        let id = uuid::Uuid::new_v4().simple().to_string();
        let username = member["user"]["username"].as_str().unwrap_or("user");
        let name = ticket_name(&config.name_template, topic, username, actor.user, &id)?;
        let embed = ticket_welcome(&config, topic, username, actor.user)?;
        let controls = vec![
            json!({"type":1,"components":[{"type":2,"style":1,"label":"Prendre en charge","custom_id":format!("botai:ticket:claim:{id}")},{"type":2,"style":4,"label":"Fermer le ticket","custom_id":format!("botai:ticket:close:{id}")} ]}),
        ];
        let welcome_body = if config.modern_layout {
            crate::panels::from_embed(&embed, controls, false)?
        } else {
            json!({"embeds":[embed],"components":controls,"allowed_mentions":{"parse":[]}})
        };

        let mut overwrites = vec![
            json!({"id":guild.to_string(),"type":0,"deny":VIEW.to_string(),"allow":"0"}),
            json!({"id":self.api.bot_id().to_string(),"type":1,"allow":bot_bits.to_string(),"deny":"0"}),
            json!({"id":actor.user.to_string(),"type":1,"allow":member_bits.to_string(),"deny":"0"}),
        ];
        for owner in owner_ids()
            .iter()
            .copied()
            .filter(|id| *id != actor.user && *id != self.api.bot_id())
        {
            match world.member(self.api.as_ref(),&owner.to_string()).await {
                Ok(_)=>overwrites.push(json!({"id":owner.to_string(),"type":1,"allow":member_bits.to_string(),"deny":"0"})),
                Err(error) if error.downcast_ref::<DiscordHttpError>().is_some_and(|error|error.status==404 && error.code==Some(10007))=>{},
                Err(error)=>return Err(error),
            }
        }
        for role in &config.roles {
            overwrites.push(
                json!({"id":role.to_string(),"type":0,"allow":member_bits.to_string(),"deny":"0"}),
            );
        }
        sqlx::query("INSERT INTO tickets(id,panel_id,guild_id,requester) VALUES(?,?,?,?)")
            .bind(&id)
            .bind(parts[3])
            .bind(guild.to_string())
            .bind(actor.user.to_string())
            .execute(&self.store.pool)
            .await?;
        self.audit_interaction(
            guild,
            actor.user,
            &format!(
                "Open ticket {id}; category {}; panel {}; topic index {index}",
                config.category, parts[3]
            ),
            "attempting",
        )
        .await?;
        let result=self.api.call(Method::POST,&format!("/guilds/{guild}/channels"),Some(json!({"name":name,"type":0,"parent_id":config.category.to_string(),"topic":format!("Support: {topic} | requester {} | ticket {id}",actor.user),"permission_overwrites":overwrites}))).await;
        let channel = match result.and_then(|result| discord::id(&result)) {
            Ok(channel) => channel,
            Err(error) => {
                self.ticket_state(&id, "unknown", Some(&error.to_string()))
                    .await?;
                return Err(error);
            }
        };
        let mut transaction = self.store.pool.begin().await?;
        sqlx::query("UPDATE tickets SET channel_id=?,status='open' WHERE id=?")
            .bind(channel.to_string())
            .bind(&id)
            .execute(&mut *transaction)
            .await?;
        crate::ticket_ops::start_activity(&mut *transaction, &id).await?;
        transaction.commit().await?;
        let welcome = self
            .api
            .call(
                Method::POST,
                &format!("/channels/{channel}/messages"),
                Some(welcome_body),
            )
            .await;
        match welcome {
            Ok(welcome) => {
                let message = discord::id(&welcome)?;
                sqlx::query("UPDATE tickets SET message_id=? WHERE id=?")
                    .bind(message.to_string())
                    .bind(&id)
                    .execute(&self.store.pool)
                    .await?;
            }
            Err(error) => {
                self.ticket_state(&id, "open", Some(&error.to_string()))
                    .await?;
                return Ok(format!(
                    "Ticket créé : <#{channel}>. Le message de fermeture n'a pas pu être envoyé ; le propriétaire peut gérer ce salon."
                ));
            }
        }
        self.audit_interaction(
            guild,
            actor.user,
            &format!("Open ticket {id} in {channel}"),
            "success",
        )
        .await?;
        Ok(format!("Ton ticket privé est prêt : <#{channel}>."))
    }

    async fn close(&self, actor: Actor, message: u64, id: &str) -> Result<String> {
        let guild = actor.guild.expect("checked by interact");
        let ticket=sqlx::query("SELECT t.requester,p.config FROM tickets t JOIN ticket_panels p ON p.id=t.panel_id WHERE t.id=? AND t.guild_id=? AND t.channel_id=? AND t.message_id=? AND t.status='open'")
            .bind(id).bind(guild.to_string()).bind(actor.channel.to_string()).bind(message.to_string()).fetch_optional(&self.store.pool).await?.ok_or_else(||anyhow::anyhow!("Ce ticket n'est plus ouvert ou ce bouton n'est pas valide."))?;
        let config: Config = serde_json::from_str(&ticket.get::<String, _>("config"))?;
        let world = World::fetch(self.api.as_ref(), guild).await?;
        let member = world
            .member(self.api.as_ref(), &actor.user.to_string())
            .await?;
        // Includes the server owner and roles such as @everyone that every
        // member holds without listing them.
        let admin = world.is_owner(actor.user) || world.member_permissions(&member)? & ADMIN != 0;
        let staff = config.roles.iter().any(|role| {
            member["roles"].as_array().is_some_and(|roles| {
                roles
                    .iter()
                    .any(|value| value.as_str() == Some(role.to_string().as_str()))
            })
        });
        ensure!(
            actor.is_owner()
                || actor.user.to_string() == ticket.get::<String, _>("requester")
                || admin
                || staff,
            "Seul l'auteur du ticket, le propriétaire ou le support peut le fermer."
        );
        world.require(Some(actor.channel), VIEW | MANAGE_CHANNELS)?;
        self.ticket_state(id, "closing", None).await?;
        self.audit_interaction(
            guild,
            actor.user,
            &format!("Close ticket {id} channel {}", actor.channel),
            "attempting",
        )
        .await?;
        match self
            .api
            .call(
                Method::DELETE,
                &format!("/channels/{}", actor.channel),
                None,
            )
            .await
        {
            Ok(_) => {
                self.ticket_state(id, "closed", None).await?;
                self.audit_interaction(guild, actor.user, &format!("Close ticket {id}"), "success")
                    .await?;
                Ok("Ticket fermé.".into())
            }
            Err(error) => {
                self.ticket_state(id, "unknown", Some(&error.to_string()))
                    .await?;
                Err(error)
            }
        }
    }
    async fn ticket_state(&self, id: &str, status: &str, detail: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE tickets SET status=?,detail=? WHERE id=?")
            .bind(status)
            .bind(detail)
            .bind(id)
            .execute(&self.store.pool)
            .await?;
        Ok(())
    }
    async fn audit_interaction(
        &self,
        guild: u64,
        requester: u64,
        action: &str,
        outcome: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO audit(requester,guild_id,action,outcome) VALUES(?,?,?,?)")
            .bind(requester.to_string())
            .bind(guild.to_string())
            .bind(format!("Owner-installed ticket handler: {action}"))
            .bind(outcome)
            .execute(&self.store.pool)
            .await?;
        Ok(())
    }
}

fn default_name_template() -> String {
    "ticket-{user_id}-{short_id}".into()
}
fn default_welcome() -> Embed {
    Embed {
        title: Some("{type_of_ticket}".into()),
        description: Some(
            "Explique ton problème ici. Le propriétaire ou l'équipe de support te répondra.".into(),
        ),
        ..Default::default()
    }
}
fn ticket_welcome(config: &Config, topic: &str, username: &str, user: u64) -> Result<Embed> {
    let mut embed = config.welcome_embed.clone().unwrap_or_else(default_welcome);
    if embed.title.is_none() {
        embed.title = Some(topic.into());
    }
    let username = crate::welcome::escape_username(username);
    let render = |text: &mut String| {
        for (key, value) in [
            ("{type_of_ticket}", topic),
            ("{topic}", topic),
            ("{username}", &username),
            ("{user_id}", &user.to_string()),
        ] {
            *text = text.replace(key, value);
        }
    };
    if let Some(text) = &mut embed.title {
        render(text);
    }
    if let Some(text) = &mut embed.description {
        render(text);
    }
    if let Some(footer) = &mut embed.footer {
        render(&mut footer.text);
    }
    if let Some(author) = &mut embed.author {
        render(&mut author.name);
    }
    for field in &mut embed.fields {
        render(&mut field.name);
        render(&mut field.value);
    }
    embeds::validate(std::slice::from_ref(&embed))?;
    Ok(embed)
}
fn validate_name_template(template: &str) -> Result<()> {
    ensure!(
        !template.trim().is_empty()
            && template.len() <= 200
            && !template.chars().any(char::is_control),
        "Ticket name template must contain 1–200 bytes without control characters."
    );
    let mut literal = template.to_owned();
    for key in [
        "{type_of_ticket}",
        "{topic}",
        "{username}",
        "{user_id}",
        "{short_id}",
    ] {
        literal = literal.replace(key, "");
    }
    ensure!(
        !literal.contains(['{', '}']),
        "Unknown ticket name placeholder. Use {{type_of_ticket}}, {{username}}, {{user_id}}, or {{short_id}}."
    );
    ensure!(
        literal != template,
        "Include at least one ticket name placeholder."
    );
    Ok(())
}
fn ticket_name(
    template: &str,
    topic: &str,
    username: &str,
    user: u64,
    ticket: &str,
) -> Result<String> {
    validate_name_template(template)?;
    let slug = |text: &str| {
        let mut output = String::new();
        for c in text.chars().flat_map(char::to_lowercase) {
            if c.is_alphanumeric() || c == '_' {
                output.push(c);
            } else if !output.is_empty() && !output.ends_with('-') {
                output.push('-');
            }
        }
        output.trim_matches('-').to_owned()
    };
    let topic = slug(topic);
    let username = slug(username);
    let mut name = template.to_owned();
    for (key, value) in [
        (
            "{type_of_ticket}",
            if topic.is_empty() {
                "support".into()
            } else {
                topic.clone()
            },
        ),
        (
            "{topic}",
            if topic.is_empty() {
                "support".into()
            } else {
                topic
            },
        ),
        (
            "{username}",
            if username.is_empty() {
                user.to_string()
            } else {
                username
            },
        ),
        ("{user_id}", user.to_string()),
        ("{short_id}", ticket.chars().take(6).collect()),
    ] {
        name = name.replace(key, &value);
    }
    let name = slug(&name).chars().take(100).collect::<String>();
    ensure!(
        !name.is_empty(),
        "Ticket name template produced an empty channel name."
    );
    Ok(name)
}
fn controls(id: &str, topics: &[String], style: PanelStyle) -> Value {
    let components=match style {
        PanelStyle::Select=>vec![json!({"type":3,"custom_id":format!("botai:ticket:select:{id}"),"placeholder":"Choisis le sujet de ta demande","min_values":1,"max_values":1,"options":topics.iter().enumerate().map(|(index,label)|json!({"label":label,"value":index.to_string()})).collect::<Vec<_>>()})],
        PanelStyle::Buttons=>topics.iter().enumerate().map(|(index,label)|json!({"type":2,"style":1,"label":label,"custom_id":format!("botai:ticket:open:{id}:{index}")})).collect(),
    };
    json!([{"type":1,"components":components}])
}

#[cfg(test)]
mod tests;
