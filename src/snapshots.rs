use crate::{
    discord::{self, DiscordApi, World},
    jobs::{self, JobService, Step, StepTool},
    security::Actor,
    store::Store,
    tools::Prepared,
};
use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotOperation {
    List,
    Show,
    Restore,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SnapshotArgs {
    pub operation: SnapshotOperation,
    pub id: Option<String>,
}
pub async fn command(service: &JobService, actor: Actor, args: SnapshotArgs) -> Result<Value> {
    actor.require_owner()?;
    let guild = jobs::guild(actor)?;
    if matches!(args.operation, SnapshotOperation::List) {
        let rows=sqlx::query("SELECT id,job_id,step,created_at FROM configuration_snapshots WHERE guild_id=? ORDER BY created_at DESC LIMIT 25").bind(guild.to_string()).fetch_all(&service.store.pool).await?;
        return Ok(
            json!({"snapshots":rows.iter().map(|r|json!({"id":r.get::<String,_>("id"),"job_id":r.get::<Option<String>,_>("job_id"),"step":r.get::<Option<i64>,_>("step"),"created_at":r.get::<i64,_>("created_at")})).collect::<Vec<_>>(),"supported":"Channel settings/overwrites, role settings/positions and role memberships. Deletions and message removals cannot be undone."}),
        );
    }
    let id = jobs::required(&args.id, "snapshot ID")?;
    let data: String = sqlx::query_scalar(
        "SELECT inverse_steps FROM configuration_snapshots WHERE id=? AND guild_id=?",
    )
    .bind(id)
    .bind(guild.to_string())
    .fetch_optional(&service.store.pool)
    .await?
    .ok_or_else(|| anyhow::anyhow!("Snapshot not found in this server"))?;
    let steps: Vec<Step> = serde_json::from_str(&data)?;
    if matches!(args.operation, SnapshotOperation::Show) {
        return Ok(json!({"snapshot_id":id,"restore_steps":steps,"executed":false}));
    }
    service
        .submit_literal(actor, &format!("Restore snapshot {id}"), steps)
        .await
}

pub async fn capture(
    store: &Store,
    api: &dyn DiscordApi,
    actor: Actor,
    job: &str,
    index: i64,
    p: &Prepared,
    world: &World,
) -> Result<()> {
    actor.require_owner()?;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM configuration_snapshots WHERE job_id=? AND step=?",
    )
    .bind(job)
    .bind(index)
    .fetch_one(&store.pool)
    .await?;
    if count > 0 {
        return Ok(());
    }
    let mut actions = Vec::new();
    for op in &p.operations {
        let parts: Vec<_> = op.path.trim_matches('/').split('/').collect();
        if parts.len() == 2 && parts[0] == "channels" && op.method == "PATCH" {
            let id = discord::parse_id(parts[1])?;
            // Threads are not in the server's channel list and are not
            // snapshotted. A missing ordinary channel was already rejected by
            // the step's permission guards in `validated_world`.
            let Ok(current) = world.channel(id) else {
                continue;
            };
            let body = op.body.as_ref().unwrap_or(&Value::Null);
            if matches!(current["type"].as_u64(), Some(10..=12)) {
                continue;
            }
            let mut action = json!({"action":"edit_channel","channel":id.to_string()});
            for (from, to) in [
                ("name", "name"),
                ("position", "position"),
                ("nsfw", "nsfw"),
                ("rate_limit_per_user", "slowmode"),
                ("bitrate", "bitrate"),
                ("user_limit", "user_limit"),
            ] {
                if body.get(from).is_some()
                    && let Some(value) = current.get(from)
                {
                    action[to] = value.clone();
                }
            }
            if body.get("topic").is_some() {
                action["topic"] = json!(current["topic"].as_str().unwrap_or(""));
            }
            if body.get("parent_id").is_some() {
                action["parent"] = json!(current["parent_id"].as_str().unwrap_or("none"));
            }
            if action.as_object().unwrap().len() > 2 {
                actions.push(action);
            }
            if body.get("permission_overwrites").is_some() {
                let old = current["permission_overwrites"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for overwrite in &old {
                    actions.push(overwrite_action(id, overwrite, false)?);
                }
                for overwrite in body["permission_overwrites"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if !old.iter().any(|old| old["id"] == overwrite["id"]) {
                        actions.push(overwrite_action(id, overwrite, true)?);
                    }
                }
            }
        } else if parts.len() == 4
            && parts[0] == "channels"
            && parts[2] == "permissions"
            && matches!(op.method.as_str(), "PUT" | "DELETE")
        {
            let id = discord::parse_id(parts[1])?;
            let target = parts[3];
            let current = world.channel(id)?["permission_overwrites"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|value| value["id"].as_str() == Some(target));
            if let Some(old) = current {
                actions.push(overwrite_action(id, old, false)?);
            } else if let Some(body) = &op.body {
                let mut entry = body.clone();
                entry["id"] = json!(target);
                actions.push(overwrite_action(id, &entry, true)?);
            }
        } else if parts.len() == 4
            && parts[0] == "guilds"
            && parts[2] == "roles"
            && op.method == "PATCH"
        {
            let id = discord::parse_id(parts[3])?;
            let role = world.role(id)?;
            let mut action = json!({"action":"edit_role","role":id.to_string()});
            for field in ["name", "permissions", "color", "hoist", "mentionable"] {
                if op
                    .body
                    .as_ref()
                    .is_some_and(|body| body.get(field).is_some())
                    && let Some(value) = role.get(field)
                {
                    action[field] = value.clone();
                }
            }
            if action.as_object().unwrap().len() > 2 {
                actions.push(action);
            }
        } else if parts.len() == 3
            && parts[0] == "guilds"
            && parts[2] == "roles"
            && op.method == "PATCH"
        {
            for entry in op
                .body
                .as_ref()
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let id = discord::id(entry)?;
                let role = world.role(id)?;
                actions.push(
                    json!({"action":"edit_role","role":id.to_string(),"position":role["position"]}),
                );
            }
        } else if parts.len() == 6
            && parts[0] == "guilds"
            && parts[2] == "members"
            && parts[4] == "roles"
            && matches!(op.method.as_str(), "PUT" | "DELETE")
        {
            let member = world.member(api, parts[3]).await?;
            let existed = member["roles"]
                .as_array()
                .is_some_and(|roles| roles.iter().any(|role| role.as_str() == Some(parts[5])));
            actions.push(
                json!({"action":"member_role","member":parts[3],"role":parts[5],"remove":!existed}),
            );
        }
    }
    if actions.is_empty() {
        return Ok(());
    }
    ensure!(
        actions.len() <= 250,
        "Snapshot would require more than 250 restore steps"
    );
    let steps: Vec<_> = actions
        .into_iter()
        .enumerate()
        .map(|(i, action)| Step {
            key: format!("restore_{i}"),
            tool: StepTool::ServerActions,
            action,
        })
        .collect();
    sqlx::query("INSERT INTO configuration_snapshots(id,guild_id,job_id,step,inverse_steps) VALUES(?,?,?,?,?)").bind(uuid::Uuid::new_v4().simple().to_string()).bind(p.guild.to_string()).bind(job).bind(index).bind(serde_json::to_string(&steps)?).execute(&store.pool).await?;
    Ok(())
}
fn overwrite_action(channel: u64, overwrite: &Value, remove: bool) -> Result<Value> {
    Ok(
        json!({"action":"permission_overwrite","channel":channel.to_string(),"target":discord::id(overwrite)?.to_string(),"kind":if overwrite["type"]==1{"member"}else{"role"},"allow":overwrite["allow"].as_str().unwrap_or("0"),"deny":overwrite["deny"].as_str().unwrap_or("0"),"remove":remove}),
    )
}
