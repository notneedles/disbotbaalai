use crate::{
    config::redact,
    discord::{self, ADMIN, DiscordApi, HISTORY, VIEW, World},
    security::{Actor, is_owner_id, owner_ids_json},
    store::Store,
};
use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    List,
    Claim,
    Assign,
    SetStatus,
    SetPriority,
    Transcript,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TicketState {
    Active,
    WaitingForUser,
    WaitingForStaff,
    Resolved,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    Normal,
    High,
    Urgent,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TicketArgs {
    pub operation: Operation,
    pub ticket_id: Option<String>,
    pub member: Option<String>,
    pub state: Option<TicketState>,
    pub priority: Option<Priority>,
    /// Transcript page bound, default 200, at most 1000. Continue with before for older messages.
    pub limit: Option<u16>,
    pub before: Option<String>,
}
pub async fn seed(store: &Store) -> Result<()> {
    sqlx::query("INSERT OR IGNORE INTO ticket_details(ticket_id,last_activity) SELECT id,unixepoch() FROM tickets WHERE status='open'").execute(&store.pool).await?;
    prune_exports(store).await
}
/// Starts the inactivity clock for a ticket that has just become open, so the
/// ticket alert sees it even if nobody ever posts in its channel.
pub async fn start_activity<'e>(executor: impl sqlx::SqliteExecutor<'e>, id: &str) -> Result<()> {
    sqlx::query(
        "INSERT OR IGNORE INTO ticket_details(ticket_id,last_activity) VALUES(?,unixepoch())",
    )
    .bind(id)
    .execute(executor)
    .await?;
    Ok(())
}
pub async fn prune_exports(store: &Store) -> Result<()> {
    sqlx::query("DELETE FROM ticket_exports WHERE created_at<unixepoch()-604800")
        .execute(&store.pool)
        .await?;
    Ok(())
}
pub async fn touch(store: &Store, channel: u64) -> Result<()> {
    sqlx::query("INSERT INTO ticket_details(ticket_id,last_activity) SELECT id,unixepoch() FROM tickets WHERE channel_id=? AND status='open' ON CONFLICT(ticket_id) DO UPDATE SET last_activity=unixepoch(),alerted_at=NULL").bind(channel.to_string()).execute(&store.pool).await?;
    Ok(())
}
pub async fn command(
    store: &Store,
    api: &dyn DiscordApi,
    actor: Actor,
    args: TicketArgs,
    secrets: &[String],
) -> Result<Value> {
    actor.require_owner()?;
    let guild = crate::jobs::guild(actor)?;
    if matches!(args.operation, Operation::List) {
        let rows=sqlx::query("SELECT t.id,t.requester,t.channel_id,t.message_id,t.status,d.assignee,COALESCE(d.state,'active') state,COALESCE(d.priority,'normal') priority,COALESCE(d.last_activity,t.created_at) last_activity FROM tickets t LEFT JOIN ticket_details d ON d.ticket_id=t.id WHERE t.guild_id=? ORDER BY t.created_at DESC LIMIT 50").bind(guild.to_string()).fetch_all(&store.pool).await?;
        return Ok(
            json!({"tickets":rows.iter().map(|r|json!({"id":r.get::<String,_>("id"),"requester":r.get::<String,_>("requester"),"channel_id":r.get::<Option<String>,_>("channel_id"),"message_id":r.get::<Option<String>,_>("message_id"),"lifecycle":r.get::<String,_>("status"),"assignee":r.get::<Option<String>,_>("assignee"),"state":r.get::<String,_>("state"),"priority":r.get::<String,_>("priority"),"last_activity":r.get::<i64,_>("last_activity")})).collect::<Vec<_>>()}),
        );
    }
    let id = crate::jobs::required(&args.ticket_id, "ticket ID")?;
    let row=sqlx::query("SELECT t.channel_id,t.status,p.config FROM tickets t JOIN ticket_panels p ON p.id=t.panel_id WHERE t.id=? AND t.guild_id=? AND p.created_by IN (SELECT value FROM json_each(?))").bind(id).bind(guild.to_string()).bind(owner_ids_json()).fetch_optional(&store.pool).await?.ok_or_else(||anyhow::anyhow!("Owner-installed ticket not found in this server"))?;
    ensure!(
        row.get::<String, _>("status") == "open",
        "Ticket is not currently open"
    );
    let channel = discord::parse_id(
        &row.get::<Option<String>, _>("channel_id")
            .ok_or_else(|| anyhow::anyhow!("Ticket channel is not known"))?,
    )?;
    let world = World::fetch(api, guild).await?;
    world.require(Some(channel), VIEW | HISTORY)?;
    sqlx::query("INSERT OR IGNORE INTO ticket_details(ticket_id) VALUES(?)")
        .bind(id)
        .execute(&store.pool)
        .await?;
    match args.operation {
        Operation::Claim | Operation::Assign => {
            let target = if matches!(args.operation, Operation::Claim) {
                actor.user
            } else {
                discord::id(
                    &world
                        .member(api, crate::jobs::required(&args.member, "staff member")?)
                        .await?["user"],
                )?
            };
            let config: Value = serde_json::from_str(&row.get::<String, _>("config"))?;
            staff(&world, api, target, &config).await?;
            sqlx::query("UPDATE ticket_details SET assignee=? WHERE ticket_id=?")
                .bind(target.to_string())
                .bind(id)
                .execute(&store.pool)
                .await?;
        }
        Operation::SetStatus => {
            let state = match args
                .state
                .ok_or_else(|| anyhow::anyhow!("Supply ticket state"))?
            {
                TicketState::Active => "active",
                TicketState::WaitingForUser => "waiting_for_user",
                TicketState::WaitingForStaff => "waiting_for_staff",
                TicketState::Resolved => "resolved",
            };
            sqlx::query("UPDATE ticket_details SET state=?,last_activity=unixepoch(),alerted_at=NULL WHERE ticket_id=?").bind(state).bind(id).execute(&store.pool).await?;
        }
        Operation::SetPriority => {
            let priority = match args
                .priority
                .ok_or_else(|| anyhow::anyhow!("Supply priority"))?
            {
                Priority::Low => "low",
                Priority::Normal => "normal",
                Priority::High => "high",
                Priority::Urgent => "urgent",
            };
            sqlx::query("UPDATE ticket_details SET priority=? WHERE ticket_id=?")
                .bind(priority)
                .bind(id)
                .execute(&store.pool)
                .await?;
        }
        Operation::Transcript => {
            let limit = args.limit.unwrap_or(200);
            ensure!(
                (1..=1000).contains(&limit),
                "Transcript limit must be 1–1000"
            );
            let mut before = args.before.as_deref().map(discord::parse_id).transpose()?;
            let mut messages = Vec::new();
            let mut more = false;
            while messages.len() < usize::from(limit) {
                let count = (usize::from(limit) - messages.len()).min(100);
                let path = format!(
                    "/channels/{channel}/messages?limit={count}{}",
                    before.map(|id| format!("&before={id}")).unwrap_or_default()
                );
                let page = discord::array(api.call(reqwest::Method::GET, &path, None).await?)?;
                ensure!(
                    page.len() <= count,
                    "Transcript page exceeded its requested bound"
                );
                if page.is_empty() {
                    more = false;
                    break;
                }
                for message in &page {
                    ensure!(
                        message["channel_id"]
                            .as_str()
                            .is_none_or(|id| id == channel.to_string()),
                        "Transcript message belongs to another channel"
                    );
                }
                let next = discord::id(page.last().unwrap())?;
                ensure!(
                    before.is_none_or(|previous| next < previous),
                    "Transcript pagination did not advance"
                );
                more = page.len() == count;
                before = Some(next);
                messages.extend(page);
                if !more {
                    break;
                }
            }
            let mut text = format!(
                "Ticket {id}\nServer {guild}\nChannel {channel}\nRetrieved {}\n\n",
                poise::serenity_prelude::Timestamp::now()
            );
            for message in messages.iter().rev() {
                text.push_str(&format!(
                    "[{}] {} ({})\n{}\n",
                    message["timestamp"].as_str().unwrap_or(""),
                    message["author"]["username"].as_str().unwrap_or("user"),
                    message["author"]["id"].as_str().unwrap_or(""),
                    message["content"].as_str().unwrap_or("")
                ));
                fn text_displays(components: &Value, text: &mut String) {
                    for component in components.as_array().into_iter().flatten() {
                        if component["type"] == 10 {
                            text.push_str(component["content"].as_str().unwrap_or(""));
                            text.push('\n');
                        }
                        text_displays(&component["components"], text);
                    }
                }
                text_displays(&message["components"], &mut text);
                for embed in message["embeds"].as_array().into_iter().flatten() {
                    text.push_str(&format!(
                        "Embed: {}\n{}\n",
                        embed["title"].as_str().unwrap_or(""),
                        embed["description"].as_str().unwrap_or("")
                    ));
                }
                for file in message["attachments"].as_array().into_iter().flatten() {
                    text.push_str(&format!(
                        "Attachment {}: {}\n",
                        file["filename"].as_str().unwrap_or(""),
                        file["url"].as_str().unwrap_or("")
                    ));
                }
                text.push('\n');
                ensure!(
                    text.len() <= 1_000_000,
                    "Transcript exceeds 1MB; request a smaller page"
                );
            }
            let text = redact(&text, secrets);
            let export = uuid::Uuid::new_v4().simple().to_string();
            let filename = format!(
                "ticket-{}.txt",
                id.chars()
                    .filter(char::is_ascii_alphanumeric)
                    .take(40)
                    .collect::<String>()
            );
            sqlx::query("INSERT INTO ticket_exports(id,guild_id,creator,filename,content) VALUES(?,?,?,?,?)").bind(&export).bind(guild.to_string()).bind(actor.user.to_string()).bind(&filename).bind(text).execute(&store.pool).await?;
            store
                .audit(
                    actor,
                    &format!("Export transcript {id}: {} messages", messages.len()),
                    None,
                    "success",
                )
                .await?;
            return Ok(
                json!({"ticket_id":id,"export_id":export,"filename":filename,"messages":messages.len(),"has_more":more,"next_before":if more{before.map(|id|id.to_string())}else{None},"notice":"A real text attachment is ready for this conversation. This is the bounded transcript page, not a promise that older messages were included."}),
            );
        }
        Operation::List => unreachable!(),
    }
    store
        .audit(
            actor,
            &format!("Update ticket operations {id}"),
            None,
            "success",
        )
        .await?;
    let row = sqlx::query(
        "SELECT assignee,state,priority,last_activity FROM ticket_details WHERE ticket_id=?",
    )
    .bind(id)
    .fetch_one(&store.pool)
    .await?;
    Ok(
        json!({"ticket_id":id,"assignee":row.get::<Option<String>,_>("assignee"),"state":row.get::<String,_>("state"),"priority":row.get::<String,_>("priority"),"last_activity":row.get::<i64,_>("last_activity"),"notice":"Resolved is a support state; it does not delete the channel. Use ticket_manage close only when channel deletion is requested."}),
    )
}
pub async fn claim(
    store: &Store,
    api: &dyn DiscordApi,
    actor: Actor,
    message: u64,
    id: &str,
) -> Result<String> {
    let guild = actor
        .guild
        .ok_or_else(|| anyhow::anyhow!("Tickets require a server"))?;
    let row=sqlx::query("SELECT p.config FROM tickets t JOIN ticket_panels p ON p.id=t.panel_id WHERE t.id=? AND t.guild_id=? AND t.channel_id=? AND t.message_id=? AND t.status='open' AND p.created_by IN (SELECT value FROM json_each(?))").bind(id).bind(guild.to_string()).bind(actor.channel.to_string()).bind(message.to_string()).bind(owner_ids_json()).fetch_optional(&store.pool).await?.ok_or_else(||anyhow::anyhow!("Invalid claim control for this ticket"))?;
    let world = World::fetch(api, guild).await?;
    world.require(Some(actor.channel), VIEW)?;
    staff(
        &world,
        api,
        actor.user,
        &serde_json::from_str(&row.get::<String, _>("config"))?,
    )
    .await?;
    let changed=sqlx::query("INSERT INTO ticket_details(ticket_id,assignee) VALUES(?,?) ON CONFLICT(ticket_id) DO UPDATE SET assignee=excluded.assignee WHERE ticket_details.assignee IS NULL OR ticket_details.assignee=excluded.assignee").bind(id).bind(actor.user.to_string()).execute(&store.pool).await?;
    ensure!(
        changed.rows_affected() == 1,
        "Ce ticket est déjà pris en charge par un autre membre du support."
    );
    Ok("Ticket pris en charge. Une attribution différente nécessite le propriétaire.".into())
}
async fn staff(world: &World, api: &dyn DiscordApi, user: u64, config: &Value) -> Result<()> {
    let member = world.member(api, &user.to_string()).await?;
    // Includes the server owner and roles such as @everyone that every member
    // holds without listing them.
    let privileged = is_owner_id(user)
        || world.is_owner(user)
        || world.member_permissions(&member)? & ADMIN != 0;
    let allowed = world.roles.iter().any(|role| {
        let Some(id) = role["id"].as_str() else {
            return false;
        };
        member["roles"]
            .as_array()
            .is_some_and(|roles| roles.iter().any(|r| r.as_str() == Some(id)))
            && config["roles"].as_array().is_some_and(|roles| {
                roles.iter().any(|r| {
                    r.as_u64()
                        .map(|v| v.to_string())
                        .or_else(|| r.as_str().map(str::to_owned))
                        .as_deref()
                        == Some(id)
                })
            })
    });
    ensure!(
        privileged || allowed,
        "Only the owner, administrators or configured support staff can claim or be assigned tickets."
    );
    Ok(())
}
