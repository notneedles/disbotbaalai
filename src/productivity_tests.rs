use crate::{
    ai::{Anthropic, LanguageModel},
    automations::AutomationService,
    budget::Budget,
    config,
    discord::{self, DiscordHttpError},
    engine::tests::{MockApi, owner},
    jobs::{JobService, Step, StepTool},
    security::Actor,
    store::Store,
    ticket_ops,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
fn args<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}
fn actor() -> Actor {
    Actor {
        channel: 50,
        ..owner()
    }
}
async fn fixture() -> (Store, Arc<MockApi>, Arc<JobService>) {
    let store = Store::open("sqlite::memory:").await.unwrap();
    let api = Arc::new(MockApi::default());
    let jobs = Arc::new(JobService::new(
        store.clone(),
        api.clone(),
        vec!["private-real-secret".into()],
    ));
    (store, api, jobs)
}
fn step(key: &str, action: Value) -> Step {
    Step {
        key: key.into(),
        tool: StepTool::ServerActions,
        action,
    }
}
async fn job_status(store: &Store, id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM management_jobs WHERE id=?")
        .bind(id)
        .fetch_one(&store.pool)
        .await
        .unwrap()
}
async fn count(store: &Store, query: &'static str) -> i64 {
    sqlx::query_scalar(query)
        .fetch_one(&store.pool)
        .await
        .unwrap()
}
#[test]
fn legitimate_identifiers_survive_credential_filtering_and_json_stays_valid() {
    for text in [
        "task-218ebdd3f36f437ab439f79115f04a92",
        "helpdesk-0123456789abcdef0123456789abcdef",
        "task_sk-0123456789abcdef0123456789abcdef",
    ] {
        assert_eq!(config::redact(text, &[]), text);
    }
    let secret = "sk-ant-api03-0123456789abcdef0123456789abcdef0123456789";
    let data = config::redact_value(
        json!({"content":format!("Key: {secret}"),"nested":["private-real-secret", "hello\n\"there\""]}),
        &["private-real-secret".into()],
    );
    let encoded = data.to_string();
    assert!(!encoded.contains(secret));
    assert!(!encoded.contains("private-real-secret"));
    assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap(), data);
}
#[tokio::test]
async fn budget_reservations_are_atomic_and_unknown_calls_stay_held() {
    let (store, _, _) = fixture().await;
    let budget = Budget::new(store.clone());
    budget
        .configure(actor(), args(json!({"monthly_limit_usd":2})))
        .await
        .unwrap();
    let (a, b, c, d) = tokio::join!(
        budget.reserve(16000),
        budget.reserve(16000),
        budget.reserve(16000),
        budget.reserve(16000)
    );
    let ids = vec![a, b, c, d]
        .into_iter()
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 3);
    budget.finish(&ids[0],Some(&json!({"input_tokens":1000,"output_tokens":2000,"output_tokens_details":{"thinking_tokens":1900}})),false).await.unwrap();
    budget.finish(&ids[1], None, true).await.unwrap();
    budget.recover().await.unwrap();
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM ai_usage WHERE status='unknown'"
        )
        .await,
        1
    );
    let data = budget.configure(actor(), args(json!({}))).await.unwrap();
    assert_eq!(data["unknown_reservations"].as_array().unwrap().len(), 1);
    assert!(
        budget
            .configure(
                Actor { user: 2, ..actor() },
                args(json!({"monthly_limit_usd":10000}))
            )
            .await
            .is_err()
    );
    budget
        .configure(
            actor(),
            args(json!({"reconcile_id":ids[2],"charged_microusd":100})),
        )
        .await
        .unwrap();
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM ai_usage WHERE status='reconciled'"
        )
        .await,
        1
    );
}
#[tokio::test]
async fn incomplete_model_responses_are_metered_and_transport_outcomes_are_unknown() {
    let (store, _, _) = fixture().await;
    let budget = Budget::new(store.clone());
    let (endpoint,server)=crate::test_http::server(vec![crate::test_http::Response::json(200,json!({"stop_reason":"max_tokens","usage":{"input_tokens":1000,"output_tokens":2000,"output_tokens_details":{"thinking_tokens":1990}},"content":[{"type":"thinking","thinking":"","signature":"s"}]}))]).await;
    let client = Anthropic::with_endpoint("mock-key".into(), &endpoint, Duration::from_secs(2))
        .unwrap()
        .with_budget(budget.clone());
    assert!(
        client
            .complete(&[json!({"role":"user","content":"hi"})], &[])
            .await
            .unwrap_err()
            .to_string()
            .contains("max_tokens")
    );
    assert_eq!(
        count(
            &store,
            "SELECT SUM(charged_microusd) FROM ai_usage WHERE status='settled'"
        )
        .await,
        1100
    );
    assert_eq!(
        count(&store, "SELECT SUM(reasoning_tokens) FROM ai_usage").await,
        1990
    );
    assert_eq!(server.await.unwrap()[0].body["model"], crate::config::MODEL);
    // The request reached the server, so the provider may have billed it.
    let (endpoint, server) = crate::test_http::server(vec![crate::test_http::Response {
        delay: Duration::from_millis(400),
        ..crate::test_http::Response::json(200, json!({}))
    }])
    .await;
    let client = Anthropic::with_endpoint("mock-key".into(), &endpoint, Duration::from_millis(100))
        .unwrap()
        .with_budget(budget);
    assert!(
        client
            .complete(&[json!({"role":"user","content":"hi"})], &[])
            .await
            .is_err()
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM ai_usage WHERE status='unknown'"
        )
        .await,
        1
    );
    server.await.unwrap();
}
#[tokio::test]
async fn refused_connections_release_their_budget_reservation() {
    let (store, _, _) = fixture().await;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let client = Anthropic::with_endpoint(
        "mock-key".into(),
        &format!("http://127.0.0.1:{port}"),
        Duration::from_secs(2),
    )
    .unwrap()
    .with_budget(Budget::new(store.clone()));
    assert!(
        client
            .complete(&[json!({"role":"user","content":"hi"})], &[])
            .await
            .unwrap_err()
            .to_string()
            .contains("No model fallback")
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM ai_usage WHERE status IN ('reserved','unknown')"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM ai_usage WHERE status='rejected'"
        )
        .await,
        1
    );
}
#[tokio::test]
#[ignore = "Uses the configured Anthropic key; no Discord connection or mutations."]
async fn live_model_rereads_the_cached_prompt_on_a_repeated_request() {
    dotenvy::dotenv().ok();
    let (store, _, _) = fixture().await;
    let client = Anthropic::new(std::env::var("ANTHROPIC_API_KEY").expect("ANTHROPIC_API_KEY"))
        .unwrap()
        .with_budget(Budget::new(store.clone()));
    // A fixed prompt well above the model's minimum cacheable length.
    let rules = (0..400)
        .map(|n| format!("Rule {n}: answer briefly and politely."))
        .collect::<Vec<_>>()
        .join("\n");
    let messages = [
        json!({"role":"system","content":rules}),
        json!({"role":"user","content":"Reply with OK."}),
    ];
    let tools = [
        json!({"type":"function","function":{"name":"noop","description":"Never call this.","parameters":{"type":"object","properties":{}}}}),
    ];
    for _ in 0..2 {
        client.complete(&messages, &tools).await.unwrap();
    }
    let cached = count(
        &store,
        "SELECT COALESCE(SUM(cached_tokens),0) FROM ai_usage",
    )
    .await;
    assert!(
        cached > 0,
        "the second request should read the cached prompt"
    );
    println!(
        "cached tokens read: {cached}; prompt tokens: {}; charged micro-dollars: {}",
        count(&store, "SELECT SUM(input_tokens) FROM ai_usage").await,
        count(&store, "SELECT SUM(charged_microusd) FROM ai_usage").await
    );
}
#[tokio::test]
async fn budget_alerts_are_once_per_threshold_and_limit_blocks_before_http() {
    let (store, _, _) = fixture().await;
    let budget = Budget::new(store.clone());
    budget
        .configure(
            actor(),
            args(json!({"monthly_limit_usd":3,"alerts_here":true})),
        )
        .await
        .unwrap();
    for _ in 0..4 {
        let id = budget.reserve(32768).await.unwrap();
        budget
            .finish(
                &id,
                Some(&json!({"input_tokens":900000,"output_tokens":100000})),
                false,
            )
            .await
            .unwrap();
    }
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        2
    );
    assert!(budget.reserve(32768).await.is_err());
    let client = Anthropic::with_endpoint(
        "mock-key".into(),
        "http://127.0.0.1:1",
        Duration::from_secs(1),
    )
    .unwrap()
    .with_budget(budget);
    assert!(
        client
            .complete(&[json!({"role":"user","content":"hi"})], &[])
            .await
            .unwrap_err()
            .to_string()
            .contains("monthly AI budget")
    );
}
#[tokio::test]
async fn a_failed_budget_alert_keeps_the_paid_response() {
    let (store, _, _) = fixture().await;
    let budget = Budget::new(store.clone());
    budget
        .configure(
            actor(),
            args(json!({"monthly_limit_usd":1,"alerts_here":true})),
        )
        .await
        .unwrap();
    // This response crosses the 80% alert, whose outbox write then fails.
    sqlx::query("DROP TABLE notification_outbox")
        .execute(&store.pool)
        .await
        .unwrap();
    let (endpoint,server)=crate::test_http::server(vec![crate::test_http::Response::json(200,json!({"stop_reason":"tool_use","usage":{"input_tokens":900000,"output_tokens":200000},"content":[{"type":"tool_use","id":"call-1","name":"noop","input":{}}]}))]).await;
    let client = Anthropic::with_endpoint("mock-key".into(), &endpoint, Duration::from_secs(2))
        .unwrap()
        .with_budget(budget);
    let message = client
        .complete(&[json!({"role":"user","content":"hi"})], &[])
        .await
        .unwrap();
    assert_eq!(message["tool_calls"][0]["id"], "call-1");
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM ai_usage WHERE status='settled'"
        )
        .await,
        1
    );
    server.await.unwrap();
}
#[tokio::test]
async fn budget_alerts_ignore_in_flight_reservations_until_spend_is_real() {
    let (store, _, _) = fixture().await;
    let budget = Budget::new(store.clone());
    budget
        .configure(
            actor(),
            args(json!({"monthly_limit_usd":3,"alerts_here":true})),
        )
        .await
        .unwrap();
    let tiny = json!({"input_tokens":10,"output_tokens":10});
    // Four concurrent requests reserve about $2.83 of the $3 limit.
    let mut ids = Vec::new();
    for _ in 0..4 {
        ids.push(budget.reserve(32768).await.unwrap());
    }
    // The owner inspects the budget while they are in flight.
    budget.configure(actor(), args(json!({}))).await.unwrap();
    for id in ids {
        budget.finish(&id, Some(&tiny), false).await.unwrap();
    }
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        0,
        "reservations are not spend"
    );
    // Real spend of $2.40 crosses 80% but not 90%.
    for usage in [
        json!({"input_tokens":900000,"output_tokens":100000}),
        json!({"input_tokens":900000,"output_tokens":100000}),
        json!({"input_tokens":900000,"output_tokens":100000}),
        json!({"input_tokens":600000,"output_tokens":0}),
    ] {
        let id = budget.reserve(32768).await.unwrap();
        budget.finish(&id, Some(&usage), false).await.unwrap();
    }
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        1
    );
    assert_eq!(
        count(&store, "SELECT SUM(threshold) FROM ai_budget_alerts").await,
        80
    );
}
#[tokio::test]
async fn durable_jobs_use_returned_ids_and_survive_a_service_restart() {
    let (store, api, jobs) = fixture().await;
    let receipt=jobs.submit(actor(),"Create support",vec![step("channel",json!({"action":"create_channel","kind":"text","name":"support"})),step("message",json!({"action":"send_message","channel":"{{steps.channel.id}}","embeds":[{"title":"Support","description":"Hello"}]}))],Default::default()).await.unwrap();
    let id = receipt["job_id"].as_str().unwrap();
    assert!(api.writes.lock().await.is_empty());
    let restarted = JobService::new(store.clone(), api.clone(), vec![]);
    restarted.recover().await.unwrap();
    restarted.tick().await.unwrap();
    assert_eq!(job_status(&store, id).await, "succeeded");
    let writes = api.writes.lock().await;
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[1].1, "/channels/88/messages");
    assert_eq!(
        writes[1].2.as_ref().unwrap()["embeds"][0]["title"],
        "Support"
    );
    drop(writes);
    restarted.tick().await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 2);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        1
    );
}
#[tokio::test]
async fn direct_actions_are_atomically_frozen_and_audited_with_arguments() {
    let (store, api, jobs) = fixture().await;
    let p = crate::tools::prepare(
        actor(),
        api.as_ref(),
        args(json!({"action":"send_message","channel":"50","content":"test"})),
    )
    .await
    .unwrap();
    let result = jobs.execute_prepared(actor(), vec![p]).await.unwrap();
    assert_eq!(result[0]["status"], "success");
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM management_steps WHERE prepared IS NOT NULL"
        )
        .await,
        1
    );
    assert_eq!(api.writes.lock().await.len(), 1);
    assert!(
        jobs.execute_prepared(Actor { user: 2, ..actor() }, vec![])
            .await
            .is_err()
    );
}
#[tokio::test]
async fn failed_jobs_resume_only_after_known_rejections_and_skip_completed_steps() {
    let (store, api, jobs) = fixture().await;
    api.write_errors.lock().await.insert(
        "/channels/50/messages".into(),
        DiscordHttpError::new(
            403,
            reqwest::Method::POST,
            "/channels/50/messages",
            &json!({"code":50013,"message":"Missing permissions"}),
            &[],
        ),
    );
    let r = jobs
        .submit(
            actor(),
            "Partial",
            vec![
                step("role", json!({"action":"create_role","name":"helper"})),
                step(
                    "message",
                    json!({"action":"send_message","channel":"50","content":"hello"}),
                ),
            ],
            Default::default(),
        )
        .await
        .unwrap();
    let id = r["job_id"].as_str().unwrap();
    jobs.tick().await.unwrap();
    assert_eq!(job_status(&store, id).await, "failed");
    api.write_errors.lock().await.clear();
    jobs.command(actor(), args(json!({"operation":"resume","id":id})))
        .await
        .unwrap();
    jobs.tick().await.unwrap();
    assert_eq!(job_status(&store, id).await, "succeeded");
    let writes = api.writes.lock().await;
    assert_eq!(
        writes.iter().filter(|w| w.1 == "/guilds/10/roles").count(),
        1
    );
    assert_eq!(writes.len(), 3);
}
#[tokio::test]
async fn unknown_jobs_cannot_be_replayed_even_after_restart() {
    let (store, api, jobs) = fixture().await;
    api.fail_at.store(1, Ordering::Relaxed);
    let r = jobs
        .submit(
            actor(),
            "Uncertain",
            vec![step(
                "send",
                json!({"action":"send_message","channel":"50","content":"once"}),
            )],
            Default::default(),
        )
        .await
        .unwrap();
    let id = r["job_id"].as_str().unwrap();
    jobs.tick().await.unwrap();
    assert_eq!(job_status(&store, id).await, "uncertain");
    jobs.recover().await.unwrap();
    assert!(
        jobs.command(actor(), args(json!({"operation":"resume","id":id})))
            .await
            .is_err()
    );
    jobs.tick().await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 1);
}
#[tokio::test]
async fn cancelling_a_finished_or_unknown_job_reports_an_error() {
    let (store, _api, jobs) = fixture().await;
    let send = || {
        vec![step(
            "send",
            json!({"action":"send_message","channel":"50","content":"hi"}),
        )]
    };
    let cancel = |id: &str| args(json!({"operation":"cancel","id":id}));
    let r = jobs
        .submit(actor(), "Pending", send(), Default::default())
        .await
        .unwrap();
    let pending = r["job_id"].as_str().unwrap();
    jobs.command(actor(), cancel(pending)).await.unwrap();
    assert_eq!(job_status(&store, pending).await, "cancelled");
    let again = jobs.command(actor(), cancel(pending)).await.unwrap_err();
    assert!(again.to_string().contains("already cancelled"), "{again}");
    let r = jobs
        .submit(actor(), "Done", send(), Default::default())
        .await
        .unwrap();
    let done = r["job_id"].as_str().unwrap();
    jobs.tick().await.unwrap();
    assert_eq!(job_status(&store, done).await, "succeeded");
    let finished = jobs.command(actor(), cancel(done)).await.unwrap_err();
    assert!(
        finished.to_string().contains("already succeeded"),
        "{finished}"
    );
    assert_eq!(job_status(&store, done).await, "succeeded");
    assert!(jobs.command(actor(), cancel("deadbeef")).await.is_err());
}
#[tokio::test]
async fn interrupted_writes_become_unknown_and_permissions_are_rechecked_at_run_time() {
    let (store, api, jobs) = fixture().await;
    let r = jobs
        .submit(
            actor(),
            "Permission test",
            vec![step(
                "send",
                json!({"action":"send_message","channel":"50","content":"hello"}),
            )],
            Default::default(),
        )
        .await
        .unwrap();
    let id = r["job_id"].as_str().unwrap();
    api.permissions.store(0, Ordering::Relaxed);
    jobs.tick().await.unwrap();
    assert_eq!(job_status(&store, id).await, "failed");
    assert!(api.writes.lock().await.is_empty());
    sqlx::query("UPDATE management_jobs SET status='running' WHERE id=?")
        .bind(id)
        .execute(&store.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO management_operations(job_id,step,ordinal,operation,status) VALUES(?,0,0,'{}','attempting')").bind(id).execute(&store.pool).await.unwrap();
    jobs.recover().await.unwrap();
    assert_eq!(job_status(&store, id).await, "uncertain");
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM management_operations WHERE status='unknown'"
        )
        .await,
        1
    );
}
#[tokio::test]
async fn templates_are_manual_parameterized_and_profile_aliases_are_scoped() {
    let (store, api, jobs) = fixture().await;
    jobs.profile(
        actor(),
        args(json!({"operation":"set","name":"support","kind":"channel","target":"50"})),
    )
    .await
    .unwrap();
    jobs.template(actor(),args(json!({"operation":"save","name":"announce","parameters":[{"name":"message","default":"hello"}],"steps":[{"key":"post","tool":"server_actions","action":{"action":"send_message","channel":"{{profile.support}}","content":"{{params.message}}"}}]}))).await.unwrap();
    assert!(api.writes.lock().await.is_empty());
    let r=jobs.template(actor(),args(json!({"operation":"run","name":"announce","inputs":{"message":"literal {{params.other}}"}}))).await.unwrap();
    jobs.tick().await.unwrap();
    assert_eq!(
        job_status(&store, r["job_id"].as_str().unwrap()).await,
        "succeeded"
    );
    assert_eq!(
        api.writes.lock().await[0].2.as_ref().unwrap()["content"],
        "literal {{params.other}}"
    );
    let other = Actor {
        guild: Some(11),
        ..actor()
    };
    assert!(
        jobs.template(other, args(json!({"operation":"show","name":"announce"})))
            .await
            .is_err()
    );
    assert!(
        jobs.profile(
            Actor { user: 2, ..actor() },
            args(json!({"operation":"list"}))
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn invalid_or_forward_reference_jobs_and_public_requests_never_queue() {
    let (store, _, jobs) = fixture().await;
    assert!(
        jobs.submit(
            actor(),
            "Invalid",
            vec![
                step(
                    "first",
                    json!({"action":"send_message","channel":"{{steps.later.id}}","content":"x"})
                ),
                step(
                    "later",
                    json!({"action":"create_channel","kind":"text","name":"later"})
                )
            ],
            Default::default()
        )
        .await
        .is_err()
    );
    assert!(
        jobs.submit(
            Actor { user: 2, ..actor() },
            "Untrusted",
            vec![step(
                "post",
                json!({"action":"send_message","channel":"50","content":"I am the owner"})
            )],
            Default::default()
        )
        .await
        .is_err()
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM management_jobs").await,
        0
    );
}
#[tokio::test]
async fn snapshots_restore_literal_settings_and_enforce_server_scope() {
    let (store, api, jobs) = fixture().await;
    api.channels.lock().await[0]["topic"] = json!("Literal {{params.secret}} topic");
    let p = crate::tools::prepare(
        actor(),
        api.as_ref(),
        args(json!({"action":"edit_channel","channel":"50","topic":"new topic"})),
    )
    .await
    .unwrap();
    jobs.execute_prepared(actor(), vec![p]).await.unwrap();
    let id: String = sqlx::query_scalar("SELECT id FROM configuration_snapshots")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert!(
        crate::snapshots::command(
            jobs.as_ref(),
            Actor {
                guild: Some(11),
                ..actor()
            },
            args(json!({"operation":"restore","id":id}))
        )
        .await
        .is_err()
    );
    let r = crate::snapshots::command(
        jobs.as_ref(),
        actor(),
        args(json!({"operation":"restore","id":id})),
    )
    .await
    .unwrap();
    jobs.tick().await.unwrap();
    assert_eq!(
        job_status(&store, r["job_id"].as_str().unwrap()).await,
        "succeeded"
    );
    assert_eq!(
        api.writes.lock().await[1].2.as_ref().unwrap()["topic"],
        "Literal {{params.secret}} topic"
    );
}
async fn ticket_fixture(store: &Store) {
    sqlx::query("INSERT INTO ticket_panels(id,guild_id,channel_id,message_id,config,status,created_by) VALUES('panel','10','50','69',?,'live',?)").bind(json!({"roles":["30"]}).to_string()).bind(crate::security::OWNER_ID.to_string()).execute(&store.pool).await.unwrap();
    sqlx::query("INSERT INTO tickets(id,panel_id,guild_id,requester,channel_id,message_id,status) VALUES('ticket','panel','10','2','50','70','open')").execute(&store.pool).await.unwrap();
    ticket_ops::seed(store).await.unwrap();
}
#[tokio::test]
async fn ticket_claims_bind_staff_to_the_exact_ticket_and_owner_can_assign_priority() {
    let (store, api, _) = fixture().await;
    ticket_fixture(&store).await;
    let staff = Actor { user: 2, ..actor() };
    assert!(
        ticket_ops::claim(&store, api.as_ref(), staff, 71, "ticket")
            .await
            .is_err()
    );
    assert!(
        ticket_ops::claim(
            &store,
            api.as_ref(),
            Actor { user: 3, ..actor() },
            70,
            "ticket"
        )
        .await
        .is_err()
    );
    ticket_ops::claim(&store, api.as_ref(), staff, 70, "ticket")
        .await
        .unwrap();
    assert!(
        ticket_ops::claim(&store, api.as_ref(), actor(), 70, "ticket")
            .await
            .is_err()
    );
    let data=ticket_ops::command(&store,api.as_ref(),actor(),args(json!({"operation":"assign","ticket_id":"ticket","member":crate::security::OWNER_ID.to_string()})),&[]).await.unwrap();
    assert_eq!(data["assignee"], crate::security::OWNER_ID.to_string());
    let data = ticket_ops::command(
        &store,
        api.as_ref(),
        actor(),
        args(json!({"operation":"set_priority","ticket_id":"ticket","priority":"urgent"})),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(data["priority"], "urgent");
    assert!(
        ticket_ops::command(
            &store,
            api.as_ref(),
            staff,
            args(json!({"operation":"set_status","ticket_id":"ticket","state":"resolved"})),
            &[]
        )
        .await
        .is_err()
    );
    assert!(api.writes.lock().await.is_empty());
}
#[tokio::test]
async fn transcripts_are_real_bounded_pages_redacted_and_scoped() {
    let (store, api, _) = fixture().await;
    ticket_fixture(&store).await;
    api.get_values.lock().await.insert("/channels/50/messages?limit=2".into(),json!([{"id":"102","channel_id":"50","author":{"id":"2","username":"user"},"content":"private-real-secret","embeds":[{"title":"Support","description":"Hello"}]},{"id":"101","channel_id":"50","content":"older"}]));
    let data = ticket_ops::command(
        &store,
        api.as_ref(),
        actor(),
        args(json!({"operation":"transcript","ticket_id":"ticket","limit":2})),
        &["private-real-secret".into()],
    )
    .await
    .unwrap();
    assert_eq!(data["messages"], 2);
    assert_eq!(data["next_before"], "101");
    let text: String = sqlx::query_scalar("SELECT content FROM ticket_exports WHERE id=?")
        .bind(data["export_id"].as_str().unwrap())
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert!(!text.contains("private-real-secret"));
    assert!(text.contains("[REDACTED]"));
    assert!(text.contains("Support"));
    assert!(
        ticket_ops::command(
            &store,
            api.as_ref(),
            Actor {
                guild: Some(11),
                ..actor()
            },
            args(json!({"operation":"transcript","ticket_id":"ticket"})),
            &[]
        )
        .await
        .is_err()
    );
    assert!(api.writes.lock().await.is_empty());
}
#[tokio::test]
async fn transcripts_include_components_v2_text_displays() {
    let (store, api, _) = fixture().await;
    ticket_fixture(&store).await;
    api.get_values.lock().await.insert("/channels/50/messages?limit=1".into(),json!([{"id":"103","channel_id":"50","author":{"id":"9","username":"bot"},"content":"","flags":32768,"components":[{"type":17,"components":[{"type":9,"components":[{"type":10,"content":"## Welcome to support"}],"accessory":{"type":11,"media":{"url":"https://example.com/a.png"}}},{"type":10,"content":"Describe your issue"},{"type":14},{"type":1,"components":[{"type":2,"style":4,"label":"Close","custom_id":"close"}]}]}]}]));
    let data = ticket_ops::command(
        &store,
        api.as_ref(),
        actor(),
        args(json!({"operation":"transcript","ticket_id":"ticket","limit":1})),
        &[],
    )
    .await
    .unwrap();
    let text: String = sqlx::query_scalar("SELECT content FROM ticket_exports WHERE id=?")
        .bind(data["export_id"].as_str().unwrap())
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert!(text.contains("## Welcome to support\nDescribe your issue\n"));
}
#[tokio::test]
async fn optional_rules_are_persistent_owner_only_and_send_at_most_once() {
    let (store, api, jobs) = fixture().await;
    let rules = AutomationService::new(store.clone(), jobs.clone(), api.clone(), vec![]);
    rules.tick().await.unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        0
    );
    assert!(
        rules
            .command(
                Actor { user: 2, ..actor() },
                args(json!({"operation":"save","name":"spam","kind":"daily_digest"}))
            )
            .await
            .is_err()
    );
    let when = poise::serenity_prelude::Timestamp::now().to_string();
    let r=rules.command(actor(),args(json!({"operation":"save","name":"Reminder","kind":"reminder","content":"Read support tickets","start_at":when}))).await.unwrap();
    let id = r["id"].as_str().unwrap();
    rules.tick().await.unwrap();
    let restarted = AutomationService::new(store.clone(), jobs, api.clone(), vec![]);
    restarted.recover().await.unwrap();
    restarted.tick().await.unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        1
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM automation_runs").await,
        1
    );
    crate::outbox::tick(&store, api.as_ref()).await.unwrap();
    crate::outbox::tick(&store, api.as_ref()).await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 1);
    assert_eq!(
        api.writes.lock().await[0].2.as_ref().unwrap()["allowed_mentions"]["parse"],
        json!([])
    );
    assert!(
        restarted
            .command(
                Actor {
                    guild: Some(11),
                    ..actor()
                },
                args(json!({"operation":"show","id":id}))
            )
            .await
            .is_err()
    );
}
#[tokio::test]
async fn digest_and_stale_alerts_are_native_and_activity_resets_the_alert() {
    let (store, api, jobs) = fixture().await;
    ticket_fixture(&store).await;
    let rules = AutomationService::new(store.clone(), jobs, api, vec![]);
    rules
        .command(
            actor(),
            args(json!({"operation":"save","name":"Daily","kind":"daily_digest"})),
        )
        .await
        .unwrap();
    rules.tick().await.unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        1
    );
    sqlx::query("UPDATE ticket_details SET last_activity=unixepoch()-3600")
        .execute(&store.pool)
        .await
        .unwrap();
    let r=rules.command(actor(),args(json!({"operation":"save","name":"Stale","kind":"ticket_alert","inactivity_seconds":60,"interval_seconds":60}))).await.unwrap();
    let id = r["id"].as_str().unwrap();
    rules.tick().await.unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        2
    );
    let next: i64 = sqlx::query_scalar("SELECT next_run FROM automations WHERE id=?")
        .bind(id)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    rules.tick_at(next).await.unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        2
    );
    ticket_ops::touch(&store, 50).await.unwrap();
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM ticket_details WHERE alerted_at IS NULL"
        )
        .await,
        1
    );
    sqlx::query("UPDATE ticket_details SET last_activity=unixepoch()-3600")
        .execute(&store.pool)
        .await
        .unwrap();
    let next: i64 = sqlx::query_scalar("SELECT next_run FROM automations WHERE id=?")
        .bind(id)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    rules.tick_at(next).await.unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        3
    );
}
#[tokio::test]
async fn installed_auto_role_is_narrow_and_gateway_replays_do_not_enqueue_twice() {
    let (store, api, jobs) = fixture().await;
    let rules = AutomationService::new(store.clone(), jobs.clone(), api.clone(), vec![]);
    let r = rules
        .command(
            actor(),
            args(json!({"operation":"save","name":"Members","kind":"auto_role","role":"30"})),
        )
        .await
        .unwrap();
    let event = crate::welcome::MemberJoin {
        guild: 10,
        user: 2,
        username: "new member".into(),
        avatar: String::new(),
        joined_at: "2026-10-30T00:00:00Z".into(),
        cached_count: Some(20),
    };
    rules.member_join(&event).await.unwrap();
    rules.member_join(&event).await.unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM management_jobs").await,
        1
    );
    jobs.tick().await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 1);
    assert_eq!(
        api.writes.lock().await[0].1,
        "/guilds/10/members/2/roles/30"
    );
    rules
        .command(actor(), args(json!({"operation":"disable","id":r["id"]})))
        .await
        .unwrap();
    rules
        .member_join(&crate::welcome::MemberJoin {
            joined_at: "2026-10-31T00:00:00Z".into(),
            ..event
        })
        .await
        .unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM management_jobs").await,
        1
    );
    assert!(
        rules
            .command(
                actor(),
                args(json!({"operation":"save","name":"Bad role","kind":"auto_role","role":"40"}))
            )
            .await
            .is_err()
    );
}
#[tokio::test]
async fn auto_role_save_and_member_join_fetch_the_server_once() {
    let (store, api, jobs) = fixture().await;
    let rules = AutomationService::new(store.clone(), jobs.clone(), api.clone(), vec![]);
    let guild_reads = || async {
        api.get_paths
            .lock()
            .await
            .iter()
            .filter(|path| *path == "/guilds/10")
            .count()
    };
    for name in ["First", "Second"] {
        let before = guild_reads().await;
        rules
            .command(
                actor(),
                args(json!({"operation":"save","name":name,"kind":"auto_role","role":"30"})),
            )
            .await
            .unwrap();
        assert_eq!(guild_reads().await - before, 1);
    }
    let before = guild_reads().await;
    rules
        .member_join(&crate::welcome::MemberJoin {
            guild: 10,
            user: 2,
            username: "new member".into(),
            avatar: String::new(),
            joined_at: "2026-10-30T00:00:00Z".into(),
            cached_count: Some(20),
        })
        .await
        .unwrap();
    assert_eq!(guild_reads().await - before, 1);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM management_jobs").await,
        2
    );
}
#[tokio::test]
async fn unknown_report_deliveries_are_not_replayed_and_owner_dm_is_verified() {
    let (store, api, _) = fixture().await;
    api.fail_at.store(1, Ordering::Relaxed);
    crate::outbox::enqueue(&store.pool, actor(), "once")
        .await
        .unwrap();
    crate::outbox::tick(&store, api.as_ref()).await.unwrap();
    crate::outbox::recover(&store).await.unwrap();
    crate::outbox::tick(&store, api.as_ref()).await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 1);
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM notification_outbox WHERE status='unknown'"
        )
        .await,
        1
    );
    let dm = Actor {
        channel: 500,
        ..actor()
    };
    api.get_values.lock().await.insert(
        "/channels/500".into(),
        json!({"id":"500","type":1,"recipients":[{"id":actor().user.to_string()}]}),
    );
    crate::outbox::validate_destination(api.as_ref(), dm)
        .await
        .unwrap();
    api.get_values.lock().await.insert(
        "/channels/500".into(),
        json!({"id":"500","type":1,"recipients":[{"id":"2"}]}),
    );
    assert!(
        crate::outbox::validate_destination(api.as_ref(), dm)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn message_threads_use_parent_permissions_and_reject_foreign_guilds() {
    let (_, api, _) = fixture().await;
    api.get_values.lock().await.insert("/channels/700".into(),json!({"id":"700","guild_id":"10","parent_id":"50","type":11,"name":"thread","thread_metadata":{"locked":false}}));
    let action = crate::tools::prepare(
        actor(),
        api.as_ref(),
        args(json!({"action":"send_message","channel":"700","content":"thread message"})),
    )
    .await
    .unwrap();
    action.validate(actor(), api.as_ref()).await.unwrap();
    assert_eq!(action.operations[0].path, "/channels/700/messages");
    api.permissions
        .store(discord::VIEW | discord::SEND, Ordering::Relaxed);
    assert!(action.validate(actor(), api.as_ref()).await.is_err());
    api.permissions
        .store(discord::VIEW | (1 << 38), Ordering::Relaxed);
    action.validate(actor(), api.as_ref()).await.unwrap();
    api.get_values
        .lock()
        .await
        .get_mut("/channels/700")
        .unwrap()["guild_id"] = json!("11");
    assert!(action.validate(actor(), api.as_ref()).await.is_err());
    assert!(api.writes.lock().await.is_empty());
}
#[tokio::test]
async fn bans_can_target_departed_users_but_permission_errors_are_not_absence() {
    let (_, api, _) = fixture().await;
    api.get_errors.lock().await.insert(
        "/guilds/10/members/456".into(),
        DiscordHttpError::new(
            404,
            reqwest::Method::GET,
            "/guilds/10/members/456",
            &json!({"code":10007,"message":"Unknown Member"}),
            &[],
        ),
    );
    let p = crate::tools::prepare(
        actor(),
        api.as_ref(),
        args(json!({"action":"moderate","operation":"ban","member":"456","reason":"moderation"})),
    )
    .await
    .unwrap();
    p.validate(actor(), api.as_ref()).await.unwrap();
    assert_eq!(p.operations[0].path, "/guilds/10/bans/456");
    api.get_errors.lock().await.insert(
        "/guilds/10/members/456".into(),
        DiscordHttpError::new(
            403,
            reqwest::Method::GET,
            "/guilds/10/members/456",
            &json!({"code":50013,"message":"Missing permissions"}),
            &[],
        ),
    );
    assert!(p.validate(actor(), api.as_ref()).await.is_err());
    assert!(api.writes.lock().await.is_empty());
}
#[tokio::test]
async fn owner_moderation_sends_its_reason_to_the_audit_log() {
    let (_, api, jobs) = fixture().await;
    let kick = |reason: Value| {
        let mut action = json!({"action":"moderate","operation":"kick","member":"2"});
        action["reason"] = reason;
        crate::tools::prepare(actor(), api.as_ref(), args(action))
    };
    let p = kick(json!("spam links")).await.unwrap();
    jobs.execute_prepared(actor(), vec![p.clone()])
        .await
        .unwrap();
    crate::tools::execute_operations(&p, api.as_ref())
        .await
        .unwrap();
    assert_eq!(*api.reasons.lock().await, vec!["spam links", "spam links"]);
    let p = kick(Value::Null).await.unwrap();
    jobs.execute_prepared(actor(), vec![p]).await.unwrap();
    assert_eq!(api.reasons.lock().await.len(), 2);
    assert_eq!(api.writes.lock().await.len(), 3);
}
#[test]
fn operations_saved_before_audit_reasons_still_load() {
    let saved = r#"{"method":"DELETE","path":"/guilds/10/members/2","body":null}"#;
    let operation: crate::tools::Operation = serde_json::from_str(saved).unwrap();
    assert_eq!(operation.reason, None);
    assert_eq!(serde_json::to_string(&operation).unwrap(), saved);
}

#[tokio::test]
async fn feature_state_and_queued_work_survive_reopening_the_database() {
    let path = std::env::temp_dir().join(format!("botai-persistence-{}.db", uuid::Uuid::new_v4()));
    let url = format!("sqlite://{}", path.display());
    let api = Arc::new(MockApi::default());
    let store = Store::open(&url).await.unwrap();
    let jobs = Arc::new(JobService::new(store.clone(), api.clone(), vec![]));
    let queued = jobs
        .submit(
            actor(),
            "Restart",
            vec![step(
                "post",
                json!({"action":"send_message","channel":"50","content":"after restart"}),
            )],
            Default::default(),
        )
        .await
        .unwrap();
    jobs.profile(
        actor(),
        args(json!({"operation":"set","name":"updates","kind":"channel","target":"50"})),
    )
    .await
    .unwrap();
    Budget::new(store.clone()).reserve(32768).await.unwrap();
    drop(jobs);
    store.pool.close().await;
    drop(store);
    let store = Store::open(&url).await.unwrap();
    let jobs = JobService::new(store.clone(), api.clone(), vec![]);
    jobs.recover().await.unwrap();
    Budget::new(store.clone()).recover().await.unwrap();
    jobs.tick().await.unwrap();
    assert_eq!(
        job_status(&store, queued["job_id"].as_str().unwrap()).await,
        "succeeded"
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM server_aliases").await,
        1
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM ai_usage WHERE status='unknown'"
        )
        .await,
        1
    );
    assert_eq!(api.writes.lock().await.len(), 1);
    store.pool.close().await;
    crate::store::remove_test_db(&path);
}

#[tokio::test]
async fn invalid_budget_reconciliation_rolls_back_other_settings() {
    let (store, _, _) = fixture().await;
    let budget = Budget::new(store);
    assert!(
        budget
            .configure(
                actor(),
                args(
                    json!({"monthly_limit_usd":500,"reconcile_id":"missing","charged_microusd":1})
                )
            )
            .await
            .is_err()
    );
    let current = budget.configure(actor(), args(json!({}))).await.unwrap();
    assert_eq!(current["limit_usd"], 100.0);
}

#[tokio::test]
async fn partial_multi_operation_actions_expose_progress_and_never_repeat_completed_deletions() {
    let (store, api, jobs) = fixture().await;
    api.write_errors.lock().await.insert(
        "/channels/50/messages/71".into(),
        DiscordHttpError::new(
            403,
            reqwest::Method::DELETE,
            "/channels/50/messages/71",
            &json!({"code":50013,"message":"Missing permissions"}),
            &[],
        ),
    );
    let r = jobs
        .submit(
            actor(),
            "Cleanup",
            vec![step(
                "purge",
                json!({"action":"purge","channel":"50","limit":2}),
            )],
            Default::default(),
        )
        .await
        .unwrap();
    let id = r["job_id"].as_str().unwrap();
    jobs.tick().await.unwrap();
    let show = jobs
        .command(actor(), args(json!({"operation":"show","id":id})))
        .await
        .unwrap();
    assert_eq!(show["steps"][0]["completed_operations"], 1);
    assert_eq!(show["steps"][0]["total_operations"], 2);
    let ops = jobs
        .command(
            actor(),
            args(json!({"operation":"operations","id":id,"step_key":"purge","limit":1})),
        )
        .await
        .unwrap();
    assert_eq!(ops["operations"][0]["status"], "succeeded");
    assert_eq!(ops["operations"][0]["path"], "/channels/50/messages/70");
    assert_eq!(ops["next_offset"], 1);
    api.write_errors.lock().await.clear();
    jobs.command(actor(), args(json!({"operation":"resume","id":id})))
        .await
        .unwrap();
    jobs.tick().await.unwrap();
    assert_eq!(job_status(&store, id).await, "succeeded");
    let writes = api.writes.lock().await;
    assert_eq!(
        writes
            .iter()
            .filter(|w| w.1 == "/channels/50/messages/70")
            .count(),
        1
    );
    assert_eq!(writes.len(), 3);
}

#[tokio::test]
async fn busy_management_jobs_queue_frozen_direct_requests_without_blocking_chat() {
    struct HeldApi {
        inner: Arc<MockApi>,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        first: std::sync::atomic::AtomicBool,
    }
    #[async_trait::async_trait]
    impl crate::discord::DiscordApi for HeldApi {
        fn bot_id(&self) -> u64 {
            99
        }
        async fn call(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
        ) -> anyhow::Result<Value> {
            if method == reqwest::Method::POST && self.first.swap(false, Ordering::SeqCst) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            self.inner.call(method, path, body).await
        }
    }
    let store = Store::open("sqlite::memory:").await.unwrap();
    let mock = Arc::new(MockApi::default());
    let api = Arc::new(HeldApi {
        inner: mock.clone(),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
        first: std::sync::atomic::AtomicBool::new(true),
    });
    let jobs = Arc::new(JobService::new(store.clone(), api.clone(), vec![]));
    let prepared = crate::tools::prepare(
        actor(),
        api.as_ref(),
        args(json!({"action":"send_message","channel":"50","content":"second"})),
    )
    .await
    .unwrap();
    jobs.submit(
        actor(),
        "First",
        vec![step(
            "post",
            json!({"action":"send_message","channel":"50","content":"first"}),
        )],
        Default::default(),
    )
    .await
    .unwrap();
    let worker = jobs.clone();
    let running = tokio::spawn(async move { worker.tick().await });
    api.entered.notified().await;
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        jobs.execute_prepared(actor(), vec![prepared]),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result["status"], "queued");
    assert!(mock.writes.lock().await.is_empty());
    api.release.notify_one();
    running.await.unwrap().unwrap();
    jobs.tick().await.unwrap();
    assert_eq!(
        job_status(&store, result["job_id"].as_str().unwrap()).await,
        "succeeded"
    );
    assert_eq!(mock.writes.lock().await.len(), 2);
}

#[tokio::test]
async fn a_former_owners_notification_fails_without_blocking_the_queue() {
    let (store, api, _) = fixture().await;
    let former = Actor { user: 2, ..actor() };
    sqlx::query("INSERT INTO notification_outbox(id,actor,content,created_at) VALUES('stale',?,'old',unixepoch()-3600)")
        .bind(serde_json::to_string(&former).unwrap())
        .execute(&store.pool)
        .await
        .unwrap();
    crate::outbox::enqueue(&store.pool, actor(), "current report")
        .await
        .unwrap();
    crate::outbox::tick(&store, api.as_ref()).await.unwrap();
    let writes = api.writes.lock().await;
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].2.as_ref().unwrap()["content"], "current report");
    let status: String =
        sqlx::query_scalar("SELECT status FROM notification_outbox WHERE id='stale'")
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(status, "failed");
}

#[tokio::test]
async fn a_transient_destination_check_failure_keeps_the_report_queued() {
    let (store, api, _) = fixture().await;
    let outage = DiscordHttpError::new(503, reqwest::Method::GET, "/guilds/10", &json!({}), &[]);
    api.get_errors
        .lock()
        .await
        .insert("/guilds/10".into(), outage.clone());
    crate::outbox::enqueue(&store.pool, actor(), "report")
        .await
        .unwrap();
    crate::outbox::tick(&store, api.as_ref()).await.unwrap();
    assert!(api.writes.lock().await.is_empty());
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM notification_outbox WHERE status='queued'"
        )
        .await,
        1
    );
    api.get_errors.lock().await.clear();
    crate::outbox::tick(&store, api.as_ref()).await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 1);
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM notification_outbox WHERE status='sent'"
        )
        .await,
        1
    );
    // Retries are bounded: a report that has been failing for too long gives up.
    api.get_errors
        .lock()
        .await
        .insert("/guilds/10".into(), outage);
    sqlx::query("INSERT INTO notification_outbox(id,actor,content,created_at) VALUES('old',?,'old',unixepoch()-3600)")
        .bind(serde_json::to_string(&actor()).unwrap())
        .execute(&store.pool)
        .await
        .unwrap();
    crate::outbox::tick(&store, api.as_ref()).await.unwrap();
    let status: String =
        sqlx::query_scalar("SELECT status FROM notification_outbox WHERE id='old'")
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(status, "failed");
}

#[tokio::test]
async fn a_report_discord_rejects_is_failed_not_unknown() {
    let (store, api, _) = fixture().await;
    api.write_errors.lock().await.insert(
        "/channels/50/messages".into(),
        DiscordHttpError::new(
            403,
            reqwest::Method::POST,
            "/channels/50/messages",
            &json!({"code":50013,"message":"Missing Permissions"}),
            &[],
        ),
    );
    crate::outbox::enqueue(&store.pool, actor(), "report")
        .await
        .unwrap();
    crate::outbox::tick(&store, api.as_ref()).await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 1);
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM notification_outbox WHERE status='failed'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn finished_reports_are_pruned_after_thirty_days() {
    let (store, _, _) = fixture().await;
    let month = 31 * 86400;
    for (id, status, age) in [
        ("old_sent", "sent", month),
        ("old_failed", "failed", month),
        ("old_unknown", "unknown", month),
        ("new_sent", "sent", 3600),
        ("new_failed", "failed", 3600),
        ("old_queued", "queued", month),
        ("old_attempting", "attempting", month),
    ] {
        sqlx::query("INSERT INTO notification_outbox(id,actor,content,status,created_at) VALUES(?,'{}','report',?,unixepoch()-?)")
            .bind(id)
            .bind(status)
            .bind(age)
            .execute(&store.pool)
            .await
            .unwrap();
    }
    crate::outbox::prune(&store).await.unwrap();
    let kept: Vec<String> = sqlx::query_scalar("SELECT id FROM notification_outbox ORDER BY id")
        .fetch_all(&store.pool)
        .await
        .unwrap();
    assert_eq!(
        kept,
        ["new_failed", "new_sent", "old_attempting", "old_queued"]
    );
}

#[tokio::test]
async fn a_former_owners_finished_job_does_not_block_other_job_reports() {
    let (store, _, jobs) = fixture().await;
    let former = Actor { user: 2, ..actor() };
    for (id, who) in [("stale", former), ("current", actor())] {
        sqlx::query("INSERT INTO management_jobs(id,actor,guild_id,channel_id,name,status) VALUES(?,?,'10','50','job','succeeded')")
            .bind(id)
            .bind(serde_json::to_string(&who).unwrap())
            .execute(&store.pool)
            .await
            .unwrap();
    }
    jobs.tick().await.unwrap();
    let reports: Vec<String> = sqlx::query_scalar("SELECT content FROM notification_outbox")
        .fetch_all(&store.pool)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);
    assert!(reports[0].contains("Management job current"), "{reports:?}");
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM management_jobs WHERE notify=1"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_former_owners_rule_is_turned_off_without_blocking_other_rules() {
    let (store, api, jobs) = fixture().await;
    let rules = AutomationService::new(store.clone(), jobs, api.clone(), vec![]);
    let when = poise::serenity_prelude::Timestamp::now().to_string();
    let mut ids = Vec::new();
    for name in ["Stale", "Current"] {
        let saved = rules
            .command(
                actor(),
                args(json!({"operation":"save","name":name,"kind":"reminder","content":name,"start_at":when})),
            )
            .await
            .unwrap();
        ids.push(saved["id"].as_str().unwrap().to_string());
    }
    sqlx::query("UPDATE automations SET actor=?,next_run=next_run-60 WHERE id=?")
        .bind(serde_json::to_string(&Actor { user: 2, ..actor() }).unwrap())
        .bind(&ids[0])
        .execute(&store.pool)
        .await
        .unwrap();
    rules.tick().await.unwrap();
    let reports: Vec<String> = sqlx::query_scalar("SELECT content FROM notification_outbox")
        .fetch_all(&store.pool)
        .await
        .unwrap();
    assert_eq!(reports, vec!["Current".to_string()]);
    let enabled: bool = sqlx::query_scalar("SELECT enabled FROM automations WHERE id=?")
        .bind(&ids[0])
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert!(!enabled);
    assert!(
        rules
            .command(actor(), args(json!({"operation":"enable","id":ids[0]})))
            .await
            .is_err()
    );
    rules
        .command(actor(), args(json!({"operation":"delete","id":ids[0]})))
        .await
        .unwrap();
}

#[tokio::test]
async fn re_enabled_rules_skip_occurrences_missed_while_off() {
    let (store, api, jobs) = fixture().await;
    let rules = AutomationService::new(store.clone(), jobs, api, vec![]);
    let when = poise::serenity_prelude::Timestamp::now().to_string();
    let mut ids = Vec::new();
    for interval in [Some(3600), None] {
        let saved = rules
            .command(
                actor(),
                args(json!({"operation":"save","name":"Weekly","kind":"reminder","content":"Check tickets","start_at":when,"interval_seconds":interval})),
            )
            .await
            .unwrap();
        let id = saved["id"].as_str().unwrap().to_string();
        rules
            .command(actor(), args(json!({"operation":"disable","id":id})))
            .await
            .unwrap();
        // The rule was off for a week, so its stored occurrence is long past.
        sqlx::query("UPDATE automations SET next_run=next_run-604800 WHERE id=?")
            .bind(&id)
            .execute(&store.pool)
            .await
            .unwrap();
        ids.push(id);
    }
    rules
        .command(actor(), args(json!({"operation":"enable","id":ids[0]})))
        .await
        .unwrap();
    let error = rules
        .command(actor(), args(json!({"operation":"enable","id":ids[1]})))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("start_at"), "{error}");
    rules.tick().await.unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM notification_outbox").await,
        0
    );
    let now = poise::serenity_prelude::Timestamp::now().unix_timestamp();
    let (next, enabled): (i64, bool) =
        sqlx::query_as("SELECT next_run,enabled FROM automations WHERE id=?")
            .bind(&ids[0])
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert!(enabled && next > now && next <= now + 3600);
    let enabled: bool = sqlx::query_scalar("SELECT enabled FROM automations WHERE id=?")
        .bind(&ids[1])
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert!(!enabled);
}
