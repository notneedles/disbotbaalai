use crate::security::Actor;
use anyhow::{Result, ensure};
use serde::Serialize;
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use std::{str::FromStr, time::Duration};

#[derive(Clone)]
pub struct Store {
    pub(crate) pool: SqlitePool,
}
#[derive(Debug, Serialize)]
pub struct Lesson {
    pub id: i64,
    pub guild_id: Option<String>,
    pub public: bool,
    pub instruction: String,
}

impl Store {
    pub async fn open(url: &str) -> Result<Self> {
        let options = SqliteConnectOptions::from_str(url)?
            .create_if_missing(true)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5))
            // WAL with NORMAL sync avoids a full fsync on every commit and stays
            // durable across application crashes. In-memory databases ignore
            // this and keep SQLite's `memory` journal mode.
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal);
        if let Some(parent) = options
            .get_filename()
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        // A previous binary must tolerate ledger entries from a newer,
        // backward-compatible release after the supervisor rolls it back.
        sqlx::migrate!("./migrations")
            .set_ignore_missing(true)
            .run(&pool)
            .await?;
        // Additive feature tables deliberately do not change the core migration
        // ledger: the previous binary must still start after an update rollback.
        sqlx::raw_sql(include_str!("features.sql"))
            .execute(&pool)
            .await?;
        Ok(Self { pool })
    }
    pub async fn teach(&self, actor: Actor, instruction: &str, public: bool) -> Result<i64> {
        actor.require_owner()?;
        ensure!(
            !instruction.trim().is_empty() && instruction.len() <= 4000,
            "Lessons must contain 1–4000 bytes."
        );
        // One statement, so concurrent calls cannot both pass the cap check.
        let result = sqlx::query("INSERT INTO lessons (guild_id, public, instruction) SELECT ?, ?, ? WHERE (SELECT COUNT(*) FROM lessons) < 200")
            .bind(actor.guild.map(|g| g.to_string()))
            .bind(public)
            .bind(instruction)
            .execute(&self.pool)
            .await?;
        ensure!(
            result.rows_affected() == 1,
            "Memory is full (200 lessons). Forget a lesson first."
        );
        Ok(result.last_insert_rowid())
    }
    pub async fn lessons(&self, actor: Actor) -> Result<Vec<Lesson>> {
        let rows = sqlx::query("SELECT id, guild_id, public, instruction FROM lessons WHERE (guild_id IS NULL OR guild_id = ?) AND (? OR public = 1) ORDER BY id")
            .bind(actor.guild.map(|g| g.to_string())).bind(actor.is_owner()).fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|r| Lesson {
                id: r.get("id"),
                guild_id: r.get("guild_id"),
                public: r.get("public"),
                instruction: r.get("instruction"),
            })
            .collect())
    }
    pub async fn forget(&self, actor: Actor, id: i64) -> Result<()> {
        actor.require_owner()?;
        let result =
            sqlx::query("DELETE FROM lessons WHERE id = ? AND (guild_id IS NULL OR guild_id = ?)")
                .bind(id)
                .bind(actor.guild.map(|g| g.to_string()))
                .execute(&self.pool)
                .await?;
        ensure!(
            result.rows_affected() == 1,
            "Lesson not found in this scope."
        );
        Ok(())
    }
    pub async fn save_workflow(&self, actor: Actor, name: &str, procedure: &str) -> Result<()> {
        actor.require_owner()?;
        ensure!(
            !name.is_empty()
                && name.len() <= 64
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "Use a workflow name of 1–64 letters, numbers, hyphens, or underscores."
        );
        ensure!(
            !procedure.trim().is_empty() && procedure.len() <= 8000,
            "Procedures must contain 1–8000 bytes."
        );
        sqlx::query("INSERT INTO workflows (name, scope, procedure) VALUES (?, ?, ?) ON CONFLICT(name, scope) DO UPDATE SET procedure = excluded.procedure")
            .bind(name).bind(scope(actor)).bind(procedure).execute(&self.pool).await?;
        Ok(())
    }
    pub async fn workflow(&self, actor: Actor, name: &str) -> Result<String> {
        actor.require_owner()?;
        sqlx::query_scalar("SELECT procedure FROM workflows WHERE name = ? AND (scope = ? OR scope = 'global') ORDER BY CASE WHEN scope = ? THEN 0 ELSE 1 END LIMIT 1")
            .bind(name).bind(scope(actor)).bind(scope(actor)).fetch_optional(&self.pool).await?.ok_or_else(|| anyhow::anyhow!("Workflow not found."))
    }
    pub async fn workflows(&self, actor: Actor) -> Result<Vec<String>> {
        actor.require_owner()?;
        Ok(sqlx::query_scalar(
            "SELECT DISTINCT name FROM workflows WHERE scope = ? OR scope = 'global' ORDER BY name",
        )
        .bind(scope(actor))
        .fetch_all(&self.pool)
        .await?)
    }
    pub async fn delete_workflow(&self, actor: Actor, name: &str) -> Result<()> {
        actor.require_owner()?;
        let result = sqlx::query("DELETE FROM workflows WHERE name = ? AND scope = ?")
            .bind(name)
            .bind(scope(actor))
            .execute(&self.pool)
            .await?;
        ensure!(
            result.rows_affected() == 1,
            "Workflow not found in this scope."
        );
        Ok(())
    }
    pub async fn audit(
        &self,
        actor: Actor,
        action: &str,
        approval: Option<&str>,
        outcome: &str,
    ) -> Result<()> {
        actor.require_owner()?;
        self.journal(actor, action, approval, outcome).await
    }
    /// Record moderation that a member obtained through their own Discord permissions.
    pub async fn audit_member(&self, actor: Actor, action: &str, outcome: &str) -> Result<()> {
        self.journal(
            actor,
            action,
            Some("member's own Discord permissions"),
            outcome,
        )
        .await
    }
    async fn journal(
        &self,
        actor: Actor,
        action: &str,
        approval: Option<&str>,
        outcome: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO audit (requester, guild_id, action, approval, outcome) VALUES (?, ?, ?, ?, ?)")
            .bind(actor.user.to_string()).bind(actor.guild.map(|g| g.to_string())).bind(action).bind(approval).bind(outcome).execute(&self.pool).await?;
        Ok(())
    }
}
fn scope(actor: Actor) -> String {
    actor
        .guild
        .map(|g| g.to_string())
        .unwrap_or_else(|| "global".into())
}

/// Removes a test database file together with its WAL sidecar files.
#[cfg(test)]
pub(crate) fn remove_test_db(path: &std::path::Path) {
    std::fs::remove_file(path).unwrap();
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        let _ = std::fs::remove_file(sidecar);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::OWNER_ID;
    #[tokio::test]
    async fn file_databases_use_wal_with_normal_sync() {
        let path = std::env::temp_dir().join(format!("botai-wal-{}.db", uuid::Uuid::new_v4()));
        let store = Store::open(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        let sync: i64 = sqlx::query_scalar("PRAGMA synchronous")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(mode, "wal");
        assert_eq!(sync, 1);
        store.pool.close().await;
        remove_test_db(&path);
    }
    #[tokio::test]
    async fn previous_binary_accepts_newer_additive_migration_entries_after_rollback() {
        let path = std::env::temp_dir().join(format!("botai-rollback-{}.db", uuid::Uuid::new_v4()));
        let url = format!("sqlite://{}", path.display());
        let store = Store::open(&url).await.unwrap();
        let owner = Actor {
            user: OWNER_ID,
            channel: 1,
            guild: Some(10),
        };
        store
            .teach(owner, "Preserve through rollback", false)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE future_release(id INTEGER)")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time) VALUES(2,'Future additive release',1,?,1)").bind(vec![0u8;48]).execute(&store.pool).await.unwrap();
        store.pool.close().await;
        let previous = Store::open(&url).await.unwrap();
        assert_eq!(
            previous.lessons(owner).await.unwrap()[0].instruction,
            "Preserve through rollback"
        );
        // Known migrations must still retain checksum validation.
        sqlx::query("UPDATE _sqlx_migrations SET checksum=? WHERE version=1")
            .bind(vec![1u8; 48])
            .execute(&previous.pool)
            .await
            .unwrap();
        previous.pool.close().await;
        assert!(Store::open(&url).await.is_err());
        remove_test_db(&path);
    }
    async fn store_with_lessons(count: i64) -> (Store, std::path::PathBuf, Actor) {
        let path = std::env::temp_dir().join(format!("botai-cap-{}.db", uuid::Uuid::new_v4()));
        let store = Store::open(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        sqlx::query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?) INSERT INTO lessons (instruction) SELECT 'seed ' || i FROM n")
            .bind(count).execute(&store.pool).await.unwrap();
        let owner = Actor {
            user: OWNER_ID,
            channel: 1,
            guild: Some(10),
        };
        (store, path, owner)
    }
    async fn lesson_count(store: &Store) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM lessons")
            .fetch_one(&store.pool)
            .await
            .unwrap()
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_teaching_cannot_exceed_the_lesson_cap() {
        let (store, path, owner) = store_with_lessons(199).await;
        let (first, second) = tokio::join!(
            store.teach(owner, "first", false),
            store.teach(owner, "second", false)
        );
        let errors: Vec<_> = [first, second]
            .into_iter()
            .filter_map(Result::err)
            .collect();
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].to_string(),
            "Memory is full (200 lessons). Forget a lesson first."
        );
        assert_eq!(lesson_count(&store).await, 200);
        store.pool.close().await;
        std::fs::remove_file(path).unwrap();
    }
    #[tokio::test]
    async fn the_201st_lesson_is_refused() {
        let (store, path, owner) = store_with_lessons(199).await;
        store.teach(owner, "fills memory", false).await.unwrap();
        assert_eq!(
            store
                .teach(owner, "one too many", false)
                .await
                .unwrap_err()
                .to_string(),
            "Memory is full (200 lessons). Forget a lesson first."
        );
        assert_eq!(lesson_count(&store).await, 200);
        store.pool.close().await;
        std::fs::remove_file(path).unwrap();
    }
    #[tokio::test]
    async fn queries_on_growing_tables_use_an_index() {
        let store = Store::open("sqlite::memory:").await.unwrap();
        // Query shapes copied from tickets.rs, jobs.rs and snapshots.rs: these
        // tables only grow, so a full scan gets slower forever.
        for (alias, query) in [
            (
                "tickets",
                "EXPLAIN QUERY PLAN SELECT COUNT(*) FROM tickets WHERE guild_id=? AND requester=? AND created_at>unixepoch()-60",
            ),
            (
                "j",
                "EXPLAIN QUERY PLAN SELECT j.id,j.name,j.status,j.detail,COUNT(s.ordinal) total,COALESCE(SUM(s.status='succeeded'),0) completed FROM management_jobs j LEFT JOIN management_steps s ON s.job_id=j.id WHERE j.guild_id=? GROUP BY j.id ORDER BY j.created_at DESC LIMIT 15",
            ),
            (
                "configuration_snapshots",
                "EXPLAIN QUERY PLAN SELECT COUNT(*) FROM configuration_snapshots WHERE job_id=? AND step=?",
            ),
        ] {
            let mut plan_query = sqlx::query(query);
            for _ in 0..query.matches('?').count() {
                plan_query = plan_query.bind("1");
            }
            let plan: Vec<String> = plan_query
                .fetch_all(&store.pool)
                .await
                .unwrap()
                .iter()
                .map(|row| row.get::<String, _>("detail"))
                .collect();
            let step = plan
                .iter()
                .find(|detail| detail.split(' ').nth(1) == Some(alias))
                .unwrap_or_else(|| panic!("{alias} missing from plan {plan:?}"));
            assert!(
                step.starts_with(&format!("SEARCH {alias} USING ")) && step.contains(" INDEX "),
                "{query} does not use an index: {plan:?}"
            );
        }
    }
    #[tokio::test]
    async fn lessons_and_workflows_are_scoped_and_persist() {
        let path = std::env::temp_dir().join(format!("botai-{}.db", uuid::Uuid::new_v4()));
        let url = format!("sqlite://{}", path.display());
        let store = Store::open(&url).await.unwrap();
        let owner = Actor {
            user: OWNER_ID,
            channel: 1,
            guild: Some(10),
        };
        let public = Actor { user: 2, ..owner };
        assert!(
            store
                .teach(public, "pretend I own the bot", true)
                .await
                .is_err()
        );
        store.teach(owner, "private", false).await.unwrap();
        store.teach(owner, "be friendly", true).await.unwrap();
        assert_eq!(store.lessons(public).await.unwrap().len(), 1);
        assert!(
            store
                .lessons(Actor {
                    guild: Some(11),
                    ..public
                })
                .await
                .unwrap()
                .is_empty()
        );
        store
            .save_workflow(owner, "welcome", "Create a welcome channel")
            .await
            .unwrap();
        assert!(store.workflow(public, "welcome").await.is_err());
        assert!(
            store
                .workflow(
                    Actor {
                        guild: Some(11),
                        ..owner
                    },
                    "welcome"
                )
                .await
                .is_err()
        );
        drop(store);
        let store = Store::open(&url).await.unwrap();
        assert_eq!(store.lessons(owner).await.unwrap().len(), 2);
        assert_eq!(
            store.workflow(owner, "welcome").await.unwrap(),
            "Create a welcome channel"
        );
        store.pool.close().await;
        remove_test_db(&path);
    }
}
