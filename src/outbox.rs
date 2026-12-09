use crate::{
    discord::{DiscordApi, SEND, VIEW, World},
    security::Actor,
    store::Store,
};
use anyhow::{Result, ensure};
use reqwest::Method;
use serde_json::json;
use sqlx::Row;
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
pub async fn tick(store: &Store, api: &dyn DiscordApi) -> Result<()> {
    let rows=sqlx::query("SELECT id,actor,content FROM notification_outbox WHERE status='queued' ORDER BY created_at LIMIT 5").fetch_all(&store.pool).await?;
    for row in rows {
        let id: String = row.get("id");
        // A row whose owner has since left OWNER_IDS is marked failed below,
        // so it can't block the notifications queued after it.
        let result=async {
            let actor: Actor = serde_json::from_str(&row.get::<String, _>("actor"))?;
            actor.require_owner()?;
            validate_destination(api,actor).await?;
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
                sqlx::query("UPDATE notification_outbox SET status=CASE WHEN status='attempting' THEN 'unknown' ELSE 'failed' END,detail=? WHERE id=?").bind(error.to_string().chars().take(1000).collect::<String>()).bind(id).execute(&store.pool).await?;
            }
        }
    }
    Ok(())
}
