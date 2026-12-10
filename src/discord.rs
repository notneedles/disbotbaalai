use anyhow::{Result, bail, ensure};
use async_trait::async_trait;
use reqwest::{Client, Method, redirect::Policy};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
mod errors;
pub use errors::{DiscordHttpError, DiscordNotSent};

#[async_trait]
pub trait DiscordApi: Send + Sync {
    fn bot_id(&self) -> u64;
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value>;
    /// Like `call`, with a reason shown in the server's audit log.
    async fn call_with_reason(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        reason: &str,
    ) -> Result<Value> {
        let _ = reason;
        self.call(method, path, body).await
    }
    /// Downloads a file from Discord's CDN, without the bot token.
    async fn cdn_file(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>> {
        crate::images::download(url, max_bytes).await
    }
}

pub struct DiscordRest {
    client: Client,
    token: String,
    bot_id: AtomicU64,
    next_request: Mutex<Instant>,
    endpoint: String,
    pacing: Duration,
    budget: Duration,
}
impl DiscordRest {
    pub fn new(token: String) -> Result<Self> {
        Self::with_endpoint(
            token,
            "https://discord.com/api/v10",
            Duration::from_secs(30),
            Duration::from_millis(200),
        )
    }
    fn with_endpoint(
        token: String,
        endpoint: &str,
        timeout: Duration,
        pacing: Duration,
    ) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .timeout(timeout)
                .redirect(Policy::none())
                .retry(reqwest::retry::never())
                .build()?,
            token,
            bot_id: AtomicU64::new(0),
            next_request: Mutex::new(Instant::now()),
            endpoint: endpoint.trim_end_matches('/').into(),
            pacing,
            budget: Duration::from_secs(90),
        })
    }
    pub fn set_bot_id(&self, id: u64) {
        self.bot_id.store(id, Ordering::Relaxed);
    }
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        reason: Option<&str>,
        sent: &AtomicBool,
    ) -> Result<Value> {
        ensure!(
            self.bot_id() != 0,
            DiscordNotSent::new("Discord connection is not ready.")
        );
        // One shared gate also covers global limits. Hold it until headers/body
        // have been processed, so concurrent calls cannot pass a new cooldown.
        let mut next = self.next_request.lock().await;
        // Every error before `sent` is set, or after only 429 rejections, is a
        // `DiscordNotSent`: Discord applies nothing when it answers 429.
        for attempt in 0..3 {
            let wait = next.saturating_duration_since(Instant::now());
            ensure!(
                wait <= Duration::from_secs(60),
                DiscordNotSent::new(format!(
                    "Discord rate limit requires waiting {:.1} seconds. No request was sent or retried before the cooldown.",
                    wait.as_secs_f64()
                ))
            );
            tokio::time::sleep_until(tokio::time::Instant::from_std(*next)).await;
            *next = Instant::now() + self.pacing;
            let mut authorization =
                reqwest::header::HeaderValue::from_str(&format!("Bot {}", self.token))?;
            authorization.set_sensitive(true);
            let mut request = self
                .client
                .request(method.clone(), format!("{}{path}", self.endpoint))
                .header("Authorization", authorization)
                .header(
                    "User-Agent",
                    "DiscordBot (https://github.com/serenity-rs/poise, 0.1.0)",
                );
            if let Some(body) = &body {
                request = request.json(body);
            }
            if let Some(reason) = reason {
                request = request.header("X-Audit-Log-Reason", audit_reason(reason));
            }
            // Only an explicit 429 is known to have rejected this request.
            // Transport errors, malformed success bodies and 5xx are never retried.
            sent.store(true, Ordering::Relaxed);
            let response=request.send().await.map_err(|_|anyhow::anyhow!("Discord request failed or timed out; the outcome may be unknown. Inspect the server before retrying."))?;
            let status = response.status();
            let retry = header_seconds(response.headers(), "retry-after");
            let reset = header_seconds(response.headers(), "x-ratelimit-reset-after");
            if response
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|value| value.to_str().ok())
                == Some("0")
            {
                *next = Instant::now()
                    + reset.unwrap_or(Duration::from_secs(5))
                    + Duration::from_millis(50);
            }
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                // Install a conservative gate even if the body is unreadable.
                *next = Instant::now()
                    + retry.or(reset).unwrap_or(Duration::from_secs(5))
                    + Duration::from_millis(50);
                // Proxies can answer 429 with an HTML or empty body; the
                // Retry-After header alone is then enough to retry.
                let data = read_json(response, 16000).await.unwrap_or_default();
                let body_wait = data["retry_after"].as_f64().and_then(valid_seconds);
                let delay = [retry, reset, body_wait].into_iter().flatten().max();
                let Some(delay) = delay else {
                    bail!(DiscordNotSent::new(
                        "Discord returned HTTP 429 without a valid retry delay. Nothing was automatically retried."
                    ));
                };
                *next = Instant::now() + delay + Duration::from_millis(50);
                ensure!(
                    attempt < 2,
                    DiscordNotSent::new(
                        "Discord returned HTTP 429 after three attempts. The rejected request was not applied; processing stopped."
                    )
                );
                ensure!(
                    delay <= Duration::from_secs(60),
                    DiscordNotSent::new(format!(
                        "Discord returned HTTP 429 and requires {:.1} seconds of cooldown. Processing stopped without retrying early.",
                        delay.as_secs_f64()
                    ))
                );
                tracing::warn!(
                    attempt = attempt + 1,
                    wait_seconds = delay.as_secs_f64(),
                    global = data["global"].as_bool().unwrap_or(false),
                    "Discord rate limit rejected the request; waiting before bounded retry"
                );
                continue;
            }
            if !status.is_success() {
                let data = read_json(response, 16000).await.unwrap_or_default();
                let error = DiscordHttpError::new(
                    status.as_u16(),
                    method.clone(),
                    path,
                    &data,
                    std::slice::from_ref(&self.token),
                );
                tracing::warn!(method=%error.method,route=%error.route,http_status=error.status,discord_code=error.code,"Discord API request rejected");
                return Err(error.into());
            }
            if status == reqwest::StatusCode::NO_CONTENT {
                return Ok(json!({"success":true}));
            }
            return read_json(response, 2_000_000).await;
        }
        unreachable!("the third rejected attempt returns an error")
    }
}

#[async_trait]
impl DiscordApi for DiscordRest {
    fn bot_id(&self) -> u64 {
        self.bot_id.load(Ordering::Relaxed)
    }
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        self.bounded(method, path, body, None).await
    }
    async fn call_with_reason(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        reason: &str,
    ) -> Result<Value> {
        self.bounded(method, path, body, Some(reason)).await
    }
}
impl DiscordRest {
    async fn bounded(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        reason: Option<&str>,
    ) -> Result<Value> {
        // The budget also covers the shared queue and cooldowns, so only report
        // an unknown outcome once a request may actually have reached Discord.
        let sent = AtomicBool::new(false);
        tokio::time::timeout(self.budget,self.request(method,path,body,reason,&sent)).await
            .map_err(|_|if sent.load(Ordering::Relaxed){anyhow::anyhow!("Discord request exceeded its time budget; the outcome may be unknown. No uncertain request was retried.")}else{DiscordNotSent::budget().into()})?
    }
}

/// Discord reads the audit-log reason header as URL-encoded UTF-8.
fn audit_reason(reason: &str) -> String {
    let mut encoded = String::new();
    for byte in reason.chars().take(300).collect::<String>().bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn valid_seconds(seconds: f64) -> Option<Duration> {
    (seconds.is_finite() && (0.0..=86400.0).contains(&seconds))
        .then(|| Duration::from_secs_f64(seconds))
}
fn header_seconds(headers: &reqwest::header::HeaderMap, name: &str) -> Option<Duration> {
    headers
        .get(name)?
        .to_str()
        .ok()?
        .parse()
        .ok()
        .and_then(valid_seconds)
}

#[cfg(test)]
mod tests;

pub async fn read_json(mut response: reqwest::Response, max: usize) -> Result<Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("Could not read API response."))?
    {
        ensure!(
            bytes.len() + chunk.len() <= max,
            "API response exceeded the size limit."
        );
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("API returned invalid JSON."))
}

/// Never expose webhook credentials or transport sessions through model tools.
pub fn sanitize_data(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if object
                .get("key")
                .and_then(Value::as_str)
                .is_some_and(|key| {
                    matches!(
                        key,
                        "token" | "access_token" | "refresh_token" | "session_id"
                    )
                })
            {
                object.remove("new_value");
                object.remove("old_value");
                object.insert("redacted".into(), json!(true));
            }
            for key in [
                "token",
                "access_token",
                "refresh_token",
                "session_id",
                "webhook_url",
            ] {
                object.remove(key);
            }
            if object
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(|url| url.contains("/webhooks/"))
            {
                object.remove("url");
            }
            for value in object.values_mut() {
                sanitize_data(value);
            }
        }
        Value::Array(values) => {
            for value in values {
                sanitize_data(value);
            }
        }
        Value::String(text) => *text = crate::config::redact_webhooks(text),
        _ => {}
    }
}

pub const KICK_MEMBERS: u64 = 1 << 1;
pub const BAN_MEMBERS: u64 = 1 << 2;
pub const ADMIN: u64 = 1 << 3;
pub const MANAGE_CHANNELS: u64 = 1 << 4;
pub const MANAGE_GUILD: u64 = 1 << 5;
pub const MANAGE_ROLES: u64 = 1 << 28;
pub const VIEW: u64 = 1 << 10;
pub const SEND: u64 = 1 << 11;
pub const SEND_TTS_MESSAGES: u64 = 1 << 12;
pub const EMBED_LINKS: u64 = 1 << 14;
pub const ATTACH_FILES: u64 = 1 << 15;
pub const MENTION_EVERYONE: u64 = 1 << 17;
pub const HISTORY: u64 = 1 << 16;
pub const MANAGE_MESSAGES: u64 = 1 << 13;
pub const CHANGE_NICKNAME: u64 = 1 << 26;
pub const MANAGE_NICKNAMES: u64 = 1 << 27;
pub const MODERATE_MEMBERS: u64 = 1 << 40;

#[derive(Clone)]
pub struct World {
    pub id: u64,
    pub guild: Value,
    pub roles: Vec<Value>,
    pub channels: Vec<Value>,
    pub me: Value,
    pub bot: u64,
}
impl World {
    pub async fn fetch(api: &dyn DiscordApi, guild: u64) -> Result<Self> {
        ensure!(guild != 0, "Select a server first.");
        let guild_path = format!("/guilds/{guild}");
        let roles_path = format!("/guilds/{guild}/roles");
        let channels_path = format!("/guilds/{guild}/channels");
        let me_path = format!("/guilds/{guild}/members/{}", api.bot_id());
        let (info, roles, channels, me) = tokio::try_join!(
            api.call(Method::GET, &guild_path, None),
            api.call(Method::GET, &roles_path, None),
            api.call(Method::GET, &channels_path, None),
            api.call(Method::GET, &me_path, None),
        )?;
        Ok(Self {
            id: guild,
            guild: info,
            roles: array(roles)?,
            channels: array(channels)?,
            me,
            bot: api.bot_id(),
        })
    }
    pub fn base_permissions(&self) -> Result<u64> {
        self.member_permissions(&self.me)
    }
    /// Server-wide permissions of any member, as Discord computes them: the
    /// server owner and administrators hold every permission.
    pub fn member_permissions(&self, member: &Value) -> Result<u64> {
        if member["user"]["id"]
            .as_str()
            .is_some_and(|user| self.guild["owner_id"].as_str() == Some(user))
        {
            return Ok(u64::MAX);
        }
        let mut permissions = 0;
        for role in &self.roles {
            if id(role)? == self.id || has_role(member, id(role)?) {
                permissions |= bits(&role["permissions"])?;
            }
        }
        Ok(if permissions & ADMIN != 0 {
            u64::MAX
        } else {
            permissions
        })
    }
    pub fn is_owner(&self, user: u64) -> bool {
        self.guild["owner_id"].as_str() == Some(user.to_string().as_str())
    }
    /// The bot's permissions, in `channel` when given. In a channel Discord
    /// also applies its implicit rules: without View Channel nothing else
    /// works, and without Send Messages neither do the bits that only make
    /// sense on a sent message. Administrators and the owner are exempt.
    pub fn permissions(&self, channel: Option<u64>) -> Result<u64> {
        let permissions = self.explicit_permissions(channel)?;
        Ok(if channel.is_none() || permissions == u64::MAX {
            permissions
        } else if permissions & VIEW == 0 {
            0
        } else if permissions & SEND == 0 {
            permissions & !(MENTION_EVERYONE | SEND_TTS_MESSAGES | ATTACH_FILES | EMBED_LINKS)
        } else {
            permissions
        })
    }
    fn explicit_permissions(&self, channel: Option<u64>) -> Result<u64> {
        if let Some(id) = channel
            && let Ok(thread) = self.channel(id)
            && matches!(thread["type"].as_u64(), Some(10..=12))
        {
            let parent = parse_id(
                thread["parent_id"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("Thread has no parent"))?,
            )?;
            let mut bits = self.explicit_permissions(Some(parent))?;
            if bits & (1 << 38) != 0
                && (thread["thread_metadata"]["locked"] != true || bits & (1 << 34) != 0)
            {
                bits |= SEND;
            } else {
                bits &= !SEND;
            }
            return Ok(bits);
        }
        if let Some(channel) = channel {
            self.channel(channel)?;
        }
        let permissions = self.base_permissions()?;
        if permissions == u64::MAX || channel.is_none() {
            return Ok(permissions);
        }
        self.apply_overwrites(permissions, self.channel(channel.expect("checked"))?)
    }
    /// Permissions the bot gets from the channel's own overwrites alone. Discord
    /// lets a bot without Administrator allow or deny Manage Permissions
    /// (MANAGE_ROLES) in an overwrite only when one of these grants it.
    pub fn overwrite_permissions(&self, channel: u64) -> Result<u64> {
        self.apply_overwrites(0, self.channel(channel)?)
    }
    fn apply_overwrites(&self, mut permissions: u64, channel: &Value) -> Result<u64> {
        let overwrites = channel["permission_overwrites"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let apply = |p: u64, o: &Value| -> Result<u64> {
            Ok((p & !bits(&o["deny"])?) | bits(&o["allow"])?)
        };
        for o in overwrites
            .iter()
            .filter(|o| o["id"].as_str() == Some(self.id.to_string().as_str()))
        {
            permissions = apply(permissions, o)?;
        }
        let mut allow = 0;
        let mut deny = 0;
        for o in overwrites.iter().filter(|o| o["type"].as_u64() == Some(0)) {
            if has_role(&self.me, id(o)?) {
                allow |= bits(&o["allow"])?;
                deny |= bits(&o["deny"])?;
            }
        }
        permissions = (permissions & !deny) | allow;
        for o in overwrites
            .iter()
            .filter(|o| o["id"].as_str() == Some(self.bot.to_string().as_str()))
        {
            permissions = apply(permissions, o)?;
        }
        Ok(permissions)
    }
    pub fn require(&self, channel: Option<u64>, required: u64) -> Result<()> {
        let permissions = self.permissions(channel)?;
        ensure!(
            permissions & required == required,
            "Bot lacks required permissions ({required}) for this target."
        );
        Ok(())
    }
    pub fn channel(&self, target: u64) -> Result<&Value> {
        self.channels.iter().find(|v| id(v).ok() == Some(target)).ok_or_else(|| anyhow::anyhow!("Channel is not a current channel in the selected server. Inspect channels for fresh IDs; thread operations use manage_server with an exact thread ID."))
    }
    pub fn role(&self, target: u64) -> Result<&Value> {
        self.roles
            .iter()
            .find(|v| id(v).ok() == Some(target))
            .ok_or_else(|| anyhow::anyhow!("Role does not belong to the selected server."))
    }
    pub async fn message_channel(&mut self, api: &dyn DiscordApi, target: &str) -> Result<u64> {
        let missing = match self.channel_id(target) {
            Ok(id) => return Ok(id),
            Err(error) => error,
        };
        let id = match parse_id(target) {
            Ok(id) => id,
            Err(_) => return Err(missing),
        };
        let value = api
            .call(Method::GET, &format!("/channels/{id}"), None)
            .await?;
        ensure!(
            self.id.to_string() == value["guild_id"].as_str().unwrap_or("")
                && crate::discord::id(&value)? == id,
            "Message channel belongs to another server."
        );
        ensure!(
            matches!(value["type"].as_u64(), Some(10..=12)),
            "Channel is not listed in this server and is not an accessible thread."
        );
        let parent = parse_id(
            value["parent_id"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Thread has no parent"))?,
        )?;
        self.require(Some(parent), VIEW)?;
        if value["type"] == 12 && self.permissions(Some(parent))? & (1 << 34) == 0 {
            let member = api
                .call(
                    Method::GET,
                    &format!("/channels/{id}/thread-members/@me"),
                    None,
                )
                .await?;
            ensure!(
                member["user_id"].as_str() == Some(self.bot.to_string().as_str()),
                "Bot is not a member of this private thread."
            );
        }
        self.channels.push(value);
        Ok(id)
    }
    pub fn channel_id(&self, target: &str) -> Result<u64> {
        resolve(&self.channels, target).map_err(|error| {
            anyhow::anyhow!(
                "{error} Requested channel: {}; selected server: {}. A Discord message link contains separate server/channel/message IDs.",
                target.chars().take(100).collect::<String>(),
                self.id
            )
        })
    }
    pub fn role_id(&self, target: &str) -> Result<u64> {
        resolve(&self.roles, target)
    }
    pub fn highest(&self, member: &Value) -> i64 {
        self.roles
            .iter()
            .filter(|r| id(r).is_ok_and(|id| has_role(member, id)))
            .filter_map(|r| r["position"].as_i64())
            .max()
            .unwrap_or(0)
    }
    pub fn role_below(&self, role: u64) -> Result<()> {
        let role_data = self.role(role)?;
        ensure!(
            role_data["managed"] != true,
            "Cannot manage an integration-managed role."
        );
        ensure!(
            role_data["position"].as_i64().unwrap_or(0) < self.highest(&self.me),
            "Target role must be below the bot's highest role."
        );
        Ok(())
    }
    pub async fn member(&self, api: &dyn DiscordApi, target: &str) -> Result<Value> {
        if let Ok(id) = parse_id(target) {
            return api
                .call(
                    Method::GET,
                    &format!("/guilds/{}/members/{id}", self.id),
                    None,
                )
                .await;
        }
        ensure!(
            target.len() <= 100 && !target.is_empty(),
            "Specify a member ID, mention, or exact name."
        );
        let mut url = reqwest::Url::parse("https://discord.com/")?;
        url.query_pairs_mut()
            .append_pair("query", target)
            .append_pair("limit", "100");
        let members = array(
            api.call(
                Method::GET,
                &format!(
                    "/guilds/{}/members/search?{}",
                    self.id,
                    url.query().unwrap_or_default()
                ),
                None,
            )
            .await?,
        )?;
        let matches: Vec<_> = members
            .into_iter()
            .filter(|m| {
                [
                    m["nick"].as_str(),
                    m["user"]["username"].as_str(),
                    m["user"]["global_name"].as_str(),
                ]
                .into_iter()
                .flatten()
                .any(|n| n.eq_ignore_ascii_case(target))
            })
            .collect();
        ensure!(
            matches.len() == 1,
            "Member name is missing or ambiguous. Use a Discord user ID or mention."
        );
        Ok(matches.into_iter().next().expect("one match"))
    }
    pub async fn member_below(
        &self,
        api: &dyn DiscordApi,
        member: u64,
        timeout: bool,
    ) -> Result<()> {
        ensure!(member != self.bot, "The bot cannot moderate itself.");
        ensure!(
            !self.is_owner(member),
            "Discord does not let a bot moderate or rename the server owner."
        );
        let member = self.member(api, &member.to_string()).await?;
        ensure!(
            self.highest(&member) < self.highest(&self.me),
            "Target member must be below the bot's highest role."
        );
        if timeout {
            for role in self
                .roles
                .iter()
                .filter(|r| id(r).is_ok_and(|id| has_role(&member, id)))
            {
                ensure!(
                    bits(&role["permissions"])? & ADMIN == 0,
                    "Cannot timeout an administrator."
                );
            }
        }
        Ok(())
    }
}
pub fn parse_id(value: &str) -> Result<u64> {
    let value = value
        .trim()
        .trim_start_matches("<@")
        .trim_start_matches("<#")
        .trim_start_matches(['!', '&'])
        .trim_end_matches('>');
    let id: u64 = value
        .parse()
        .map_err(|_| anyhow::anyhow!("Use a valid Discord ID or mention."))?;
    ensure!(id > 0, "Discord IDs cannot be zero.");
    Ok(id)
}
pub fn id(value: &Value) -> Result<u64> {
    parse_id(
        value["id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Discord response has no ID."))?,
    )
}
pub fn bits(value: &Value) -> Result<u64> {
    value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Permissions must be a decimal string."))?
        .parse()
        .map_err(Into::into)
}
pub fn array(value: Value) -> Result<Vec<Value>> {
    value
        .as_array()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Expected a Discord list response."))
}
fn has_role(member: &Value, role: u64) -> bool {
    member["roles"].as_array().is_some_and(|roles| {
        roles
            .iter()
            .any(|r| r.as_str() == Some(role.to_string().as_str()))
    })
}
pub fn resolve(values: &[Value], target: &str) -> Result<u64> {
    if let Ok(target) = parse_id(target) {
        ensure!(
            values.iter().any(|v| id(v).ok() == Some(target)),
            "Target does not belong to the selected server."
        );
        return Ok(target);
    }
    let matches: Vec<_> = values
        .iter()
        .filter(|v| {
            v["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(target))
        })
        .collect();
    ensure!(
        matches.len() == 1,
        "Target name is missing or ambiguous. Use its Discord ID or mention."
    );
    id(matches[0])
}
