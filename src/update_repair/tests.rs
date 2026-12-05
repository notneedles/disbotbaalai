use super::*;
use crate::security::OWNER_ID;
use crate::{
    engine::tests::{MockModel, tool},
    test_http::{self, Response},
};

const ID: &str = "abcdef0123456789abcdef0123456789";
fn pending() -> Value {
    json!({"job":{"id":ID,"owner_id":OWNER_ID.to_string(),"channel_id":"55","repair_attempts":0}})
}
fn claimed() -> Value {
    let mut value = pending()["job"].clone();
    value["repair_attempts"] = json!(1);
    value["instruction"] = json!("Implement member welcome messages");
    value["failed_stage"] = json!("protected policy");
    value["log_tail"] = json!("error[E0609]: no field `member_count` on type `PartialGuild`");
    value["diff"] = json!("+ guild.member_count");
    value
}
fn read() -> Value {
    tool("read_candidate_code", json!({"path":"src/commands.rs"}))
}
fn repair(hash: &str) -> Value {
    tool(
        "submit_repair",
        json!({"edits":[{"path":"src/commands.rs","find":"guild.member_count","replace":"guild.approximate_member_count.unwrap_or_default()","expected_sha256":hash}]}),
    )
}
fn service(endpoint: String, model: Arc<dyn LanguageModel>) -> UpdateRepair {
    UpdateRepair::new(
        model,
        Arc::new(UpdaterClient::fixture(endpoint)),
        vec!["actual-secret".into()],
    )
}

#[tokio::test]
async fn compiler_feedback_reads_candidate_and_submits_one_bound_repair() {
    let (endpoint, server) = test_http::server(vec![
        Response::json(200, pending()),
        Response::json(200, claimed()),
        Response::json(200, json!({"path":"src/commands.rs","sha256":"candidate-hash","content":"guild.member_count"})),
        Response::json(200, json!({"id":ID,"status":"queued"})),
    ]).await;
    let model = Arc::new(MockModel::scripted(vec![read(), repair("candidate-hash")]));
    service(endpoint, model.clone()).tick().await.unwrap();
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[1].path, format!("/jobs/{ID}/repair/claim"));
    assert!(requests[2].path.starts_with(&format!("/jobs/{ID}/source?")));
    assert_eq!(requests[3].path, format!("/jobs/{ID}/repair/submit"));
    assert_eq!(requests[3].body["owner_id"], OWNER_ID.to_string());
    assert_eq!(requests[3].body["channel_id"], "55");
    assert_eq!(requests[3].body["attempt"], 1);
    let seen = model.requests.lock().await;
    assert!(seen[0].0.iter().any(|message| {
        message["content"]
            .as_str()
            .is_some_and(|text| text.contains("E0609"))
    }));
    assert!(seen[0].1.iter().all(|definition| !matches!(
        definition["function"]["name"].as_str(),
        Some("update_code" | "server_actions")
    )));
}

#[tokio::test]
async fn public_or_malformed_job_identity_never_claims_a_repair() {
    for (field, value) in [
        ("owner_id", json!("2")),
        ("id", json!("../../escape")),
        ("repair_attempts", json!(3)),
    ] {
        let mut pending = pending();
        pending["job"][field] = value;
        let (endpoint, server) = test_http::server(vec![Response::json(200, pending)]).await;
        assert!(
            service(endpoint, Arc::new(MockModel::default()))
                .tick()
                .await
                .is_err()
        );
        assert_eq!(server.await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_lost_claim_response_never_invokes_the_model_or_repeats_the_claim() {
    let (endpoint, server) = test_http::server(vec![
        Response::json(200, pending()),
        Response::json(500, json!({"error":"claim response lost"})),
    ])
    .await;
    let model = Arc::new(MockModel::default());
    assert!(service(endpoint, model.clone()).tick().await.is_err());
    assert!(model.requests.lock().await.is_empty());
    assert_eq!(server.await.unwrap().len(), 2);
}

#[tokio::test]
async fn uninspected_repairs_are_rejected_and_finalize_only_the_claim() {
    let (endpoint, server) = test_http::server(vec![
        Response::json(200, pending()),
        Response::json(200, claimed()),
        Response::json(200, json!({"status":"failed"})),
    ])
    .await;
    let model = Arc::new(MockModel::scripted(vec![repair("invented-hash")]));
    assert!(service(endpoint, model).tick().await.is_err());
    let requests = server.await.unwrap();
    assert_eq!(requests[2].path, format!("/jobs/{ID}/repair/fail"));
    assert_eq!(requests[2].body["attempt"], 1);
    assert!(requests[2].body.get("edits").is_none());
}

#[tokio::test]
async fn uncertain_repair_submission_is_not_replayed_or_replaced_with_a_new_job() {
    let (endpoint, server) = test_http::server(vec![
        Response::json(200, pending()),
        Response::json(200, claimed()),
        Response::json(
            200,
            json!({"sha256":"candidate-hash","content":"guild.member_count"}),
        ),
        Response::json(500, json!({"error":"submit outcome unknown"})),
        Response::json(400, json!({"error":"build already started"})),
    ])
    .await;
    let model = Arc::new(MockModel::scripted(vec![read(), repair("candidate-hash")]));
    assert!(service(endpoint, model).tick().await.is_err());
    let requests = server.await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path.ends_with("/repair/submit"))
            .count(),
        1
    );
    assert!(requests.iter().all(|r| r.path != "/jobs"));
}

#[tokio::test]
async fn explanatory_replies_get_a_bounded_chance_to_submit_actual_repairs() {
    let (endpoint, server) = test_http::server(vec![
        Response::json(200, pending()),
        Response::json(200, claimed()),
        Response::json(
            200,
            json!({"sha256":"candidate-hash","content":"guild.member_count"}),
        ),
        Response::json(200, json!({"id":ID,"status":"queued"})),
    ])
    .await;
    let model = Arc::new(MockModel::scripted(vec![
        json!({"role":"assistant","content":"I'll fix that now."}),
        read(),
        repair("candidate-hash"),
    ]));
    service(endpoint, model.clone()).tick().await.unwrap();
    assert_eq!(model.requests.lock().await.len(), 3);
    assert_eq!(server.await.unwrap().len(), 4);
}

#[tokio::test]
async fn unavailable_candidate_read_can_be_corrected_without_repeating_a_write() {
    let (endpoint, server) = test_http::server(vec![
        Response::json(200, pending()),
        Response::json(200, claimed()),
        Response::json(400, json!({"error":"Source file not found"})),
        Response::json(
            200,
            json!({"sha256":"candidate-hash","content":"guild.member_count"}),
        ),
        Response::json(200, json!({"id":ID,"status":"queued"})),
    ])
    .await;
    let model = Arc::new(MockModel::scripted(vec![
        read(),
        read(),
        repair("candidate-hash"),
    ]));
    service(endpoint, model.clone()).tick().await.unwrap();
    let requests = server.await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path.ends_with("/repair/submit"))
            .count(),
        1
    );
    let seen = model.requests.lock().await;
    assert!(
        seen[1].0.last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("read_error")
    );
}

#[tokio::test]
async fn a_wrong_hash_is_corrected_before_any_submission() {
    let (endpoint, server) = test_http::server(vec![
        Response::json(200, pending()),
        Response::json(200, claimed()),
        Response::json(
            200,
            json!({"sha256":"candidate-hash","content":"guild.member_count"}),
        ),
        Response::json(200, json!({"id":ID,"status":"queued"})),
    ])
    .await;
    let model = Arc::new(MockModel::scripted(vec![
        read(),
        repair("made-up"),
        repair("candidate-hash"),
    ]));
    service(endpoint, model.clone()).tick().await.unwrap();
    let requests = server.await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path.ends_with("/repair/submit"))
            .count(),
        1
    );
    let seen = model.requests.lock().await;
    assert!(
        seen[2].0.last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("invalid_repair_arguments")
    );
}

#[tokio::test]
#[ignore = "Uses real Claude and rustc; updater and all Discord operations are local mocks."]
async fn live_model_repairs_a_real_missing_field_compiler_error() {
    live_repair_fixture("pub struct PartialGuild { pub approximate_member_count: Option<u64> }\npub fn count(guild: &PartialGuild) -> u64 { guild.member_count }\n#[test] fn welcome_count_preserves_actual_value() { assert_eq!(count(&PartialGuild { approximate_member_count: Some(252) }),252); assert_eq!(count(&PartialGuild { approximate_member_count: None }),0); }\n",
        "Correct count(&PartialGuild) to return its optional approximate member count, defaulting to zero in this isolated API fixture.","E0609").await;
}

#[tokio::test]
#[ignore = "Uses real Claude and rustc; reproduces the non-Send guard failure with no Discord mutations."]
async fn live_model_repairs_a_cache_guard_held_across_await() {
    live_repair_fixture(r#"use std::{future::Future, sync::{Arc,Mutex}, task::{Context,Wake,Poll}};
pub async fn count(cache: &Mutex<Option<u64>>) -> u64 {
    match *cache.lock().unwrap() { Some(total) => total, None => remote_count().await }
}
async fn remote_count() -> u64 {252}
fn assert_send<T:Send>(value:T)->T {value}
struct Noop;
impl Wake for Noop {fn wake(self:Arc<Self>) {}}
#[test] fn welcome_count_preserves_actual_value() {
    for value in [Some(252),None] {
        let cache=Mutex::new(value);
        let mut future=Box::pin(assert_send(count(&cache)));
        let waker=Arc::new(Noop).into();
        assert_eq!(future.as_mut().poll(&mut Context::from_waker(&waker)),Poll::Ready(252));
    }
}
"#, "Fix count so its future is Send. The cache guard is held across an await in the match fallback. Copy the owned Option<u64> in a separate synchronous scope before awaiting. Preserve assert_send and every test assertion. Do not change the function's async behavior or hide the error using unsafe, blocking executors or allowing warnings.","cannot be sent").await;
}

async fn live_repair_fixture(source: &'static str, goal: &str, expected_error: &str) {
    use std::{fs, process::Command};
    dotenvy::dotenv().ok();
    let key = std::env::var("ANTHROPIC_API_KEY").expect("Set ANTHROPIC_API_KEY");
    let root = std::env::temp_dir().join(format!(
        "botai-repair-smoke-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let path = root.join("candidate.rs");
    fs::write(&path, source).unwrap();
    let hash = String::from_utf8(
        Command::new("sha256sum")
            .arg(&path)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .split_whitespace()
    .next()
    .unwrap()
    .to_owned();
    let expected_hash = hash.clone();
    let compile = || {
        Command::new("rustc")
            .args(["--edition=2024", "--test", "-Dwarnings"])
            .arg(&path)
            .arg("-o")
            .arg(root.join("check"))
            .output()
            .unwrap()
    };
    let initial = compile();
    assert!(!initial.status.success());
    let diagnostic = String::from_utf8_lossy(&initial.stderr).to_string();
    assert!(diagnostic.contains(expected_error), "{diagnostic}");
    let mut context = claimed();
    context["instruction"] = json!(format!(
        "{goal} Preserve the regression test. src/commands.rs is the only candidate file in this isolated fixture. Do not add dependencies, Gateway handlers or other features."
    ));
    context["log_tail"] = json!(diagnostic);
    context["diff"] = json!(source);
    let (endpoint,server)=test_http::server_with(move|request| {
        let response=if request.path=="/repairs" {Response::json(200,pending())}
        else if request.path.ends_with("/repair/claim") {Response::json(200,context.clone())}
        else if request.path.contains("/source?") {
            let url=reqwest::Url::parse(&format!("http://updater{}",request.path)).unwrap();
            if url.query_pairs().any(|(key,_)|key=="path") {
                Response::json(200,json!({"path":"src/commands.rs","sha256":hash,"content":source,"start_line":1,"total_lines":3}))
            } else {Response::json(200,json!({"files":[{"path":"src/commands.rs","sha256":hash}]}))}
        } else if request.path.ends_with("/repair/submit") {Response::json(200,json!({"id":ID,"status":"queued"}))}
        else {Response::json(200,json!({"status":"failed"}))};
        let finished=request.path.ends_with("/repair/submit")||request.path.ends_with("/repair/fail");
        (response,finished)
    }).await;
    let model = Arc::new(crate::ai::Anthropic::new(key).unwrap());
    let result = service(endpoint, model).tick().await;
    let requests = server.await.unwrap();
    assert!(
        result.is_ok(),
        "{}; repair requests: {:?}",
        result.unwrap_err(),
        requests
            .iter()
            .map(|r| (&r.path, &r.body))
            .collect::<Vec<_>>()
    );
    let submission = requests
        .iter()
        .find(|r| r.path.ends_with("/repair/submit"))
        .expect("Model must submit an actual repair");
    let request: SubmitRepair =
        serde_json::from_value(json!({"edits":submission.body["edits"]})).unwrap();
    let mut repaired = source.to_owned();
    for edit in request.edits {
        assert_eq!(edit.path, "src/commands.rs");
        assert_eq!(
            edit.expected_sha256.as_deref(),
            Some(expected_hash.as_str())
        );
        assert_eq!(repaired.matches(&edit.find).count(), 1);
        repaired = repaired.replacen(&edit.find, &edit.replace, 1);
    }
    assert!(repaired.contains("fn welcome_count_preserves_actual_value()"));
    assert!(repaired.contains("fn count("));
    assert!(!repaired.contains("unsafe impl"));
    assert!(!repaired.contains("#[allow("));
    fs::write(&path, repaired).unwrap();
    let result = compile();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(Command::new(root.join("check")).status().unwrap().success());
}
