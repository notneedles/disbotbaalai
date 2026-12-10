CREATE TABLE IF NOT EXISTS ticket_panels (
    id TEXT PRIMARY KEY,
    guild_id TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    message_id TEXT,
    config TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'preparing',
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE TABLE IF NOT EXISTS tickets (
    id TEXT PRIMARY KEY,
    panel_id TEXT NOT NULL REFERENCES ticket_panels(id),
    guild_id TEXT NOT NULL,
    requester TEXT NOT NULL,
    channel_id TEXT,
    message_id TEXT,
    status TEXT NOT NULL DEFAULT 'creating',
    detail TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE UNIQUE INDEX IF NOT EXISTS one_active_ticket_per_member
    ON tickets(guild_id, requester) WHERE status IN ('creating','open','closing','unknown');
CREATE TABLE IF NOT EXISTS capability_jobs (
    id TEXT PRIMARY KEY,
    requester TEXT NOT NULL,
    guild_id TEXT,
    channel_id TEXT NOT NULL,
    goal TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'planning',
    update_id TEXT,
    detail TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE TABLE IF NOT EXISTS welcome_configs (
    guild_id TEXT PRIMARY KEY,
    config TEXT NOT NULL,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE TABLE IF NOT EXISTS welcome_deliveries (
    guild_id TEXT NOT NULL,
    member_id TEXT NOT NULL,
    joined_at TEXT NOT NULL,
    status TEXT NOT NULL,
    message_id TEXT,
    detail TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (guild_id, member_id, joined_at)
);

CREATE TABLE IF NOT EXISTS management_jobs (
 id TEXT PRIMARY KEY, actor TEXT NOT NULL, guild_id TEXT NOT NULL, channel_id TEXT NOT NULL,
 name TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'queued', variables TEXT NOT NULL DEFAULT '{}',
 detail TEXT, notify INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL DEFAULT (unixepoch()), updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE TABLE IF NOT EXISTS management_steps (
 job_id TEXT NOT NULL REFERENCES management_jobs(id), ordinal INTEGER NOT NULL, step_key TEXT NOT NULL,
 definition TEXT NOT NULL, prepared TEXT, status TEXT NOT NULL DEFAULT 'pending', result TEXT, detail TEXT,
 PRIMARY KEY(job_id,ordinal), UNIQUE(job_id,step_key)
);
CREATE TABLE IF NOT EXISTS management_operations (
 job_id TEXT NOT NULL, step INTEGER NOT NULL, ordinal INTEGER NOT NULL,
 operation TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending', result TEXT, detail TEXT,
 PRIMARY KEY(job_id,step,ordinal), FOREIGN KEY(job_id,step) REFERENCES management_steps(job_id,ordinal)
);
CREATE TABLE IF NOT EXISTS workflow_templates (name TEXT NOT NULL, scope TEXT NOT NULL, definition TEXT NOT NULL, PRIMARY KEY(name,scope));
CREATE TABLE IF NOT EXISTS server_aliases (guild_id TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, resource_id TEXT NOT NULL, PRIMARY KEY(guild_id,name));
CREATE TABLE IF NOT EXISTS configuration_snapshots (id TEXT PRIMARY KEY, guild_id TEXT NOT NULL, job_id TEXT, step INTEGER, inverse_steps TEXT NOT NULL, created_at INTEGER NOT NULL DEFAULT (unixepoch()));
CREATE TABLE IF NOT EXISTS notification_outbox (id TEXT PRIMARY KEY, actor TEXT NOT NULL, content TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'queued', detail TEXT, created_at INTEGER NOT NULL DEFAULT (unixepoch()));
CREATE TABLE IF NOT EXISTS ticket_details (ticket_id TEXT PRIMARY KEY REFERENCES tickets(id), assignee TEXT, priority TEXT NOT NULL DEFAULT 'normal', state TEXT NOT NULL DEFAULT 'active', last_activity INTEGER NOT NULL DEFAULT (unixepoch()), alerted_at INTEGER);
CREATE TABLE IF NOT EXISTS ticket_exports (id TEXT PRIMARY KEY, guild_id TEXT NOT NULL, creator TEXT NOT NULL, filename TEXT NOT NULL, content TEXT NOT NULL, created_at INTEGER NOT NULL DEFAULT (unixepoch()));
CREATE TABLE IF NOT EXISTS automations (id TEXT PRIMARY KEY, guild_id TEXT NOT NULL, actor TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, config TEXT NOT NULL, next_run INTEGER, interval_seconds INTEGER, enabled INTEGER NOT NULL DEFAULT 1);
CREATE TABLE IF NOT EXISTS automation_runs (automation_id TEXT NOT NULL, occurrence TEXT NOT NULL, status TEXT NOT NULL, detail TEXT, PRIMARY KEY(automation_id,occurrence));
CREATE TABLE IF NOT EXISTS ai_budget_settings (id INTEGER PRIMARY KEY CHECK(id=1), limit_microusd INTEGER NOT NULL DEFAULT 100000000, report_actor TEXT);
INSERT OR IGNORE INTO ai_budget_settings(id) VALUES(1);
CREATE TABLE IF NOT EXISTS ai_usage (id TEXT PRIMARY KEY, month TEXT NOT NULL, status TEXT NOT NULL, reserved_microusd INTEGER NOT NULL, charged_microusd INTEGER NOT NULL DEFAULT 0, input_tokens INTEGER, output_tokens INTEGER, reasoning_tokens INTEGER, cached_tokens INTEGER, created_at INTEGER NOT NULL DEFAULT (unixepoch()));
CREATE INDEX IF NOT EXISTS ai_usage_month ON ai_usage(month);
CREATE TABLE IF NOT EXISTS ai_budget_alerts (month TEXT NOT NULL, threshold INTEGER NOT NULL, PRIMARY KEY(month,threshold));
CREATE INDEX IF NOT EXISTS management_job_status ON management_jobs(status,created_at);
CREATE INDEX IF NOT EXISTS management_job_notify ON management_jobs(notify,status);
CREATE INDEX IF NOT EXISTS outbox_status ON notification_outbox(status,created_at);
CREATE INDEX IF NOT EXISTS automation_due ON automations(enabled,next_run);
CREATE INDEX IF NOT EXISTS ticket_channel ON tickets(channel_id,status);
CREATE INDEX IF NOT EXISTS ticket_guild ON tickets(guild_id,created_at);
CREATE INDEX IF NOT EXISTS management_job_guild ON management_jobs(guild_id,created_at);
CREATE INDEX IF NOT EXISTS snapshot_guild ON configuration_snapshots(guild_id,created_at);
CREATE INDEX IF NOT EXISTS snapshot_job_step ON configuration_snapshots(job_id,step);
CREATE INDEX IF NOT EXISTS capability_job_requester ON capability_jobs(requester,created_at);
CREATE TABLE IF NOT EXISTS panel_replies (id TEXT PRIMARY KEY,owner_id TEXT NOT NULL,guild_id TEXT NOT NULL,channel_id TEXT NOT NULL,reply TEXT NOT NULL);
