use crate::{
    config::redact,
    discord::{self, DiscordApi, DiscordHttpError, DiscordNotSent},
    security::Actor,
    store::Store,
    tools::{self, Prepared},
};
use anyhow::{Result, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};
use tokio::sync::Mutex;

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepTool {
    ServerActions,
    ManageServer,
    MessagePanel,
}
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub key: String,
    pub tool: StepTool,
    /// One exact action from server_actions/manage_server, or message_panel arguments {channel,panel}, not an actions array.
    /// Strings support {{params.name}}, {{profile.alias}}, {{steps.previous_key.id}}.
    pub action: Value,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobOperation {
    Submit,
    Preview,
    List,
    Show,
    Operations,
    Resume,
    Cancel,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobArgs {
    pub operation: JobOperation,
    pub id: Option<String>,
    pub name: Option<String>,
    pub steps: Option<Vec<Step>>,
    pub inputs: Option<BTreeMap<String, String>>,
    /// For operations, select an exact step key from show.
    pub step_key: Option<String>,
    pub offset: Option<u16>,
    /// Show/operations page size, default 10, at most 25.
    pub limit: Option<u8>,
}
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    pub name: String,
    pub default: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TemplateOperation {
    Save,
    List,
    Show,
    Run,
    Delete,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TemplateArgs {
    pub operation: TemplateOperation,
    pub name: Option<String>,
    pub steps: Option<Vec<Step>>,
    pub parameters: Option<Vec<Parameter>>,
    pub inputs: Option<BTreeMap<String, String>>,
}
#[derive(Serialize, Deserialize)]
struct Template {
    parameters: Vec<Parameter>,
    steps: Vec<Step>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProfileOperation {
    Set,
    List,
    Delete,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AliasKind {
    Channel,
    Role,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileArgs {
    pub operation: ProfileOperation,
    pub name: Option<String>,
    pub kind: Option<AliasKind>,
    pub target: Option<String>,
}

pub struct JobService {
    pub(crate) store: Store,
    pub(crate) api: Arc<dyn DiscordApi>,
    secrets: Vec<String>,
    lock: Mutex<()>,
}
impl JobService {
    pub fn new(store: Store, api: Arc<dyn DiscordApi>, secrets: Vec<String>) -> Self {
        Self {
            store,
            api,
            secrets,
            lock: Mutex::new(()),
        }
    }
    fn clean(&self, value: &str) -> String {
        redact(value, &self.secrets)
    }
    fn clean_json<T: Serialize>(&self, value: &T) -> Result<String> {
        Ok(crate::config::redact_value(serde_json::to_value(value)?, &self.secrets).to_string())
    }
    pub async fn recover(&self) -> Result<()> {
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE management_operations SET status='unknown',detail='Interrupted during Discord request; inspect targets before new actions' WHERE status='attempting'").execute(&mut *tx).await?;
        sqlx::query("UPDATE management_steps SET status='uncertain' WHERE EXISTS(SELECT 1 FROM management_operations o WHERE o.job_id=management_steps.job_id AND o.step=management_steps.ordinal AND o.status='unknown')").execute(&mut *tx).await?;
        sqlx::query("UPDATE management_steps SET status='pending' WHERE status='running'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE management_jobs SET status=CASE WHEN EXISTS(SELECT 1 FROM management_steps s WHERE s.job_id=management_jobs.id AND s.status='uncertain') THEN 'uncertain' ELSE 'paused' END,detail='Recovered after restart; inspect status before explicit resume' WHERE status='running'").execute(&mut *tx).await?;
        sqlx::query("UPDATE management_jobs SET notify=1 WHERE status IN ('paused','uncertain') AND json_extract(variables,'$.report_failure')=1").execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
    pub async fn profile(&self, actor: Actor, args: ProfileArgs) -> Result<Value> {
        actor.require_owner()?;
        let guild = guild(actor)?;
        match args.operation {
            ProfileOperation::Set => {
                let name = required(&args.name, "alias name")?;
                valid_key(name)?;
                let mut world = discord::World::fetch(self.api.as_ref(), guild).await?;
                let target = required(&args.target, "target ID/name")?;
                let (kind, id) = match args
                    .kind
                    .ok_or_else(|| anyhow::anyhow!("Specify channel or role"))?
                {
                    AliasKind::Channel => {
                        let id = world.message_channel(self.api.as_ref(), target).await?;
                        world.require(Some(id), discord::VIEW)?;
                        ("channel", id)
                    }
                    AliasKind::Role => ("role", world.role_id(target)?),
                };
                sqlx::query("INSERT INTO server_aliases(guild_id,name,kind,resource_id) VALUES(?,?,?,?) ON CONFLICT(guild_id,name) DO UPDATE SET kind=excluded.kind,resource_id=excluded.resource_id").bind(guild.to_string()).bind(name).bind(kind).bind(id.to_string()).execute(&self.store.pool).await?;
                self.store
                    .audit(
                        actor,
                        &format!("Set server alias {name} -> {id}"),
                        None,
                        "success",
                    )
                    .await?;
            }
            ProfileOperation::Delete => {
                sqlx::query("DELETE FROM server_aliases WHERE guild_id=? AND name=?")
                    .bind(guild.to_string())
                    .bind(required(&args.name, "alias")?)
                    .execute(&self.store.pool)
                    .await?;
            }
            ProfileOperation::List => {}
        }
        let rows = sqlx::query(
            "SELECT name,kind,resource_id FROM server_aliases WHERE guild_id=? ORDER BY name",
        )
        .bind(guild.to_string())
        .fetch_all(&self.store.pool)
        .await?;
        Ok(
            json!({"guild_id":guild.to_string(),"aliases":rows.iter().map(|r|json!({"name":r.get::<String,_>("name"),"kind":r.get::<String,_>("kind"),"id":r.get::<String,_>("resource_id")})).collect::<Vec<_>>(),"notice":"Aliases are server-scoped references; every execution still checks current membership and permissions."}),
        )
    }
    pub async fn template(&self, actor: Actor, args: TemplateArgs) -> Result<Value> {
        actor.require_owner()?;
        let scope = actor
            .guild
            .map(|id| id.to_string())
            .unwrap_or_else(|| "global".into());
        if matches!(args.operation, TemplateOperation::List) {
            let names:Vec<String>=sqlx::query_scalar("SELECT DISTINCT name FROM workflow_templates WHERE scope=? OR scope='global' ORDER BY name").bind(&scope).fetch_all(&self.store.pool).await?;
            return Ok(json!({"templates":names}));
        }
        let name = required(&args.name, "workflow template name")?;
        valid_key(name)?;
        match args.operation {
            TemplateOperation::Save => {
                let definition = Template {
                    parameters: args.parameters.unwrap_or_default(),
                    steps: args
                        .steps
                        .ok_or_else(|| anyhow::anyhow!("Supply validated workflow steps"))?,
                };
                validate_steps(&definition.steps)?;
                let mut names = HashSet::new();
                ensure!(
                    definition.parameters.len() <= 25,
                    "Use at most 25 parameters"
                );
                for parameter in &definition.parameters {
                    valid_key(&parameter.name)?;
                    ensure!(names.insert(&parameter.name), "Duplicate parameter");
                }
                let data = self.clean_json(&definition)?;
                ensure!(data.len() <= 64000, "Template exceeds 64KB");
                sqlx::query("INSERT INTO workflow_templates(name,scope,definition) VALUES(?,?,?) ON CONFLICT(name,scope) DO UPDATE SET definition=excluded.definition").bind(name).bind(scope).bind(data).execute(&self.store.pool).await?;
                Ok(json!({"saved":name,"typed_steps":true,"manual_run_required":true}))
            }
            TemplateOperation::Delete => {
                sqlx::query("DELETE FROM workflow_templates WHERE name=? AND scope=?")
                    .bind(name)
                    .bind(scope)
                    .execute(&self.store.pool)
                    .await?;
                Ok(json!({"deleted":name}))
            }
            TemplateOperation::Show | TemplateOperation::Run => {
                let data:String=sqlx::query_scalar("SELECT definition FROM workflow_templates WHERE name=? AND (scope=? OR scope='global') ORDER BY CASE WHEN scope=? THEN 0 ELSE 1 END LIMIT 1").bind(name).bind(&scope).bind(&scope).fetch_optional(&self.store.pool).await?.ok_or_else(||anyhow::anyhow!("Workflow template not found"))?;
                let definition: Template = serde_json::from_str(&data)?;
                if matches!(args.operation, TemplateOperation::Show) {
                    return Ok(
                        json!({"name":name,"definition":serde_json::from_str::<Value>(&data)?}),
                    );
                }
                let mut inputs = args.inputs.unwrap_or_default();
                for key in inputs.keys() {
                    ensure!(
                        definition.parameters.iter().any(|p| p.name == *key),
                        "Unknown workflow parameter {key}"
                    );
                }
                for parameter in definition.parameters {
                    if !inputs.contains_key(&parameter.name) {
                        inputs.insert(
                            parameter.name.clone(),
                            parameter.default.ok_or_else(|| {
                                anyhow::anyhow!("Missing parameter {}", parameter.name)
                            })?,
                        );
                    }
                }
                self.submit(actor, name, definition.steps, inputs).await
            }
            TemplateOperation::List => unreachable!(),
        }
    }
    pub async fn submit(
        &self,
        actor: Actor,
        name: &str,
        steps: Vec<Step>,
        inputs: BTreeMap<String, String>,
    ) -> Result<Value> {
        actor.require_owner()?;
        let guild = guild(actor)?;
        validate_steps(&steps)?;
        ensure!(name.len() <= 200, "Job name too long");
        let mut profiles = BTreeMap::new();
        for row in sqlx::query("SELECT name,resource_id FROM server_aliases WHERE guild_id=?")
            .bind(guild.to_string())
            .fetch_all(&self.store.pool)
            .await?
        {
            profiles.insert(
                row.get::<String, _>("name"),
                row.get::<String, _>("resource_id"),
            );
        }
        let variables = json!({"params":inputs,"profile":profiles,"steps":{}});
        let mut previous = HashSet::new();
        for step in &steps {
            validate_references(&step.action, &variables, &previous)?;
            previous.insert(step.key.clone());
        }
        let id = self
            .insert(actor, name, &steps, variables, true, None)
            .await?;
        Ok(
            json!({"job_id":id,"status":"queued","total_steps":steps.len(),"notice":"Background server-management job accepted. No further AI polling is required. Status and completed resource IDs persist across restarts; the result will be posted here."}),
        )
    }
    pub(crate) async fn submit_literal(
        &self,
        actor: Actor,
        name: &str,
        steps: Vec<Step>,
    ) -> Result<Value> {
        self.submit_native(actor, name, steps, true).await
    }
    pub(crate) async fn submit_event(
        &self,
        actor: Actor,
        name: &str,
        steps: Vec<Step>,
    ) -> Result<Value> {
        self.submit_native(actor, name, steps, false).await
    }
    async fn submit_native(
        &self,
        actor: Actor,
        name: &str,
        steps: Vec<Step>,
        notify: bool,
    ) -> Result<Value> {
        guild(actor)?;
        validate_steps(&steps)?;
        let id = self
            .insert(
                actor,
                name,
                &steps,
                json!({"steps":{},"literal":true,"report_failure":!notify}),
                notify,
                None,
            )
            .await?;
        Ok(
            json!({"job_id":id,"status":"queued","total_steps":steps.len(),"notice":if notify {"Native job queued; results will be posted here. Current permissions are checked again before each step."}else{"Owner-installed event job queued; success is silent and failures are reported to the owner's original conversation."}}),
        )
    }
    async fn insert(
        &self,
        actor: Actor,
        name: &str,
        steps: &[Step],
        variables: Value,
        notify: bool,
        prepared: Option<&[Prepared]>,
    ) -> Result<String> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("INSERT INTO management_jobs(id,actor,guild_id,channel_id,name,variables,notify) VALUES(?,?,?,?,?,?,?)").bind(&id).bind(serde_json::to_string(&actor)?).bind(guild(actor)?.to_string()).bind(actor.channel.to_string()).bind(self.clean(name)).bind(self.clean_json(&variables)?).bind(notify).execute(&mut *tx).await?;
        for (ordinal, step) in steps.iter().enumerate() {
            sqlx::query(
                "INSERT INTO management_steps(job_id,ordinal,step_key,definition,prepared) VALUES(?,?,?,?,?)",
            )
            .bind(&id)
            .bind(ordinal as i64)
            .bind(&step.key)
            .bind(self.clean_json(step)?)
            .bind(prepared.and_then(|batch| batch.get(ordinal)).map(|p| self.clean_json(p)).transpose()?)
            .execute(&mut *tx)
            .await?;
        }
        if let Some(batch) = prepared {
            for (step, p) in batch.iter().enumerate() {
                for (ordinal, op) in p.operations.iter().enumerate() {
                    sqlx::query("INSERT INTO management_operations(job_id,step,ordinal,operation) VALUES(?,?,?,?)").bind(&id).bind(step as i64).bind(ordinal as i64).bind(self.clean_json(op)?).execute(&mut *tx).await?;
                }
            }
        }
        tx.commit().await?;
        Ok(id)
    }
    /// Existing synchronous tools also get a persistent operation journal.
    pub async fn execute_prepared(&self, actor: Actor, batch: Vec<Prepared>) -> Result<Value> {
        actor.require_owner()?;
        if batch.iter().all(|p| !p.mutates()) {
            return Ok(json!(
                batch
                    .into_iter()
                    .map(|p| {
                        let mut data = p.read_result;
                        if let Some(data) = &mut data {
                            discord::sanitize_data(data)
                        };
                        json!({"action":p.summary,"data":data})
                    })
                    .collect::<Vec<_>>()
            ));
        }
        // An unrelated long-running job must not hold an owner chat open.
        let execution_lock = self.lock.try_lock().ok();
        let deferred = execution_lock.is_none();
        let effective = Actor {
            guild: Some(batch[0].guild),
            ..actor
        };
        ensure!(
            batch.iter().all(|p| p.guild == batch[0].guild),
            "A batch must target one server"
        );
        let steps: Vec<_> = batch
            .iter()
            .enumerate()
            .map(|(i, p)| Step {
                key: format!("step_{i}"),
                tool: StepTool::ServerActions,
                action: json!({"prepared_summary":p.summary}),
            })
            .collect();
        let id = self
            .insert(
                effective,
                "Direct owner request",
                &steps,
                json!({"steps":{}}),
                deferred,
                Some(&batch),
            )
            .await?;

        if deferred {
            return Ok(
                json!({"job_id":id,"status":"queued","total_steps":batch.len(),"notice":"Another management job is running. Frozen validated actions are queued and will be checked again before execution."}),
            );
        }
        self.process_locked(&id).await?;
        let state: String = sqlx::query_scalar("SELECT status FROM management_jobs WHERE id=?")
            .bind(&id)
            .fetch_one(&self.store.pool)
            .await?;
        let result = self.results(&id).await?;
        if state != "succeeded" {
            let detail: Option<String> =
                sqlx::query_scalar("SELECT detail FROM management_jobs WHERE id=?")
                    .bind(&id)
                    .fetch_one(&self.store.pool)
                    .await?;
            bail!(
                "{} completed action(s): {}. {} Job {id}: {state}; inspect management_job before resuming.",
                result.as_array().map_or(0, Vec::len),
                result,
                detail.unwrap_or_default()
            );
        }
        Ok(result)
    }
    async fn save_prepared(&self, id: &str, index: i64, p: &Prepared) -> Result<()> {
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE management_steps SET prepared=? WHERE job_id=? AND ordinal=? AND prepared IS NULL").bind(self.clean_json(p)?).bind(id).bind(index).execute(&mut *tx).await?;
        for (i, op) in p.operations.iter().enumerate() {
            sqlx::query("INSERT OR IGNORE INTO management_operations(job_id,step,ordinal,operation) VALUES(?,?,?,?)").bind(id).bind(index).bind(i as i64).bind(self.clean_json(op)?).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
    async fn results(&self, id: &str) -> Result<Value> {
        let rows=sqlx::query("SELECT prepared,result FROM management_steps WHERE job_id=? AND status='succeeded' ORDER BY ordinal").bind(id).fetch_all(&self.store.pool).await?;
        Ok(json!(
            rows.into_iter()
                .map(|r| {
                    let p: Prepared = serde_json::from_str(&r.get::<String, _>("prepared"))?;
                    let data: Value = serde_json::from_str(&r.get::<String, _>("result"))?;
                    Ok::<_, anyhow::Error>(
                        json!({"action":p.summary,"status":"success","data":data,"job_id":id}),
                    )
                })
                .collect::<Result<Vec<_>>>()?
        ))
    }
    pub async fn tick(&self) -> Result<()> {
        let Ok(_lock) = self.lock.try_lock() else {
            return Ok(());
        };
        let id:Option<String>=sqlx::query_scalar("SELECT id FROM management_jobs WHERE status IN ('queued','cancel_requested') ORDER BY created_at LIMIT 1").fetch_optional(&self.store.pool).await?;
        if let Some(id) = id
            && let Err(error) = self.process_locked(&id).await
        {
            let uncertain:i64=sqlx::query_scalar("SELECT COUNT(*) FROM management_operations WHERE job_id=? AND status IN ('attempting','unknown')").bind(&id).fetch_one(&self.store.pool).await?;
            self.job_state(
                &id,
                if uncertain > 0 { "uncertain" } else { "failed" },
                Some(&format!("Runner stopped: {error:#}")),
            )
            .await?;
        }
        let rows=sqlx::query("SELECT id,actor,status,detail FROM management_jobs WHERE notify=1 AND status IN ('succeeded','failed','uncertain','cancelled','paused') LIMIT 10").fetch_all(&self.store.pool).await?;
        for row in rows {
            let id: String = row.get("id");
            // A job whose owner has since left OWNER_IDS gets no report, and
            // must not stop the reports of the other finished jobs.
            let Some(actor) = serde_json::from_str::<Actor>(&row.get::<String, _>("actor"))
                .ok()
                .filter(|actor| actor.is_owner())
            else {
                sqlx::query("UPDATE management_jobs SET notify=0 WHERE id=?")
                    .bind(id)
                    .execute(&self.store.pool)
                    .await?;
                continue;
            };
            let (done,total):(i64,i64)=sqlx::query_as("SELECT COALESCE(SUM(status='succeeded'),0),COUNT(*) FROM management_steps WHERE job_id=?").bind(&id).fetch_one(&self.store.pool).await?;
            let content = self.clean(&format!(
                "Management job {id}: {}. {done}/{total} steps completed. {}",
                row.get::<String, _>("status"),
                row.get::<Option<String>, _>("detail").unwrap_or_default()
            ));
            let mut tx = self.store.pool.begin().await?;
            crate::outbox::enqueue(&mut *tx, actor, &content).await?;
            sqlx::query("UPDATE management_jobs SET notify=0 WHERE id=?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
        Ok(())
    }
    async fn process_locked(&self, id: &str) -> Result<()> {
        let row = sqlx::query("SELECT actor,variables,status FROM management_jobs WHERE id=?")
            .bind(id)
            .fetch_one(&self.store.pool)
            .await?;
        let actor: Actor = serde_json::from_str(&row.get::<String, _>("actor"))?;
        actor.require_owner()?;
        if row.get::<String, _>("status") == "cancel_requested" {
            self.job_state(id, "cancelled", None).await?;
            return Ok(());
        }
        let claim=sqlx::query("UPDATE management_jobs SET status='running',updated_at=unixepoch() WHERE id=? AND status='queued'").bind(id).execute(&self.store.pool).await?;
        if claim.rows_affected() == 0 {
            return Ok(());
        }
        let mut variables: Value = serde_json::from_str(&row.get::<String, _>("variables"))?;
        let rows=sqlx::query("SELECT ordinal,step_key,definition,prepared,status,result FROM management_steps WHERE job_id=? ORDER BY ordinal").bind(id).fetch_all(&self.store.pool).await?;
        for row in rows {
            let index: i64 = row.get("ordinal");
            let key: String = row.get("step_key");
            if row.get::<String, _>("status") == "succeeded" {
                let data: Value = serde_json::from_str(&row.get::<String, _>("result"))?;
                variables["steps"][&key] = primary(&data);
                continue;
            }
            if self.cancelled(id).await? {
                return Ok(());
            }
            let prepared: Result<Prepared> = async {
                if let Some(data) = row.get::<Option<String>, _>("prepared") {
                    return Ok(serde_json::from_str(&data)?);
                }
                let step: Step = serde_json::from_str(&row.get::<String, _>("definition"))?;
                let action = if variables["literal"] == true {
                    step.action.clone()
                } else {
                    expand(&step.action, &variables)?
                };
                let p = prepare(
                    &self.store,
                    actor,
                    self.api.as_ref(),
                    step.tool,
                    action,
                    &self.secrets,
                )
                .await?;
                self.save_prepared(id, index, &p).await?;
                Ok(p)
            }
            .await;
            let p = match prepared {
                Ok(p) => p,
                Err(e) => {
                    self.step_failure(id, index, &key, "failed", &e).await?;
                    return Ok(());
                }
            };
            let world = match p.validated_world(actor, self.api.as_ref()).await {
                Ok(world) => world,
                Err(error) => {
                    self.step_failure(id, index, &key, "failed", &error).await?;
                    return Ok(());
                }
            };
            if !p.mutates() {
                let mut data = p.read_result.clone().unwrap_or(Value::Null);
                discord::sanitize_data(&mut data);
                self.step_done(id, index, &data).await?;
                variables["steps"][&key] = primary(&data);
                continue;
            }
            if let Err(error) = crate::snapshots::capture(
                &self.store,
                self.api.as_ref(),
                actor,
                id,
                index,
                &p,
                &world,
            )
            .await
            {
                self.step_failure(id, index, &key, "failed", &error).await?;
                return Ok(());
            }
            sqlx::query(
                "UPDATE management_steps SET status='running' WHERE job_id=? AND ordinal=?",
            )
            .bind(id)
            .bind(index)
            .execute(&self.store.pool)
            .await?;
            let operations=sqlx::query("SELECT ordinal,operation,status FROM management_operations WHERE job_id=? AND step=? ORDER BY ordinal").bind(id).bind(index).fetch_all(&self.store.pool).await?;
            for op in operations {
                let ordinal: i64 = op.get("ordinal");
                let status: String = op.get("status");
                if status == "succeeded" {
                    continue;
                }
                if status == "unknown" || status == "attempting" {
                    self.job_state(id,"uncertain",Some("A Discord write has an uncertain outcome. Inspect targets; it will not be replayed.")).await?;
                    return Ok(());
                }
                if self.cancelled(id).await? {
                    return Ok(());
                }
                let operation: tools::Operation =
                    serde_json::from_str(&op.get::<String, _>("operation"))?;
                self.store
                    .audit(actor, &self.clean_json(&operation)?, None, "attempting")
                    .await?;
                sqlx::query("UPDATE management_operations SET status='attempting' WHERE job_id=? AND step=? AND ordinal=?").bind(id).bind(index).bind(ordinal).execute(&self.store.pool).await?;
                let audit_args = self.clean_json(&operation)?;
                let result = operation.send(self.api.as_ref()).await;
                match result {
                    Ok(mut data) => {
                        discord::sanitize_data(&mut data);
                        let data = self.clean_json(&data)?;
                        sqlx::query("UPDATE management_operations SET status='succeeded',result=?,detail=NULL WHERE job_id=? AND step=? AND ordinal=?").bind(data).bind(id).bind(index).bind(ordinal).execute(&self.store.pool).await?;
                        self.store
                            .audit(actor, &audit_args, None, "success")
                            .await?;
                    }
                    Err(error) => {
                        let safe = error.downcast_ref::<DiscordNotSent>().is_some()
                            || error
                                .downcast_ref::<DiscordHttpError>()
                                .is_some_and(|e| (400..500).contains(&e.status) && e.status != 408);
                        let status = if safe { "failed" } else { "unknown" };
                        sqlx::query("UPDATE management_operations SET status=?,detail=? WHERE job_id=? AND step=? AND ordinal=?").bind(status).bind(self.clean(&error.to_string())).bind(id).bind(index).bind(ordinal).execute(&self.store.pool).await?;
                        self.step_failure(
                            id,
                            index,
                            &key,
                            if safe { "failed" } else { "uncertain" },
                            &error,
                        )
                        .await?;
                        return Ok(());
                    }
                }
            }
            let values:Vec<String>=sqlx::query_scalar("SELECT result FROM management_operations WHERE job_id=? AND step=? ORDER BY ordinal").bind(id).bind(index).fetch_all(&self.store.pool).await?;
            let data = json!(
                values
                    .iter()
                    .map(|v| serde_json::from_str::<Value>(v))
                    .collect::<std::result::Result<Vec<_>, _>>()?
            );
            self.step_done(id, index, &data).await?;
            variables["steps"][&key] = primary(&data);
        }
        self.job_state(id, "succeeded", None).await?;
        Ok(())
    }
    async fn cancelled(&self, id: &str) -> Result<bool> {
        let state: String = sqlx::query_scalar("SELECT status FROM management_jobs WHERE id=?")
            .bind(id)
            .fetch_one(&self.store.pool)
            .await?;
        if state == "cancel_requested" {
            self.job_state(
                id,
                "cancelled",
                Some("Stopped between operations; completed changes remain applied."),
            )
            .await?;
            return Ok(true);
        }
        Ok(false)
    }
    async fn step_done(&self, id: &str, index: i64, data: &Value) -> Result<()> {
        sqlx::query("UPDATE management_steps SET status='succeeded',result=?,detail=NULL WHERE job_id=? AND ordinal=?").bind(self.clean_json(&data)?).bind(id).bind(index).execute(&self.store.pool).await?;
        Ok(())
    }
    async fn step_failure(
        &self,
        id: &str,
        index: i64,
        key: &str,
        status: &str,
        error: &anyhow::Error,
    ) -> Result<()> {
        let detail = self.clean(&format!("Step {key}: {error:#}"));
        sqlx::query("UPDATE management_steps SET status=?,detail=? WHERE job_id=? AND ordinal=?")
            .bind(status)
            .bind(&detail)
            .bind(id)
            .bind(index)
            .execute(&self.store.pool)
            .await?;
        self.job_state(id, status, Some(&detail)).await
    }
    async fn job_state(&self, id: &str, status: &str, detail: Option<&str>) -> Result<()> {
        sqlx::query(
            "UPDATE management_jobs SET status=?,detail=?,updated_at=unixepoch(),notify=CASE WHEN ? IN ('failed','uncertain','paused','cancelled') AND json_extract(variables,'$.report_failure')=1 THEN 1 ELSE notify END WHERE id=?",
        )
        .bind(status)
        .bind(detail.map(|t| self.clean(t)))
        .bind(status)
        .bind(id)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }
    pub async fn command(&self, actor: Actor, args: JobArgs) -> Result<Value> {
        actor.require_owner()?;
        let guild = guild(actor)?;
        match args.operation {
            JobOperation::Submit => {
                self.submit(
                    actor,
                    args.name.as_deref().unwrap_or("Owner management job"),
                    args.steps.ok_or_else(|| anyhow::anyhow!("Supply steps"))?,
                    args.inputs.unwrap_or_default(),
                )
                .await
            }
            JobOperation::Preview => {
                let steps = args.steps.ok_or_else(|| anyhow::anyhow!("Supply steps"))?;
                validate_steps(&steps)?;
                Ok(
                    json!({"steps":steps,"executed":false,"notice":"Preview only; no job or Discord mutation. References and current permissions are validated on submission/execution."}),
                )
            }
            JobOperation::List => {
                let rows=sqlx::query("SELECT j.id,j.name,j.status,j.detail,COUNT(s.ordinal) total,COALESCE(SUM(s.status='succeeded'),0) completed FROM management_jobs j LEFT JOIN management_steps s ON s.job_id=j.id WHERE j.guild_id=? GROUP BY j.id ORDER BY j.created_at DESC LIMIT 15").bind(guild.to_string()).fetch_all(&self.store.pool).await?;
                Ok(
                    json!({"jobs":rows.iter().map(|r|json!({"id":r.get::<String,_>("id"),"name":r.get::<String,_>("name"),"status":r.get::<String,_>("status"),"detail":r.get::<Option<String>,_>("detail"),"completed":r.get::<i64,_>("completed"),"total":r.get::<i64,_>("total")})).collect::<Vec<_>>()}),
                )
            }
            operation => {
                let prefix = required(&args.id, "job ID")?;
                ensure!(
                    (8..=32).contains(&prefix.len())
                        && prefix.bytes().all(|b| b.is_ascii_hexdigit()),
                    "Use a full job ID or eight-character hexadecimal prefix"
                );
                let ids: Vec<String> = sqlx::query_scalar(
                    "SELECT id FROM management_jobs WHERE guild_id=? AND id LIKE ?",
                )
                .bind(guild.to_string())
                .bind(format!("{prefix}%"))
                .fetch_all(&self.store.pool)
                .await?;
                ensure!(
                    ids.len() == 1,
                    "Job ID is missing or ambiguous in this server"
                );
                let id = &ids[0];
                match operation {
                    JobOperation::Cancel => {
                        let changed=sqlx::query("UPDATE management_jobs SET status=CASE WHEN status='running' THEN 'cancel_requested' ELSE 'cancelled' END WHERE id=? AND status IN ('queued','running','paused','failed')").bind(id).execute(&self.store.pool).await?;
                        if changed.rows_affected() == 0 {
                            let status: String =
                                sqlx::query_scalar("SELECT status FROM management_jobs WHERE id=?")
                                    .bind(id)
                                    .fetch_one(&self.store.pool)
                                    .await?;
                            bail!(
                                "Job was not cancelled because its status is already {status}. Only queued, running, paused or failed jobs can be cancelled."
                            );
                        }
                    }
                    JobOperation::Resume => {
                        let changed=sqlx::query("UPDATE management_jobs SET status='queued',detail=NULL,notify=1 WHERE id=? AND status IN ('failed','paused') AND NOT EXISTS(SELECT 1 FROM management_operations WHERE job_id=? AND status IN ('unknown','attempting'))").bind(id).bind(id).execute(&self.store.pool).await?;
                        ensure!(
                            changed.rows_affected() == 1,
                            "Only verified failed/paused jobs can resume. Uncertain operations must be inspected and are never replayed."
                        );
                    }
                    _ => {}
                }
                let status: String =
                    sqlx::query_scalar("SELECT status FROM management_jobs WHERE id=?")
                        .bind(id)
                        .fetch_one(&self.store.pool)
                        .await?;
                let offset = i64::from(args.offset.unwrap_or(0));
                let limit = i64::from(args.limit.unwrap_or(10));
                ensure!((1..=25).contains(&limit), "Page limit must be 1–25");
                if matches!(operation, JobOperation::Operations) {
                    let key = required(&args.step_key, "step_key from show")?;
                    let total:i64=sqlx::query_scalar("SELECT COUNT(*) FROM management_operations o JOIN management_steps s ON s.job_id=o.job_id AND s.ordinal=o.step WHERE o.job_id=? AND s.step_key=?").bind(id).bind(key).fetch_one(&self.store.pool).await?;
                    let rows=sqlx::query("SELECT o.ordinal,o.operation,o.status,o.result,o.detail FROM management_operations o JOIN management_steps s ON s.job_id=o.job_id AND s.ordinal=o.step WHERE o.job_id=? AND s.step_key=? ORDER BY o.ordinal LIMIT ? OFFSET ?").bind(id).bind(key).bind(limit).bind(offset).fetch_all(&self.store.pool).await?;
                    return Ok(
                        json!({"job_id":id,"step_key":key,"total":total,"next_offset":(offset+limit<total).then_some(offset+limit),"operations":rows.iter().map(|r|{let op:Value=serde_json::from_str(&r.get::<String,_>("operation")).unwrap_or(Value::Null);let result:Value=r.get::<Option<String>,_>("result").and_then(|v|serde_json::from_str(&v).ok()).unwrap_or(Value::Null);json!({"ordinal":r.get::<i64,_>("ordinal"),"method":op["method"],"path":op["path"],"status":r.get::<String,_>("status"),"returned_id":result["id"],"detail":r.get::<Option<String>,_>("detail")})}).collect::<Vec<_>>()}),
                    );
                }
                let (total,completed):(i64,i64)=sqlx::query_as("SELECT COUNT(*),COALESCE(SUM(status='succeeded'),0) FROM management_steps WHERE job_id=?").bind(id).fetch_one(&self.store.pool).await?;
                let rows=sqlx::query("SELECT s.step_key,s.status,s.result,s.detail,(SELECT COUNT(*) FROM management_operations o WHERE o.job_id=s.job_id AND o.step=s.ordinal) total_ops,(SELECT COUNT(*) FROM management_operations o WHERE o.job_id=s.job_id AND o.step=s.ordinal AND o.status='succeeded') completed_ops FROM management_steps s WHERE s.job_id=? ORDER BY s.ordinal LIMIT ? OFFSET ?").bind(id).bind(limit).bind(offset).fetch_all(&self.store.pool).await?;
                Ok(
                    json!({"job_id":id,"status":status,"total_steps":total,"completed":completed,"next_offset":(offset+limit<total).then_some(offset+limit),"steps":rows.iter().map(|r|json!({"key":r.get::<String,_>("step_key"),"status":r.get::<String,_>("status"),"result":r.get::<Option<String>,_>("result").and_then(|s|serde_json::from_str::<Value>(&s).ok()),"detail":r.get::<Option<String>,_>("detail"),"total_operations":r.get::<i64,_>("total_ops"),"completed_operations":r.get::<i64,_>("completed_ops")})).collect::<Vec<_>>()}),
                )
            }
        }
    }
}
pub(crate) async fn prepare(
    store: &Store,
    actor: Actor,
    api: &dyn DiscordApi,
    tool: StepTool,
    action: Value,
    secrets: &[String],
) -> Result<Prepared> {
    match tool {
        StepTool::MessagePanel => {
            crate::panels::prepare(store, api, actor, serde_json::from_value(action)?, secrets)
                .await
        }
        StepTool::ServerActions => {
            tools::prepare(actor, api, serde_json::from_value(action)?).await
        }
        StepTool::ManageServer => {
            crate::management::prepare(actor, api, serde_json::from_value(action)?).await
        }
    }
}
fn primary(data: &Value) -> Value {
    data.as_array()
        .and_then(|a| a.first())
        .unwrap_or(data)
        .clone()
}
pub(crate) fn guild(actor: Actor) -> Result<u64> {
    actor.require_owner()?;
    actor
        .guild
        .ok_or_else(|| anyhow::anyhow!("Select a server before managing jobs"))
}
pub(crate) fn required<'a>(value: &'a Option<String>, name: &str) -> Result<&'a str> {
    value
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Supply {name}"))
}
fn valid_key(key: &str) -> Result<()> {
    ensure!(
        !key.is_empty()
            && key.len() <= 64
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        "Use 1–64 letters, digits, hyphens or underscores"
    );
    Ok(())
}
fn validate_steps(steps: &[Step]) -> Result<()> {
    ensure!((1..=250).contains(&steps.len()), "Supply 1–250 steps");
    let mut keys = HashSet::new();
    for step in steps {
        valid_key(&step.key)?;
        ensure!(keys.insert(&step.key), "Duplicate step key");
        let action = step.action.clone();
        let parsed = match step.tool {
            StepTool::MessagePanel => {
                serde_json::from_value::<crate::panels::PanelArgs>(action).map(drop)
            }
            StepTool::ServerActions => serde_json::from_value::<tools::Action>(action).map(drop),
            StepTool::ManageServer => {
                serde_json::from_value::<crate::management::Action>(action).map(drop)
            }
        };
        // Nothing is queued yet, so the model may correct the step and resubmit.
        parsed.map_err(|error| {
            crate::engine::ToolArgumentError(format!(
                "Step '{}' has an invalid action: {error}. A server_actions or manage_server step takes one action object that includes its \"action\" name, exactly as in a direct call. A message_panel step takes {{\"channel\":...,\"panel\":{{...}}}}.",
                step.key
            ))
        })?;
    }
    Ok(())
}
fn validate_references(value: &Value, variables: &Value, previous: &HashSet<String>) -> Result<()> {
    match value {
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some((_, tail)) = rest.split_once("{{") {
                let (path, after) = tail
                    .split_once("}}")
                    .ok_or_else(|| anyhow::anyhow!("Unclosed workflow placeholder"))?;
                if let Some(path) = path.strip_prefix("steps.") {
                    let key = path.split('.').next().unwrap_or_default();
                    ensure!(
                        previous.contains(key),
                        "Step reference {key} is missing or not earlier in the workflow"
                    );
                } else {
                    lookup(variables, path)?;
                }
                rest = after;
            }
        }
        Value::Array(values) => {
            for value in values {
                validate_references(value, variables, previous)?;
            }
        }
        Value::Object(values) => {
            for value in values.values() {
                validate_references(value, variables, previous)?;
            }
        }
        _ => {}
    }
    Ok(())
}
fn lookup<'a>(value: &'a Value, path: &str) -> Result<&'a str> {
    let mut item = value;
    for part in path.split('.') {
        item = item
            .get(part)
            .ok_or_else(|| anyhow::anyhow!("Missing workflow value {path}"))?;
    }
    item.as_str()
        .ok_or_else(|| anyhow::anyhow!("Workflow value {path} must be a string"))
}
fn expand(value: &Value, variables: &Value) -> Result<Value> {
    Ok(match value {
        Value::String(text) => {
            let mut rest = text.as_str();
            let mut out = String::new();
            while let Some((literal, tail)) = rest.split_once("{{") {
                out.push_str(literal);
                let (path, after) = tail
                    .split_once("}}")
                    .ok_or_else(|| anyhow::anyhow!("Unclosed placeholder"))?;
                out.push_str(lookup(variables, path)?);
                rest = after;
            }
            out.push_str(rest);
            json!(out)
        }
        Value::Array(values) => json!(
            values
                .iter()
                .map(|v| expand(v, variables))
                .collect::<Result<Vec<_>>>()?
        ),
        Value::Object(values) => Value::Object(
            values
                .iter()
                .map(|(key, value)| Ok((key.clone(), expand(value, variables)?)))
                .collect::<Result<_>>()?,
        ),
        other => other.clone(),
    })
}
