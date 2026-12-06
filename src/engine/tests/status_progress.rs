use super::*;
use crate::test_http::{Response, server};

const ID: &str = "726c47feb8804fd1adf161aa69f0047e";
fn job(status: &str, channel: u64) -> Value {
    json!({"id":ID,"status":status,"stage":"protected policy","channel_id":channel.to_string(),"created":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64()})
}

#[tokio::test]
async fn screenshot_question_fetches_one_channel_snapshot_after_restart_without_ai() {
    for status in ["building", "repairing", "succeeded"] {
        let mut other = job("failed", 77);
        other["id"] = json!("11111111111111111111111111111111");
        let (endpoint, server) = server(vec![Response::json(
            200,
            json!({"jobs":[other,job(status,owner().channel)]}),
        )])
        .await;
        let (mut engine, api, model) = setup(vec![tool("update_code", json!({}))]).await;
        engine.set_updater(Arc::new(UpdaterClient::fixture(endpoint)));
        let reply = engine.chat(owner(), "c fix ou pas").await.unwrap();
        assert!(reply.text.contains(ID));
        assert!(!reply.text.contains("eight-round"));
        assert!(!reply.text.contains("11111111111111111111111111111111"));
        assert!(model.requests.lock().await.is_empty());
        assert!(api.writes.lock().await.is_empty());
        if status == "succeeded" {
            assert!(reply.text.contains("avec succès"));
        } else {
            assert!(reply.text.contains("arrière-plan"));
            assert!(!reply.text.contains("avec succès"));
        }
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
    }
}

#[tokio::test]
async fn status_tool_answers_once_even_when_model_tries_alternate_job_arguments() {
    let (endpoint, server) = server(vec![Response::json(
        200,
        json!({"jobs":[job("building",5)]}),
    )])
    .await;
    let (mut engine, _, model) = setup(vec![
        tool("update_status", json!({})),
        tool("update_status", json!({"job_id":ID})),
        tool("learning_status", json!({})),
    ])
    .await;
    engine.set_updater(Arc::new(UpdaterClient::fixture(endpoint)));
    let reply = engine.chat(owner(), "any news about that?").await.unwrap();
    assert!(reply.text.contains(ID));
    assert!(reply.text.contains("background"));
    assert!(!reply.text.contains("eight-round"));
    assert_eq!(model.requests.lock().await.len(), 1);
    assert_eq!(server.await.unwrap().len(), 1);
}

#[tokio::test]
async fn last_round_status_reports_an_existing_build_without_calling_it_a_chat_failure() {
    let mut responses = vec![Response::json(
        200,
        json!({"path":"src/commands.rs","sha256":"current-hash","content":"// source"}),
    )];
    for _ in 0..6 {
        responses.push(Response::json(
            200,
            json!({"path":"src/commands.rs","sha256":"current-hash","content":"// source"}),
        ));
    }
    responses.push(Response::json(200, json!({"jobs":[job("building",5)]})));
    let mut script = vec![tool("read_code", json!({"path":"src/commands.rs"})); 7];
    script.push(tool("update_status", json!({})));
    let (endpoint, server) = server(responses).await;
    let (mut engine, _, model) = setup(script).await;
    engine.set_updater(Arc::new(UpdaterClient::fixture(endpoint)));
    let reply = engine
        .chat(owner(), "Fix your welcome code if needed")
        .await
        .unwrap();
    assert!(reply.text.contains(ID));
    assert!(reply.text.contains("background"));
    assert!(!reply.text.contains("eight-round"));
    assert_eq!(model.requests.lock().await.len(), 8);
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 8);
    assert!(requests.iter().all(|r| r.method == "GET"));
}

#[tokio::test]
async fn failed_status_does_not_end_an_explicit_repair_before_submission() {
    let next = "11111111111111111111111111111111";
    let (endpoint, server) = server(vec![
        Response::json(200, job("failed", 5)),
        Response::json(
            200,
            json!({"path":"src/commands.rs","sha256":"current-hash","content":"old"}),
        ),
        Response::json(202, json!({"id":next,"status":"queued"})),
    ])
    .await;
    let (mut engine,_,model)=setup(vec![tool("update_status",json!({"job_id":ID})),tool("read_code",json!({"path":"src/commands.rs"})),tool("update_code",json!({"instruction":"Fix welcome","edits":[{"path":"src/commands.rs","find":"old","replace":"corrected","expected_sha256":"current-hash"}]})),tool("update_status",json!({"job_id":next}))]).await;
    engine.set_updater(Arc::new(UpdaterClient::fixture(endpoint)));
    let reply = engine
        .chat(owner(), &format!("fix update {ID}"))
        .await
        .unwrap();
    assert!(reply.text.contains(next));
    assert!(reply.text.contains("queued"));
    assert!(reply.text.contains("background"));
    assert_eq!(model.requests.lock().await.len(), 3);
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].method, "POST");
}

#[tokio::test]
async fn a_mixed_status_and_server_request_still_executes_the_requested_action() {
    let (endpoint, server) = server(vec![Response::json(
        200,
        json!({"jobs":[job("building",5)]}),
    )])
    .await;
    let (mut engine, api, model) = setup(vec![
        tool("update_status", json!({})),
        actions(vec![
            json!({"action":"send_message","channel":"50","content":"Requested announcement"}),
        ]),
        json!({"role":"assistant","content":"Announcement sent; the build continues."}),
    ])
    .await;
    engine.set_updater(Arc::new(UpdaterClient::fixture(endpoint)));
    let reply = engine
        .chat(owner(), "Inspect the build and send the announcement")
        .await
        .unwrap();
    assert!(reply.text.contains("Announcement sent"));
    assert_eq!(api.writes.lock().await.len(), 1);
    assert_eq!(model.requests.lock().await.len(), 3);
    assert_eq!(server.await.unwrap().len(), 1);
}

#[tokio::test]
async fn unrelated_channel_or_stale_jobs_leave_normal_conversation_and_rate_limit_intact() {
    let mut stale = job("succeeded", 5);
    stale["created"] = json!(0);
    let body = json!({"jobs":[job("building",77),stale]});
    let responses = (0..10).map(|_| Response::json(200, body.clone())).collect();
    let (endpoint, server) = server(responses).await;
    let (mut engine, api, model) = setup(vec![
        json!({"role":"assistant","content":"The earlier role change is complete."});
        10
    ])
    .await;
    engine.set_updater(Arc::new(UpdaterClient::fixture(endpoint)));
    for _ in 0..10 {
        let reply = engine.chat(owner(), "is it fixed?").await.unwrap();
        assert!(reply.text.contains("role change"));
        assert!(!reply.text.contains(ID));
    }
    assert!(
        engine
            .chat(owner(), "is it fixed?")
            .await
            .unwrap_err()
            .to_string()
            .contains("Rate limit")
    );
    assert_eq!(model.requests.lock().await.len(), 10);
    assert!(api.writes.lock().await.is_empty());
    assert_eq!(server.await.unwrap().len(), 10);
}

#[tokio::test]
async fn public_short_question_never_reads_private_update_history() {
    let (mut engine, _, model) =
        setup(vec![json!({"role":"assistant","content":"Which issue?"})]).await;
    engine.set_updater(Arc::new(UpdaterClient::fixture(
        "http://127.0.0.1:1".into(),
    )));
    let reply = engine
        .chat(Actor { user: 2, ..owner() }, "c fix ou pas")
        .await
        .unwrap();
    assert_eq!(reply.text, "Which issue?");
    assert!(only_member_tool(&model.requests.lock().await[0].1));
}

#[tokio::test]
async fn explicit_and_fallback_learning_return_the_build_receipt_without_polling() {
    for direct in [true, false] {
        let first = if direct {
            tool(
                "learn_capability",
                json!({"goal":"Add a new executable reaction tool"}),
            )
        } else {
            json!({"role":"assistant","content":"I will learn how to add it."})
        };
        let (mut engine, _, model) = setup(vec![first, tool("learning_status", json!({}))]).await;
        engine.set_updater(Arc::new(UpdaterClient::fixture(
            "http://127.0.0.1:1".into(),
        )));
        let code = Arc::new(crate::learning::tests::Code::new(false));
        let builder = Arc::new(MockModel::scripted(vec![
            tool("read_code", json!({"path":"src/tools.rs"})),
            tool(
                "update_code",
                json!({"instruction":"Add reactions","edits":[{"path":"src/tools.rs","find":"pub enum Action {}","replace":"pub enum Action { Reaction }","expected_sha256":"current-hash"}]}),
            ),
        ]));
        engine.learner = Some(Arc::new(CapabilityLearner::new(
            engine.store.clone(),
            builder.clone(),
            code.clone(),
            vec![],
        )));
        let reply = engine
            .chat(owner(), "learn how to implement a new reaction tool")
            .await
            .unwrap();
        assert!(reply.text.contains("0123456789abcdef0123456789abcdef"));
        assert!(reply.text.contains("background"));
        assert!(!reply.text.contains("eight-round"));
        assert_eq!(model.requests.lock().await.len(), 1);
        assert_eq!(builder.requests.lock().await.len(), 2);
        assert_eq!(code.submissions.load(Ordering::Relaxed), 1);
    }
}
