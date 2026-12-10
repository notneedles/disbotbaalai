use crate::{
    discord::{DiscordApi, DiscordHttpError, SEND, VIEW, World},
    security::Actor,
    store::Store,
};
use anyhow::{Result, ensure};
use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::atomic::{AtomicBool, Ordering};
/// How long a report keeps being retried after a destination check fails
/// without a definite answer from Discord.
const RETRY_SECONDS: i64 = 600;
pub async fn enqueue<'e>(
    executor: impl sqlx::SqliteExecutor<'e>,
    actor: Actor,
    text: &str,
) -> Result<()> {
    actor.require_owner()?;
    sqlx::query("INSERT INTO notification_outbox(id,actor,content) VALUES(?,?,?)")
        .bind(uuid::Uuid::new_v4().simple().to_string())
        .bind(serde_json::to_string(&actor)?)
        .bind(
            crate::commands::split_message(text)
                .into_iter()
                .next()
                .unwrap_or_default(),
        )
        .execute(executor)
        .await?;
    Ok(())
}
pub async fn recover(store: &Store) -> Result<()> {
    sqlx::query("UPDATE notification_outbox SET status='unknown',detail='Interrupted during delivery; never automatically resent' WHERE status='attempting'").execute(&store.pool).await?;
    prune(store).await
}
/// Deletes finished reports after 30 days. Rows still `queued` or `attempting`
/// are never touched; `created_at` is the only timestamp a row has.
pub async fn prune(store: &Store) -> Result<()> {
    sqlx::query("DELETE FROM notification_outbox WHERE status IN ('sent','failed','unknown') AND created_at<unixepoch()-2592000")
        .execute(&store.pool)
        .await?;
    Ok(())
}
/// Only the authenticated owner's original guild conversation or their DM can receive reports.
pub async fn validate_destination(api: &dyn DiscordApi, actor: Actor) -> Result<()> {
    actor.require_owner()?;
    if let Some(guild) = actor.guild {
        let mut world = World::fetch(api, guild).await?;
        if world.channel(actor.channel).is_ok() {
            return world.require(Some(actor.channel), VIEW | SEND);
        }
        let channel = api
            .call(Method::GET, &format!("/channels/{}", actor.channel), None)
            .await?;
        if channel["type"] == 1 && channel["guild_id"].is_null() {
            return validate_dm(&channel, actor);
        }
        world
            .message_channel(api, &actor.channel.to_string())
            .await?;
        return world.require(Some(actor.channel), VIEW | SEND);
    }
    let channel = api
        .call(Method::GET, &format!("/channels/{}", actor.channel), None)
        .await?;
    validate_dm(&channel, actor)
}
fn validate_dm(channel: &serde_json::Value, actor: Actor) -> Result<()> {
    ensure!(
        channel["id"].as_str() == Some(actor.channel.to_string().as_str())
            && channel["type"] == 1
            && channel["guild_id"].is_null()
            && channel["recipients"]
                .as_array()
                .is_some_and(|users| users.len() == 1
                    && users[0]["id"].as_str() == Some(actor.user.to_string().as_str())),
        "Reports must stay in the selected server or the owner's own DM"
    );
    Ok(())
}
/// Only an explicit Discord 4xx (other than a request timeout) proves a request was refused.
fn rejected(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<DiscordHttpError>()
        .is_some_and(|error| (400..500).contains(&error.status) && error.status != 408)
}
/// Remembers whether a read failed without Discord definitely rejecting it.
struct Reads<'a> {
    api: &'a dyn DiscordApi,
    uncertain: AtomicBool,
}
#[async_trait]
impl DiscordApi for Reads<'_> {
    fn bot_id(&self) -> u64 {
        self.api.bot_id()
    }
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let result = self.api.call(method, path, body).await;
        if result.as_ref().is_err_and(|error| !rejected(error)) {
            self.uncertain.store(true, Ordering::Relaxed);
        }
        result
    }
}
pub async fn tick(store: &Store, api: &dyn DiscordApi) -> Result<()> {
    let rows=sqlx::query("SELECT id,actor,content,created_at<=unixepoch()-? AS expired FROM notification_outbox WHERE status='queued' ORDER BY created_at LIMIT 5").bind(RETRY_SECONDS).fetch_all(&store.pool).await?;
    for row in rows {
        let id: String = row.get("id");
        let expired: bool = row.get("expired");
        // A row whose owner has since left OWNER_IDS is marked failed below,
        // so it can't block the notifications queued after it.
        let result=async {
            let actor: Actor = serde_json::from_str(&row.get::<String, _>("actor"))?;
            actor.require_owner()?;
            let reads = Reads { api, uncertain: AtomicBool::new(false) };
            if let Err(error) = validate_destination(&reads, actor).await {
                // Nothing was sent; a transient read failure is retried on a later tick.
                if reads.uncertain.load(Ordering::Relaxed) && !expired {
                    return Ok(false);
                }
                return Err(error);
            }
            let claim=sqlx::query("UPDATE notification_outbox SET status='attempting' WHERE id=? AND status='queued'").bind(&id).execute(&store.pool).await?;
            if claim.rows_affected()==0{return Ok(false)}
            api.call(Method::POST,&format!("/channels/{}/messages",actor.channel),Some(json!({"content":row.get::<String,_>("content"),"allowed_mentions":{"parse":[],"replied_user":false}}))).await?;Ok::<_,anyhow::Error>(true)
        }.await;
        match result {
            Ok(true) => {
                sqlx::query("UPDATE notification_outbox SET status='sent' WHERE id=? AND status='attempting'").bind(id).execute(&store.pool).await?;
            }
            Ok(false) => {}
            Err(error) => {
                // A send Discord explicitly refused was not delivered; anything else may have been.
                let sent = if rejected(&error) {
                    "failed"
                } else {
                    "unknown"
                };
                sqlx::query("UPDATE notification_outbox SET status=CASE WHEN status='attempting' THEN ? ELSE 'failed' END,detail=? WHERE id=?").bind(sent).bind(error.to_string().chars().take(1000).collect::<String>()).bind(id).execute(&store.pool).await?;
            }
        }
    }
    Ok(())
}
