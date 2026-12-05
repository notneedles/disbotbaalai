use crate::{security::Actor, store::Store};
use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BudgetArgs {
    /// Omit settings to inspect the current UTC month's ledger.
    pub monthly_limit_usd: Option<u32>,
    /// Send 80/90/100 percent alerts to this authenticated conversation.
    pub alerts_here: Option<bool>,
    /// Reconcile an uncertain reservation only after checking the provider's usage.
    pub reconcile_id: Option<String>,
    pub charged_microusd: Option<u64>,
}

#[derive(Clone)]
pub struct Budget {
    store: Store,
}
impl Budget {
    pub fn new(store: Store) -> Self {
        Self { store }
    }
    pub async fn recover(&self) -> Result<()> {
        sqlx::query("UPDATE ai_usage SET status='unknown' WHERE status='reserved'")
            .execute(&self.store.pool)
            .await?;
        Ok(())
    }
    pub async fn reserve(&self, max_output: u64) -> Result<String> {
        // Reserve the full 1M-token context at the published long-prompt rates
        // instead of guessing token counts from characters or signed thinking.
        let reserved = cost(1_000_000, 0, max_output)?;
        let mut tx = self.store.pool.begin().await?;
        let month: String = sqlx::query_scalar("SELECT strftime('%Y-%m','now')")
            .fetch_one(&mut *tx)
            .await?;
        let limit: i64 =
            sqlx::query_scalar("SELECT limit_microusd FROM ai_budget_settings WHERE id=1")
                .fetch_one(&mut *tx)
                .await?;
        let used:i64=sqlx::query_scalar("SELECT COALESCE(SUM(CASE WHEN status IN ('reserved','unknown') THEN reserved_microusd ELSE charged_microusd END),0) FROM ai_usage WHERE month=?").bind(&month).fetch_one(&mut *tx).await?;
        ensure!(
            used.checked_add(reserved)
                .is_some_and(|total| total <= limit),
            "The bot's monthly AI budget cannot cover another reserved request. The owner can inspect ai_budget; ordinary ticket and welcome handlers remain available."
        );
        let id = uuid::Uuid::new_v4().simple().to_string();
        sqlx::query(
            "INSERT INTO ai_usage(id,month,status,reserved_microusd) VALUES(?,?,'reserved',?)",
        )
        .bind(&id)
        .bind(month)
        .bind(reserved)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }
    pub async fn finish(&self, id: &str, usage: Option<&Value>, rejected: bool) -> Result<()> {
        let mut tx = self.store.pool.begin().await?;
        if let Some(usage) = usage.filter(|u| {
            u["input_tokens"].as_u64().is_some() && u["output_tokens"].as_u64().is_some()
        }) {
            let cache_read = usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
            let cache_write = usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
            // The prompt is every input token, cached or not.
            let input = usage["input_tokens"]
                .as_u64()
                .unwrap()
                .saturating_add(cache_read);
            let output = usage["output_tokens"].as_u64().unwrap();
            let charged = cost(input, cache_write, output)?;
            let input = input.saturating_add(cache_write);
            sqlx::query("UPDATE ai_usage SET status='settled',charged_microusd=?,input_tokens=?,output_tokens=?,cached_tokens=?,reasoning_tokens=? WHERE id=? AND status='reserved'")
                .bind(charged).bind(i64::try_from(input)?).bind(i64::try_from(output)?).bind(usage["cache_read_input_tokens"].as_i64()).bind(usage["output_tokens_details"]["thinking_tokens"].as_i64()).bind(id).execute(&mut *tx).await?;
        } else {
            sqlx::query("UPDATE ai_usage SET status=? WHERE id=? AND status='reserved'")
                .bind(if rejected { "rejected" } else { "unknown" })
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.alerts().await
    }
    async fn alerts(&self) -> Result<()> {
        let Some(actor) = sqlx::query_scalar::<_, Option<String>>(
            "SELECT report_actor FROM ai_budget_settings WHERE id=1",
        )
        .fetch_one(&self.store.pool)
        .await?
        else {
            return Ok(());
        };
        let actor: Actor = serde_json::from_str(&actor)?;
        actor.require_owner()?;
        let mut tx = self.store.pool.begin().await?;
        let (month, limit): (String, i64) = sqlx::query_as(
            "SELECT strftime('%Y-%m','now'),limit_microusd FROM ai_budget_settings WHERE id=1",
        )
        .fetch_one(&mut *tx)
        .await?;
        let used:i64=sqlx::query_scalar("SELECT COALESCE(SUM(CASE WHEN status IN ('reserved','unknown') THEN reserved_microusd ELSE charged_microusd END),0) FROM ai_usage WHERE month=?").bind(&month).fetch_one(&mut *tx).await?;
        for threshold in [80, 90, 100] {
            if used.saturating_mul(100) >= limit.saturating_mul(threshold) {
                let row = sqlx::query(
                    "INSERT OR IGNORE INTO ai_budget_alerts(month,threshold) VALUES(?,?)",
                )
                .bind(&month)
                .bind(threshold)
                .execute(&mut *tx)
                .await?;
                if row.rows_affected() == 1 {
                    sqlx::query("INSERT INTO notification_outbox(id,actor,content) VALUES(?,?,?)").bind(uuid::Uuid::new_v4().simple().to_string()).bind(serde_json::to_string(&actor)?).bind(format!("AI budget alert: {threshold}% of the bot's conservative monthly limit reached ({month}). Ask me for AI budget usage. Uncertain requests remain reserved.")).execute(&mut *tx).await?;
                }
            }
        }
        tx.commit().await?;
        Ok(())
    }
    pub async fn configure(&self, actor: Actor, args: BudgetArgs) -> Result<Value> {
        actor.require_owner()?;
        ensure!(
            args.reconcile_id.is_some() == args.charged_microusd.is_some(),
            "Reconciliation needs both reconcile_id and verified charged_microusd"
        );
        let mut tx = self.store.pool.begin().await?;
        if let Some(limit) = args.monthly_limit_usd {
            ensure!(
                (1..=10000).contains(&limit),
                "Monthly limit must be $1–$10,000."
            );
            sqlx::query("UPDATE ai_budget_settings SET limit_microusd=? WHERE id=1")
                .bind(i64::from(limit) * 1_000_000)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(enabled) = args.alerts_here {
            ensure!(
                !enabled || actor.guild.is_some(),
                "Select a server and report channel for alerts."
            );
            sqlx::query("UPDATE ai_budget_settings SET report_actor=? WHERE id=1")
                .bind(if enabled {
                    Some(serde_json::to_string(&actor)?)
                } else {
                    None
                })
                .execute(&mut *tx)
                .await?;
        }
        if let Some(id) = args.reconcile_id {
            let charged = i64::try_from(
                args.charged_microusd
                    .ok_or_else(|| anyhow::anyhow!("Supply the verified charged_microusd."))?,
            )?;
            let changed=sqlx::query("UPDATE ai_usage SET status='reconciled',charged_microusd=? WHERE id=? AND status='unknown' AND reserved_microusd>=?").bind(charged).bind(id).bind(charged).execute(&mut *tx).await?;
            ensure!(
                changed.rows_affected() == 1,
                "Unknown reservation not found, or charge exceeds the reserved bound."
            );
        }
        let limit: i64 =
            sqlx::query_scalar("SELECT limit_microusd FROM ai_budget_settings WHERE id=1")
                .fetch_one(&mut *tx)
                .await?;
        let month: String = sqlx::query_scalar("SELECT strftime('%Y-%m','now')")
            .fetch_one(&mut *tx)
            .await?;
        let rows=sqlx::query("SELECT status,COUNT(*) calls,COALESCE(SUM(charged_microusd),0) charged,COALESCE(SUM(reserved_microusd),0) reserved,COALESCE(SUM(input_tokens),0) input,COALESCE(SUM(output_tokens),0) output FROM ai_usage WHERE month=? GROUP BY status").bind(&month).fetch_all(&mut *tx).await?;
        let totals:Vec<_>=rows.iter().map(|r|json!({"status":r.get::<String,_>("status"),"calls":r.get::<i64,_>("calls"),"charged_microusd":r.get::<i64,_>("charged"),"reserved_microusd":r.get::<i64,_>("reserved"),"input_tokens":r.get::<i64,_>("input"),"output_tokens":r.get::<i64,_>("output")})).collect();
        let unknown:Vec<String>=sqlx::query_scalar("SELECT id FROM ai_usage WHERE month=? AND status='unknown' ORDER BY created_at DESC LIMIT 20").bind(&month).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        self.alerts().await?;
        Ok(
            json!({"month_utc":month,"limit_usd":limit as f64/1_000_000.,"totals":totals,"unknown_reservations":unknown,"model":crate::config::MODEL,"effort":crate::config::EFFORT,"accounting":"Conservative upper-bound estimates at published standard rates, using the higher rate card for prompts over 100,000 tokens; cache discounts ignored. This ledger starts with this release and is not your account-wide invoice. A full-context reservation precedes every request; cancelled or uncertain requests stay reserved until the owner reconciles provider usage."}),
        )
    }
}
// Micro-dollars at the published per-million rates: $0.10 input / $0.50 output
// for prompts up to 100,000 tokens, $0.50 / $2.50 beyond. Cache reads are billed
// as plain input and cache writes at the one-hour rate, so this never undercounts.
fn cost(input: u64, cache_write: u64, output: u64) -> Result<i64> {
    let long_prompt = input.saturating_add(cache_write) > 100_000;
    let (input_rate, output_rate) = if long_prompt {
        (500_000, 2_500_000)
    } else {
        (100_000, 500_000)
    };
    let amount = input
        .checked_mul(input_rate)
        .and_then(|v| v.checked_add(cache_write.checked_mul(input_rate * 2)?))
        .and_then(|v| v.checked_add(output.checked_mul(output_rate)?))
        .ok_or_else(|| anyhow::anyhow!("Token cost overflow"))?;
    Ok(i64::try_from(amount.div_ceil(1_000_000))?)
}

#[cfg(test)]
mod tests {
    use super::cost;
    #[test]
    fn rate_card_follows_the_whole_prompt_length() {
        assert_eq!(cost(1000, 0, 2000).unwrap(), 1100);
        assert_eq!(cost(100_000, 0, 0).unwrap(), 10_000);
        assert_eq!(cost(100_001, 0, 0).unwrap(), 50_001);
        assert_eq!(cost(90_000, 20_000, 1000).unwrap(), 45_000 + 20_000 + 2500);
        assert_eq!(cost(1_000_000, 0, 32768).unwrap(), 581_920);
        assert!(cost(u64::MAX, 0, 0).is_err());
    }
}
