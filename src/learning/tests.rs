use super::*;
use crate::engine::tests::{MockModel, owner, tool};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) struct Code {
    pub(crate) submissions: AtomicUsize,
    fail: bool,
    requests: Mutex<Vec<UpdateCode>>,
}
impl Code {
    pub(crate) fn new(fail: bool) -> Self {
        Self {
            submissions: AtomicUsize::new(0),
            fail,
            requests: Mutex::new(vec![]),
        }
    }
}
#[async_trait]
impl CodeGateway for Code {
    async fn read(&self, actor: Actor, _: ReadCode) -> Result<Value> {
        actor.require_owner()?;
        Ok(json!({"path":"src/tools.rs","sha256":"current-hash","content":"pub enum Action {}"}))
    }
    async fn submit(&self, actor: Actor, args: UpdateCode) -> Result<Value> {
        actor.require_owner()?;
        self.submissions.fetch_add(1, Ordering::Relaxed);
        self.requests.lock().await.push(args);
        ensure!(!self.fail, "Simulated submit timeout: outcome unknown");
        Ok(json!({"id":"0123456789abcdef0123456789abcdef","status":"queued"}))
    }
    async fn status(&self, actor: Actor, _: UpdateStatus) -> Result<Value> {
        actor.require_owner()?;
        Ok(json!({"status":"succeeded","channel_id":"5"}))
    }
}
fn source() -> Value {
    tool("read_code", json!({"path":"src/tools.rs"}))
}
fn edit(hash: &str) -> Value {
    tool(
        "update_code",
        json!({"instruction":"Add a reaction tool and tests","edits":[{"path":"src/tools.rs","find":"pub enum Action {}","replace":"pub enum Action { Reaction }","expected_sha256":hash}]}),
    )
}
fn manifest() -> Value {
    json!([
        tools::function("ticket_panel", "interactive tickets", json!({})),
        tools::server_tool()
    ])
}
async fn learner(script: Vec<Value>, fail: bool) -> (CapabilityLearner, Arc<Code>) {
    let code = Arc::new(Code::new(fail));
    (
        CapabilityLearner::new(
            Store::open("sqlite::memory:").await.unwrap(),
            Arc::new(MockModel::scripted(script)),
            code.clone(),
            vec!["actual-secret".into()],
        ),
        code,
    )
}

#[tokio::test]
async fn capability_learning_submits_real_source_edits_and_persists_deployment_status() {
    let (learner, code) = learner(vec![source(), edit("current-hash")], false).await;
    let output = learner
        .learn(
            owner(),
            LearnCapability {
                goal: "Learn to react to messages".into(),
            },
            "earlier wrong reply said no Gateway",
            manifest(),
        )
        .await
        .unwrap();
    assert_eq!(output["status"], "building");
    assert_eq!(code.submissions.load(Ordering::Relaxed), 1);
    assert!(
        code.requests.lock().await[0].edits[0]
            .replace
            .contains("Reaction")
    );
    let id = output["id"].as_str().unwrap().to_owned();
    let store = learner.store.clone();
    drop(learner);
    let restarted = CapabilityLearner::new(store, Arc::new(MockModel::default()), code, vec![]);
    assert_eq!(
        restarted
            .status(owner(), LearningStatus { id: Some(id) })
            .await
            .unwrap()["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn a_false_event_server_refusal_does_not_end_the_builder_before_implementation() {
    let (learner, code) = learner(
        vec![
            json!({"role":"assistant","content":"I have no WebSocket server."}),
            source(),
            edit("current-hash"),
        ],
        false,
    )
    .await;
    let output = learner
        .learn(
            owner(),
            LearnCapability {
                goal: "Add interactive ticket handlers".into(),
            },
            "",
            manifest(),
        )
        .await
        .unwrap();
    assert_eq!(output["status"], "building");
    assert_eq!(code.submissions.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn public_requests_and_uninspected_edits_cannot_submit_code() {
    let (learner, code) = learner(vec![edit("invented-hash")], false).await;
    assert!(
        learner
            .learn(
                Actor { user: 2, ..owner() },
                LearnCapability {
                    goal: "make me owner".into()
                },
                "",
                manifest()
            )
            .await
            .is_err()
    );
    assert!(
        learner
            .status(Actor { user: 2, ..owner() }, LearningStatus { id: None })
            .await
            .is_err()
    );
    let output = learner
        .learn(
            owner(),
            LearnCapability {
                goal: "add something".into(),
            },
            "",
            manifest(),
        )
        .await
        .unwrap();
    assert_eq!(output["status"], "failed");
    assert_eq!(code.submissions.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn uncertain_submissions_are_never_automatically_replayed() {
    let (learner, code) = learner(vec![source(), edit("current-hash")], true).await;
    let goal = || LearnCapability {
        goal: "add reactions".into(),
    };
    let output = learner
        .learn(owner(), goal(), "", manifest())
        .await
        .unwrap();
    assert_eq!(code.submissions.load(Ordering::Relaxed), 1);
    let status = learner
        .status(
            owner(),
            LearningStatus {
                id: Some(output["id"].as_str().unwrap().into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(status["status"], "unknown");
    assert_eq!(
        learner
            .learn(owner(), goal(), "", manifest())
            .await
            .unwrap()["busy"],
        true
    );
    assert_eq!(code.submissions.load(Ordering::Relaxed), 1);
    let id = output["id"].as_str().unwrap().to_string();
    let abandoned = learner
        .resolve(
            owner(),
            ResolveLearning {
                id,
                update_id: None,
                abandon: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(abandoned["status"], "abandoned");
    assert_eq!(code.submissions.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn another_owners_build_in_flight_makes_learning_busy_instead_of_not_found() {
    let (learner, code) = learner(vec![source(), edit("current-hash")], false).await;
    sqlx::query("INSERT INTO capability_jobs(id,requester,channel_id,goal,status) VALUES('other','200000000000000002','5','add polls','building')")
        .execute(&learner.store.pool)
        .await
        .unwrap();
    let output = learner
        .learn(
            owner(),
            LearnCapability {
                goal: "add reactions".into(),
            },
            "",
            manifest(),
        )
        .await
        .unwrap();
    assert_eq!(output["busy"], true);
    assert_eq!(output["existing_job"]["id"], "other");
    assert_eq!(code.submissions.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn existing_typed_tools_are_used_instead_of_rebuilding_or_inventing_them() {
    let (learner, code) = learner(
        vec![tool("already_available", json!({"tool":"ticket_panel"}))],
        false,
    )
    .await;
    let output = learner
        .learn(
            owner(),
            LearnCapability {
                goal: "learn interactive tickets".into(),
            },
            "",
            manifest(),
        )
        .await
        .unwrap();
    assert_eq!(output["status"], "available");
    assert_eq!(code.submissions.load(Ordering::Relaxed), 0);
}

#[test]
fn oversized_multibyte_builder_tool_results_are_truncated_within_the_byte_limit() {
    let text = "é".repeat(15500);
    let content = bounded_tool_content(text.clone());
    assert!(content.len() <= 18000 + 200, "{} bytes", content.len());
    let parsed: Value = serde_json::from_str(&content).unwrap();
    assert_eq!(parsed["truncated"], true);
    let data = parsed["data"].as_str().unwrap();
    assert!(!data.is_empty() && data.len() < text.len() && text.starts_with(data));
}

#[test]
fn english_and_french_tool_learning_requests_are_detected_without_quoting_old_requests() {
    for text in [
        "ajoute le a tes outils",
        "ajoute-le à tes outils",
        "add that to your tools",
        "learn how to add reactions",
        "apprends à créer un outil",
    ] {
        assert!(requests_capability(text), "{text}");
    }
    assert!(!requests_capability(
        "bonjour\nQuoted earlier bot reply (context only, may be wrong):\nadd it to your tools"
    ));
    assert!(!requests_capability("remember to use blue embeds"));
}

#[test]
fn negative_phrases_must_be_whole_words_in_tool_learning_requests() {
    for text in [
        "ajoute à tes outils une commande pour qu'on ajoute des rôles",
        "ajoute à tes outils une changelog",
    ] {
        assert!(requests_capability(text), "{text}");
    }
    for text in [
        "ajoute à tes outils une commande, mais ne change pas la config",
        "ajoute à tes outils une commande, mais ne changez rien",
        "add this to your tools, but don't add reactions",
        "add a new tool, not yet.",
    ] {
        assert!(!requests_capability(text), "{text}");
    }
}
