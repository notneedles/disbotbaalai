use crate::{
    config::{redact, redact_value},
    discord::{self, DiscordApi, MANAGE_ROLES, SEND, VIEW, World},
    jobs::{JobService, Step, StepTool},
    security::Actor,
    store::Store,
    welcome::MemberJoin,
};
use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Save,
    List,
    Show,
    Delete,
    Enable,
    Disable,
}
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Reminder,
    DailyDigest,
    TicketAlert,
    AutoRole,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationArgs {
    pub operation: Operation,
    pub id: Option<String>,
    pub name: Option<String>,
    pub kind: Option<Kind>,
    /// Report/reminder destination in this server; defaults to this conversation.
    pub channel: Option<String>,
    pub role: Option<String>,
    pub content: Option<String>,
    /// ISO8601 with explicit UTC offset. Required for reminders; defaults to now for reports.
    pub start_at: Option<String>,
    /// Omit for a one-shot reminder. Daily digests default to 86400; alerts default to 300.
    pub interval_seconds: Option<u32>,
    /// Ticket inactivity before an alert, default 86400 seconds, minimum 60.
    pub inactivity_seconds: Option<u32>,
}
#[derive(Serialize, Deserialize)]
struct Config {
    channel: u64,
    role: Option<String>,
    content: Option<String>,
    inactivity_seconds: u32,
}

pub struct AutomationService {
    store: Store,
    jobs: Arc<JobService>,
    api: Arc<dyn DiscordApi>,
    secrets: Vec<String>,
    lock: Mutex<()>,
}
impl AutomationService {
    pub fn new(
        store: Store,
        jobs: Arc<JobService>,
        api: Arc<dyn DiscordApi>,
        secrets: Vec<String>,
    ) -> Self {
        Self {
            store,
            jobs,
            api,
            secrets,
            lock: Mutex::new(()),
        }
    }
    pub async fn recover(&self) -> Result<()> {
        sqlx::query("UPDATE automation_runs SET status='unknown',detail='Interrupted while queueing; inspect jobs before creating a replacement' WHERE status='claiming'").execute(&self.store.pool).await?;
        Ok(())
    }
    pub async fn command(&self, actor: Actor, args: AutomationArgs) -> Result<Value> {
        let guild = crate::jobs::guild(actor)?;
        if matches!(args.operation, Operation::List) {
            let rows=sqlx::query("SELECT id,name,kind,enabled,next_run,interval_seconds FROM automations WHERE guild_id=? ORDER BY name LIMIT 100").bind(guild.to_string()).fetch_all(&self.store.pool).await?;
            return Ok(
                json!({"rules":rows.iter().map(|r|json!({"id":r.get::<String,_>("id"),"name":r.get::<String,_>("name"),"kind":r.get::<String,_>("kind"),"enabled":r.get::<bool,_>("enabled"),"next_run_unix":r.get::<Option<i64>,_>("next_run"),"interval_seconds":r.get::<Option<i64>,_>("interval_seconds")})).collect::<Vec<_>>(),"notice":"No rules are installed automatically. Saved rules run without AI calls. Existing Discord permissions are checked at execution."}),
            );
        }
        if !matches!(args.operation, Operation::Save) {
            let id = crate::jobs::required(&args.id, "exact rule ID")?;
            let row=sqlx::query("SELECT actor,config,name,kind,enabled,next_run,interval_seconds FROM automations WHERE id=? AND guild_id=?").bind(id).bind(guild.to_string()).fetch_optional(&self.store.pool).await?.ok_or_else(||anyhow::anyhow!("Rule not found in this server"))?;
            match args.operation {
                Operation::Delete => {
                    sqlx::query("DELETE FROM automations WHERE id=? AND guild_id=?")
                        .bind(id)
                        .bind(guild.to_string())
                        .execute(&self.store.pool)
                        .await?;
                }
                Operation::Enable | Operation::Disable => {
                    let mut moved = None;
                    if matches!(args.operation, Operation::Enable) {
                        // A rule runs as the owner who saved it. Any current
                        // owner may show, disable or delete a rule, but only one
                        // saved by a current owner can be turned back on.
                        stored_actor(&row.get::<String, _>("actor"), guild)?;
                        let config: Config = serde_json::from_str(&row.get::<String, _>("config"))?;
                        let kind: Kind =
                            serde_json::from_value(json!(row.get::<String, _>("kind")))?;
                        let mut world = World::fetch(self.api.as_ref(), guild).await?;
                        self.validate(&mut world, &kind, &config).await?;
                        ensure!(
                            matches!(kind, Kind::AutoRole)
                                || row.get::<Option<i64>, _>("next_run").is_some(),
                            "Completed one-shot reminders need a new schedule"
                        );
                        // Occurrences missed while the rule was off are skipped,
                        // not delivered late on the next tick.
                        let now = poise::serenity_prelude::Timestamp::now().unix_timestamp();
                        if !row.get::<bool, _>("enabled")
                            && let Some(due) = row
                                .get::<Option<i64>, _>("next_run")
                                .filter(|due| *due < now)
                        {
                            let interval = row.get::<Option<i64>, _>("interval_seconds").ok_or_else(|| {
                                anyhow::anyhow!("This reminder's time passed while it was off; save a new one with a future start_at")
                            })?;
                            moved = Some(next_slot(due, now, interval));
                        }
                    }
                    sqlx::query("UPDATE automations SET enabled=?,next_run=COALESCE(?,next_run) WHERE id=? AND guild_id=?")
                        .bind(matches!(args.operation, Operation::Enable))
                        .bind(moved)
                        .bind(id)
                        .bind(guild.to_string())
                        .execute(&self.store.pool)
                        .await?;
                }
                _ => {}
            }
            let runs=sqlx::query("SELECT occurrence,status,detail FROM automation_runs WHERE automation_id=? ORDER BY rowid DESC LIMIT 10").bind(id).fetch_all(&self.store.pool).await?;
            return Ok(
                json!({"id":id,"name":row.get::<String,_>("name"),"kind":row.get::<String,_>("kind"),"config":serde_json::from_str::<Value>(&row.get::<String,_>("config"))?,"updated":!matches!(args.operation,Operation::Show),"deleted":matches!(args.operation,Operation::Delete),"enabled":match args.operation {Operation::Enable=>true,Operation::Disable|Operation::Delete=>false,_=>row.get::<bool,_>("enabled")},"runs":runs.iter().map(|r|json!({"occurrence":r.get::<String,_>("occurrence"),"status":r.get::<String,_>("status"),"detail":r.get::<Option<String>,_>("detail")})).collect::<Vec<_>>()}),
            );
        }
        let kind = args
            .kind
            .ok_or_else(|| anyhow::anyhow!("Supply a rule kind"))?;
        let name = crate::jobs::required(&args.name, "rule name")?;
        ensure!(
            !name.trim().is_empty() && name.len() <= 100,
            "Use a rule name of 1–100 bytes"
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM automations WHERE guild_id=?")
            .bind(guild.to_string())
            .fetch_one(&self.store.pool)
            .await?;
        ensure!(count < 100, "At most 100 rules per server");
        let mut world = World::fetch(self.api.as_ref(), guild).await?;
        let channel = if let Some(channel) = &args.channel {
            world.message_channel(self.api.as_ref(), channel).await?
        } else {
            actor.channel
        };
        let role = args
            .role
            .as_deref()
            .map(|r| world.role_id(r).map(|id| id.to_string()))
            .transpose()?;
        let content = args.content.map(|s| redact(&s, &self.secrets));
        if matches!(kind, Kind::Reminder) {
            ensure!(
                content
                    .as_ref()
                    .is_some_and(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 1600),
                "Reminder content must be 1–1600 characters"
            );
        }
        let inactivity = args.inactivity_seconds.unwrap_or(86400);
        ensure!(
            inactivity >= 60,
            "Ticket inactivity threshold must be at least 60 seconds"
        );
        let config = Config {
            channel,
            role,
            content,
            inactivity_seconds: inactivity,
        };
        self.validate(&mut world, &kind, &config).await?;
        let now = poise::serenity_prelude::Timestamp::now().unix_timestamp();
        let next = if matches!(kind, Kind::AutoRole) {
            None
        } else {
            Some(if let Some(start) = args.start_at {
                ensure!(
                    start.ends_with('Z')
                        || start
                            .rsplit_once('T')
                            .is_some_and(|(_, time)| time.contains('+') || time.contains('-')),
                    "Use an ISO8601 time with an explicit UTC offset"
                );
                let time = poise::serenity_prelude::Timestamp::parse(&start)?.unix_timestamp();
                ensure!(time >= now - 60, "Schedule must start now or in the future");
                time
            } else {
                ensure!(
                    !matches!(kind, Kind::Reminder),
                    "A reminder needs an explicit start_at timestamp"
                );
                now
            })
        };
        let interval = match kind {
            Kind::AutoRole => None,
            Kind::DailyDigest => Some(args.interval_seconds.unwrap_or(86400)),
            Kind::TicketAlert => Some(args.interval_seconds.unwrap_or(300)),
            Kind::Reminder => args.interval_seconds,
        };
        ensure!(
            interval.is_none_or(|i| (60..=31_536_000).contains(&i)),
            "Recurring interval must be 60 seconds to one year"
        );
        let id = uuid::Uuid::new_v4().simple().to_string();
        let kind = serde_json::to_value(&kind)?.as_str().unwrap().to_string();
        sqlx::query("INSERT INTO automations(id,guild_id,actor,name,kind,config,next_run,interval_seconds) VALUES(?,?,?,?,?,?,?,?)").bind(&id).bind(guild.to_string()).bind(serde_json::to_string(&actor)?).bind(redact(name,&self.secrets)).bind(&kind).bind(redact_value(serde_json::to_value(config)?,&self.secrets).to_string()).bind(next).bind(interval.map(i64::from)).execute(&self.store.pool).await?;
        self.store
            .audit(
                actor,
                &format!("Configured {kind} rule {id}"),
                None,
                "success",
            )
            .await?;
        Ok(
            json!({"id":id,"kind":kind,"enabled":true,"next_run_unix":next,"interval_seconds":interval,"notice":"Configured by the owner. Scheduled delivery is journaled and uncertain sends are not repeated."}),
        )
    }
    /// Checks a rule against `world`, the server as fetched by the caller.
    async fn validate(&self, world: &mut World, kind: &Kind, config: &Config) -> Result<()> {
        let guild = world.id;
        if matches!(kind, Kind::AutoRole) {
            let role = discord::parse_id(
                config
                    .role
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("Auto-role needs an exact role"))?,
            )?;
            world.role_below(role)?;
            ensure!(role != guild, "Cannot assign @everyone");
            world.require(None, MANAGE_ROLES)?;
        } else {
            world
                .message_channel(self.api.as_ref(), &config.channel.to_string())
                .await?;
            world.require(Some(config.channel), VIEW | SEND)?;
        }
        Ok(())
    }
    pub async fn member_join(&self, member: &MemberJoin) -> Result<()> {
        let rows=sqlx::query("SELECT id,actor,config FROM automations WHERE guild_id=? AND kind='auto_role' AND enabled=1").bind(member.guild.to_string()).fetch_all(&self.store.pool).await?;
        // Fetched for the first rule that runs and shared by the rest. A failed
        // fetch fails only that rule; the next one tries again.
        let mut world = None;
        for row in rows {
            let rule: String = row.get("id");
            let occurrence = format!("{}:{}", member.user, member.joined_at);
            let actor = match stored_actor(&row.get::<String, _>("actor"), member.guild) {
                Ok(actor) => actor,
                Err(error) => {
                    self.disable_invalid(&rule, &occurrence, &error).await?;
                    continue;
                }
            };
            let claim=sqlx::query("INSERT OR IGNORE INTO automation_runs(automation_id,occurrence,status) VALUES(?,?,'claiming')").bind(&rule).bind(&occurrence).execute(&self.store.pool).await?;
            if claim.rows_affected() == 0 {
                continue;
            }
            let config: Config = serde_json::from_str(&row.get::<String, _>("config"))?;
            let result=async {if world.is_none(){world=Some(World::fetch(self.api.as_ref(),member.guild).await?);}self.validate(world.as_mut().expect("fetched above"),&Kind::AutoRole,&config).await?;self.jobs.submit_event(actor,"Owner-configured join auto-role",vec![Step{key:"assign".into(),tool:StepTool::ServerActions,action:json!({"action":"member_role","member":member.user.to_string(),"role":config.role.as_deref().unwrap_or(""),"remove":false})}]).await}.await;
            let (status, detail) = match result {
                Ok(data) => ("queued", data.to_string()),
                Err(e) => ("failed", redact(&e.to_string(), &self.secrets)),
            };
            sqlx::query("UPDATE automation_runs SET status=?,detail=? WHERE automation_id=? AND occurrence=?").bind(status).bind(detail).bind(rule).bind(occurrence).execute(&self.store.pool).await?;
        }
        Ok(())
    }
    pub async fn tick(&self) -> Result<()> {
        self.tick_at(poise::serenity_prelude::Timestamp::now().unix_timestamp())
            .await
    }
    pub(crate) async fn tick_at(&self, now: i64) -> Result<()> {
        let Ok(_lock) = self.lock.try_lock() else {
            return Ok(());
        };
        let rows=sqlx::query("SELECT id,guild_id,actor,kind,config,next_run,interval_seconds FROM automations WHERE enabled=1 AND next_run<=? ORDER BY next_run LIMIT 20").bind(now).fetch_all(&self.store.pool).await?;
        for row in rows {
            let id: String = row.get("id");
            let guild = discord::parse_id(&row.get::<String, _>("guild_id"))?;
            let due: i64 = row.get("next_run");
            let stored = (|| {
                let actor = stored_actor(&row.get::<String, _>("actor"), guild)?;
                let config: Config = serde_json::from_str(&row.get::<String, _>("config"))?;
                let kind: Kind = serde_json::from_value(json!(row.get::<String, _>("kind")))?;
                Ok::<_, anyhow::Error>((actor, config, kind))
            })();
            // One invalid rule is turned off so it can't stop the rules after it.
            let (mut actor, config, kind) = match stored {
                Ok(stored) => stored,
                Err(error) => {
                    self.disable_invalid(&id, &due.to_string(), &error).await?;
                    continue;
                }
            };
            actor.channel = config.channel;
            // Native rule content is static data. Permission changes are rechecked by the outbox at send time.
            let text = match kind {
                Kind::Reminder => config.content.clone(),
                Kind::DailyDigest => Some(self.digest(guild).await?),
                Kind::TicketAlert | Kind::AutoRole => None,
            };
            let interval: Option<i64> = row.get("interval_seconds");
            let next = interval.map(|interval| next_slot(due, now, interval));
            let mut tx = self.store.pool.begin().await?;
            let claim=sqlx::query("INSERT OR IGNORE INTO automation_runs(automation_id,occurrence,status) SELECT ?,?,'queued' WHERE EXISTS(SELECT 1 FROM automations WHERE id=? AND enabled=1 AND next_run=?)").bind(&id).bind(due.to_string()).bind(&id).bind(due).execute(&mut *tx).await?;
            if claim.rows_affected() == 1 {
                if let Some(text) = text {
                    crate::outbox::enqueue(&mut *tx, actor, &redact(&text, &self.secrets)).await?;
                }
                if matches!(kind, Kind::TicketAlert) {
                    let tickets=sqlx::query("SELECT t.id,t.channel_id,d.priority FROM tickets t JOIN ticket_details d ON d.ticket_id=t.id WHERE t.guild_id=? AND t.status='open' AND d.state!='resolved' AND d.last_activity<=? AND (d.alerted_at IS NULL OR d.alerted_at<d.last_activity) ORDER BY d.last_activity LIMIT 20").bind(guild.to_string()).bind(now-i64::from(config.inactivity_seconds)).fetch_all(&mut *tx).await?;
                    if !tickets.is_empty() {
                        let mut text = String::from(
                            "Tickets awaiting attention (inactivity threshold reached):\n",
                        );
                        for ticket in tickets {
                            let ticket_id: String = ticket.get("id");
                            text.push_str(&format!(
                                "• {} — {} (channel {})\n",
                                ticket_id,
                                ticket.get::<String, _>("priority"),
                                ticket
                                    .get::<Option<String>, _>("channel_id")
                                    .unwrap_or_default()
                            ));
                            sqlx::query("UPDATE ticket_details SET alerted_at=? WHERE ticket_id=?")
                                .bind(now)
                                .bind(ticket_id)
                                .execute(&mut *tx)
                                .await?;
                        }
                        crate::outbox::enqueue(&mut *tx, actor, &text).await?;
                    }
                }
            }
            sqlx::query("UPDATE automations SET next_run=?,enabled=CASE WHEN ? IS NULL THEN 0 ELSE enabled END WHERE id=? AND next_run=?").bind(next).bind(next).bind(&id).bind(due).execute(&mut *tx).await?;
            tx.commit().await?;
        }
        Ok(())
    }
    async fn disable_invalid(
        &self,
        id: &str,
        occurrence: &str,
        error: &anyhow::Error,
    ) -> Result<()> {
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE automations SET enabled=0 WHERE id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT OR IGNORE INTO automation_runs(automation_id,occurrence,status,detail) VALUES(?,?,'failed',?)")
            .bind(id)
            .bind(occurrence)
            .bind(format!("Rule turned off: {}", redact(&error.to_string(), &self.secrets)))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
    async fn digest(&self, guild: u64) -> Result<String> {
        let guild = guild.to_string();
        let joins:i64=sqlx::query_scalar("SELECT COUNT(*) FROM welcome_deliveries WHERE guild_id=? AND created_at>=unixepoch()-86400").bind(&guild).fetch_one(&self.store.pool).await?;
        let (tickets,unassigned,urgent):(i64,i64,i64)=sqlx::query_as("SELECT COUNT(*),COALESCE(SUM(d.assignee IS NULL),0),COALESCE(SUM(d.priority='urgent'),0) FROM tickets t LEFT JOIN ticket_details d ON d.ticket_id=t.id WHERE t.guild_id=? AND t.status='open' AND COALESCE(d.state,'active')!='resolved'").bind(&guild).fetch_one(&self.store.pool).await?;
        let (completed,attention):(i64,i64)=sqlx::query_as("SELECT COALESCE(SUM(status='succeeded'),0),COALESCE(SUM(status IN ('failed','uncertain','paused')),0) FROM management_jobs WHERE guild_id=? AND updated_at>=unixepoch()-86400").bind(&guild).fetch_one(&self.store.pool).await?;
        Ok(format!(
            "Server {guild} — last 24 hours\nWelcome deliveries: {joins}\nOpen unresolved tickets: {tickets} ({unassigned} unassigned, {urgent} urgent)\nManagement jobs: {completed} completed, {attention} need attention\nAsk for ticket lists or job status for details. No AI call was used for this report."
        ))
    }
}

/// The first occurrence of a recurring rule after `now`, counting from an
/// occurrence `due` at or before it.
fn next_slot(due: i64, now: i64, interval: i64) -> i64 {
    due + ((now - due).max(0) / interval + 1) * interval
}

/// The owner a saved rule runs as, which must still be an owner of this server.
fn stored_actor(json: &str, guild: u64) -> Result<Actor> {
    let actor: Actor = serde_json::from_str(json)?;
    actor.require_owner()?;
    ensure!(
        actor.guild == Some(guild),
        "Stored rule authorization mismatch"
    );
    Ok(actor)
}
