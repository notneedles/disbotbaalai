use crate::{
    discord::{self, DiscordApi, EMBED_LINKS, SEND, VIEW, World},
    embeds::{self, Embed, EmbedImage},
    security::Actor,
    store::Store,
};
use anyhow::{Result, ensure};
use poise::serenity_prelude as serenity;
use reqwest::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock};

const LEGACY_GUILD: u64 = 1550962852637057114;
const LEGACY_CHANNEL: u64 = 1550964255342198804;

#[derive(Clone, Deserialize, Serialize)]
pub struct WelcomeConfig {
    pub enabled: bool,
    pub channel: String,
    pub title: String,
    pub description: String,
    pub color: u32,
    pub mention_member: bool,
}
impl Default for WelcomeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            channel: String::new(),
            title: "👋 Bienvenue !".into(),
            description: "**{username}** vient de nous rejoindre{member_count_sentence}".into(),
            color: 10181046,
            mention_member: true,
        }
    }
}
impl WelcomeConfig {
    fn legacy(guild: u64) -> Option<Self> {
        (guild == LEGACY_GUILD).then(|| Self {
            channel: LEGACY_CHANNEL.to_string(),
            title: "👋 Bienvenue sur Astral Searcher".into(),
            description: "**{username}** vient de nous rejoindre{member_count_sentence}\n\nOuvre un ticket dans <#1550964276016185466> si tu as besoin d'aide, on se fera un plaisir de t'aider.".into(),
            ..Self::default()
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigureWelcome {
    pub guild: Option<String>,
    /// Omit all settings to inspect. A channel ID, mention or unambiguous name.
    pub channel: Option<String>,
    pub enabled: Option<bool>,
    pub title: Option<String>,
    /// Placeholders: {username}, {mention}, {count}, {member_count_sentence}.
    /// Prefer the sentence placeholder: unknown counts are omitted, never zero.
    pub description: Option<String>,
    pub color: Option<u32>,
    pub mention_member: Option<bool>,
}

pub struct MemberJoin {
    pub guild: u64,
    pub user: u64,
    pub username: String,
    pub avatar: String,
    pub joined_at: String,
    pub cached_count: Option<u64>,
}

/// CacheRef stays entirely in this synchronous function. Only owned data can
/// enter an async branch, including when the guild is absent from the cache.
pub fn cached_member_count(cache: &serenity::Cache, guild: serenity::GuildId) -> Option<u64> {
    cache
        .guild(guild)
        .map(|guild| guild.member_count)
        .filter(|count| *count > 0)
}

static COUNT_SNAPSHOT_LOCK: Mutex<()> = Mutex::new(());
pub fn count_snapshot(cache: &serenity::Cache) -> Value {
    let guilds = cache
        .guilds()
        .into_iter()
        .filter_map(|guild| {
            cached_member_count(cache, guild)
                .map(|count| json!({"guild_id":guild.to_string(),"member_count":count}))
        })
        .collect::<Vec<_>>();
    json!({"version":env!("CARGO_PKG_VERSION"),"source":"gateway_cache","observed_at":serenity::Timestamp::now().to_string(),"guilds":guilds})
}
/// Local diagnostics contain totals only. Never retain a cache or file lock in
/// the async event handler, and never use a saved snapshot as a live counter.
pub fn write_count_snapshot(cache: &serenity::Cache) -> Result<()> {
    let _guard = COUNT_SNAPSHOT_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("Member-count diagnostic lock unavailable"))?;
    let snapshot = count_snapshot(cache);
    let temporary = "/tmp/botai-member-counts.tmp";
    std::fs::write(temporary, serde_json::to_vec(&snapshot)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(temporary, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(temporary, "/tmp/botai-member-counts.json")?;
    Ok(())
}

#[derive(Clone, Copy)]
enum Count {
    Exact(u64),
    Approximate(u64),
    Unknown,
}
impl Count {
    fn number(self) -> String {
        match self {
            Self::Exact(n) => n.to_string(),
            Self::Approximate(n) => format!("environ {n}"),
            Self::Unknown => "?".into(),
        }
    }
    fn sentence(self) -> String {
        match self {
            Self::Exact(n) => format!(" — nous sommes maintenant **{n}** membres !"),
            Self::Approximate(n) => format!(" — nous sommes environ **{n}** membres !"),
            Self::Unknown => " !".into(),
        }
    }
    fn diagnostic(self) -> Value {
        match self {
            Self::Exact(n) => json!({"value":n,"source":"gateway_cache","approximate":false}),
            Self::Approximate(n) => json!({"value":n,"source":"discord_rest","approximate":true}),
            Self::Unknown => json!({"value":null,"source":"unavailable","approximate":null}),
        }
    }
}
pub(crate) fn escape_username(username: &str) -> String {
    username
        .chars()
        .flat_map(|c| {
            if matches!(c, '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '[' | ']') {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect()
}
fn template(text: &str, member: &MemberJoin, count: Count) -> String {
    // Substitute in a single pass so a username containing a placeholder is data.
    let mut output = String::new();
    let mut rest = text;
    while let Some(index) = rest.find('{') {
        output.push_str(&rest[..index]);
        rest = &rest[index..];
        let Some(end) = rest.find('}') else {
            output.push_str(rest);
            return output;
        };
        let value = match &rest[..=end] {
            "{username}" => escape_username(&member.username),
            "{mention}" => format!("<@{}>", member.user),
            "{count}" => count.number(),
            "{member_count_sentence}" => count.sentence(),
            other => other.to_owned(),
        };
        output.push_str(&value);
        rest = &rest[end + 1..];
    }
    output.push_str(rest);
    output
}
fn render(config: &WelcomeConfig, member: &MemberJoin, count: Count) -> Result<Value> {
    let embed = Embed {
        title: Some(template(&config.title, member, count)),
        description: Some(template(&config.description, member, count)),
        color: Some(config.color),
        thumbnail: Some(EmbedImage {
            url: member.avatar.clone(),
        }),
        ..Embed::default()
    };
    embeds::validate(std::slice::from_ref(&embed))?;
    Ok(
        json!({"content":if config.mention_member {format!("<@{}>",member.user)} else {String::new()},
        "embeds":[embed],"allowed_mentions":{"parse":[],"users":if config.mention_member {vec![member.user.to_string()]} else {vec![]},"replied_user":false}}),
    )
}
fn validate_config(config: &WelcomeConfig) -> Result<()> {
    for text in [&config.title, &config.description] {
        let mut literal = text.to_owned();
        for token in [
            "{username}",
            "{mention}",
            "{count}",
            "{member_count_sentence}",
        ] {
            literal = literal.replace(token, "");
        }
        ensure!(
            !literal.contains(['{', '}']),
            "Unknown welcome placeholder. Use username, mention, count or member_count_sentence."
        );
    }
    let sample = MemberJoin {
        guild: 1,
        user: 1,
        username: "x".repeat(128),
        avatar: "https://cdn.discordapp.com/embed/avatars/0.png".into(),
        joined_at: "validation".into(),
        cached_count: None,
    };
    for count in [
        Count::Exact(u64::MAX),
        Count::Approximate(u64::MAX),
        Count::Unknown,
    ] {
        render(config, &sample, count)?;
    }
    Ok(())
}

pub struct WelcomeService {
    store: Store,
    api: Arc<dyn DiscordApi>,
    secrets: Vec<String>,
    cache: OnceLock<Arc<serenity::Cache>>,
}
impl WelcomeService {
    pub fn new(store: Store, api: Arc<dyn DiscordApi>) -> Self {
        Self {
            store,
            api,
            secrets: vec![],
            cache: OnceLock::new(),
        }
    }
    pub fn with_secrets(mut self, secrets: Vec<String>) -> Self {
        self.secrets = secrets;
        self
    }
    fn clean(&self, text: &str) -> String {
        crate::config::redact(text, &self.secrets)
    }
    pub fn attach_cache(&self, cache: Arc<serenity::Cache>) {
        let _ = self.cache.set(cache);
    }
    async fn config(&self, guild: u64) -> Result<Option<WelcomeConfig>> {
        let stored: Option<String> =
            sqlx::query_scalar("SELECT config FROM welcome_configs WHERE guild_id=?")
                .bind(guild.to_string())
                .fetch_optional(&self.store.pool)
                .await?;
        match stored {
            Some(text) => Ok(Some(serde_json::from_str(&text)?)),
            None => Ok(WelcomeConfig::legacy(guild)),
        }
    }
    pub async fn configure(&self, actor: Actor, args: ConfigureWelcome) -> Result<Value> {
        actor.require_owner()?;
        let guild = args
            .guild
            .as_deref()
            .map(discord::parse_id)
            .transpose()?
            .or(actor.guild)
            .ok_or_else(|| {
                anyhow::anyhow!("Select or specify a server before configuring welcomes in DMs.")
            })?;
        let world = World::fetch(self.api.as_ref(), guild).await?;
        let existing = self.config(guild).await?;
        let changed = args.channel.is_some()
            || args.enabled.is_some()
            || args.title.is_some()
            || args.description.is_some()
            || args.color.is_some()
            || args.mention_member.is_some();
        if !changed {
            let deliveries:Vec<(String,Option<String>)>=sqlx::query_as("SELECT status,detail FROM welcome_deliveries WHERE guild_id=? ORDER BY created_at DESC,rowid DESC LIMIT 5").bind(guild.to_string()).fetch_all(&self.store.pool).await?;
            let count = self.resolve_count(guild, None).await;
            let preview_member = MemberJoin {
                guild,
                user: actor.user,
                username: "nouveau_membre".into(),
                avatar: "https://cdn.discordapp.com/embed/avatars/0.png".into(),
                joined_at: "preview-only".into(),
                cached_count: None,
            };
            let preview = existing
                .as_ref()
                .map(|config| render(config, &preview_member, count))
                .transpose()?;
            return Ok(
                json!({"guild_id":guild.to_string(),"config":existing,"recent_deliveries":deliveries,"member_count":count.diagnostic(),"preview":preview,"preview_sent":false,"placeholders":["{username}","{mention}","{count}","{member_count_sentence}"]}),
            );
        }
        let mut config = existing.unwrap_or_default();
        if let Some(channel) = args.channel {
            config.channel = world.channel_id(&channel)?.to_string();
        }
        if let Some(enabled) = args.enabled {
            config.enabled = enabled;
        }
        if let Some(title) = args.title {
            config.title = title;
        }
        if let Some(description) = args.description {
            config.description = description;
        }
        if let Some(color) = args.color {
            config.color = color;
        }
        if let Some(mention) = args.mention_member {
            config.mention_member = mention;
        }
        if config.channel.is_empty() && world.channel(actor.channel).is_ok() {
            config.channel = actor.channel.to_string();
        }
        config.title = self.clean(&config.title);
        config.description = self.clean(&config.description);
        validate_config(&config)?;
        if config.enabled {
            check_channel(&world, discord::parse_id(&config.channel)?)?;
        }
        sqlx::query("INSERT INTO welcome_configs(guild_id,config,updated_by) VALUES(?,?,?) ON CONFLICT(guild_id) DO UPDATE SET config=excluded.config,updated_by=excluded.updated_by,updated_at=unixepoch()")
            .bind(guild.to_string()).bind(serde_json::to_string(&config)?).bind(actor.user.to_string()).execute(&self.store.pool).await?;
        self.store
            .audit(
                Actor {
                    guild: Some(guild),
                    ..actor
                },
                "configure member welcome",
                None,
                "saved",
            )
            .await?;
        Ok(
            json!({"guild_id":guild.to_string(),"config":config,"saved":true,"notice":"Applies to future member joins. No welcome message was sent now."}),
        )
    }
    pub async fn member_join(&self, member: MemberJoin) -> Result<()> {
        let Some(config) = self
            .config(member.guild)
            .await?
            .filter(|config| config.enabled)
        else {
            return Ok(());
        };
        ensure!(
            member.user > 0 && !member.joined_at.is_empty(),
            "Invalid member-join identity."
        );
        let claim=sqlx::query("INSERT OR IGNORE INTO welcome_deliveries(guild_id,member_id,joined_at,status) VALUES(?,?,?,'preparing')")
            .bind(member.guild.to_string()).bind(member.user.to_string()).bind(&member.joined_at).execute(&self.store.pool).await?;
        if claim.rows_affected() == 0 {
            return Ok(());
        }
        let result = self.deliver(&config, &member).await;
        let (state, message, detail) = match &result {
            Ok(id) => ("sent", Some(id.to_string()), None),
            Err(error) => (
                "failed_or_unknown",
                None,
                Some(format!(
                    "{}. No automatic resend was attempted.",
                    self.clean(&error.to_string())
                        .chars()
                        .take(1500)
                        .collect::<String>()
                )),
            ),
        };
        sqlx::query("UPDATE welcome_deliveries SET status=?,message_id=?,detail=? WHERE guild_id=? AND member_id=? AND joined_at=?")
            .bind(state).bind(message).bind(detail).bind(member.guild.to_string()).bind(member.user.to_string()).bind(&member.joined_at).execute(&self.store.pool).await?;
        result.map(|_| ())
    }
    async fn deliver(&self, config: &WelcomeConfig, member: &MemberJoin) -> Result<u64> {
        let world = World::fetch(self.api.as_ref(), member.guild).await?;
        check_channel(&world, discord::parse_id(&config.channel)?)?;
        let count = self.resolve_count(member.guild, member.cached_count).await;
        let body = render(config, member, count)?;
        let response = self
            .api
            .call(
                Method::POST,
                &format!("/channels/{}/messages", config.channel),
                Some(body),
            )
            .await?;
        discord::id(&response)
    }
    async fn resolve_count(&self, guild: u64, preferred: Option<u64>) -> Count {
        let cached = preferred.filter(|n| *n > 0).or_else(|| {
            self.cache
                .get()
                .and_then(|cache| cached_member_count(cache, serenity::GuildId::new(guild)))
        });
        if let Some(count) = cached {
            Count::Exact(count)
        } else {
            // Optional count lookup is read-only; missing data never invents a number.
            match self
                .api
                .call(
                    Method::GET,
                    &format!("/guilds/{guild}?with_counts=true"),
                    None,
                )
                .await
            {
                Ok(data) if discord::id(&data).ok() == Some(guild) => {
                    data["approximate_member_count"]
                        .as_u64()
                        .filter(|n| *n > 0)
                        .map(Count::Approximate)
                        .unwrap_or(Count::Unknown)
                }
                _ => Count::Unknown,
            }
        }
    }
}
fn check_channel(world: &World, channel: u64) -> Result<()> {
    ensure!(
        matches!(world.channel(channel)?["type"].as_u64(), Some(0 | 5)),
        "Welcome messages require a text or announcement channel in this server."
    );
    world.require(Some(channel), VIEW | SEND | EMBED_LINKS)
}

#[cfg(test)]
mod tests;
