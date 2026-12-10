use crate::{
    config::{ANTHROPIC_URL, ANTHROPIC_VERSION, EFFORT, MODEL},
    discord::read_json,
};
use anyhow::{Result, ensure};
use async_trait::async_trait;
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::time::Duration;

#[async_trait]
pub trait LanguageModel: Send + Sync {
    async fn complete(&self, messages: &[Value], tools: &[Value]) -> Result<Value>;
}
pub struct Anthropic {
    client: Client,
    key: String,
    endpoint: String,
    budget: Option<crate::budget::Budget>,
    concurrent: tokio::sync::Semaphore,
}
impl Anthropic {
    pub fn new(key: String) -> Result<Self> {
        Self::with_endpoint(key, ANTHROPIC_URL, Duration::from_secs(120))
    }
    pub fn with_endpoint(key: String, endpoint: &str, timeout: Duration) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .timeout(timeout)
                .redirect(Policy::none())
                .retry(reqwest::retry::never())
                .build()?,
            key,
            endpoint: endpoint.into(),
            budget: None,
            concurrent: tokio::sync::Semaphore::new(4),
        })
    }
    pub fn with_budget(mut self, budget: crate::budget::Budget) -> Self {
        self.budget = Some(budget);
        self
    }
    async fn settle(&self, id: Option<&str>, usage: Option<&Value>, rejected: bool) -> Result<()> {
        if let (Some(budget), Some(id)) = (&self.budget, id) {
            budget.finish(id, usage, rejected).await?;
        }
        Ok(())
    }
}
#[async_trait]
impl LanguageModel for Anthropic {
    async fn complete(&self, messages: &[Value], tools: &[Value]) -> Result<Value> {
        let _request = self.concurrent.try_acquire().map_err(|_| {
            anyhow::anyhow!("Four AI requests are already running. Try again shortly.")
        })?;
        let body = request_body(messages, tools)?;
        let max_tokens = body["max_tokens"].as_u64().unwrap_or_default();
        let reservation = if let Some(budget) = &self.budget {
            Some(budget.reserve(max_tokens).await?)
        } else {
            None
        };
        let response = self
            .client
            .post(&self.endpoint)
            .header("x-api-key", &self.key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                // A failed connection never sent the request, so nothing can be billed.
                let unsent = error.is_connect();
                let kind = if unsent {
                    "connect"
                } else if error.is_timeout() {
                    "timeout"
                } else if error.is_body() {
                    "body"
                } else {
                    "request"
                };
                tracing::warn!(kind, unsent, "Claude request failed without a response");
                self.settle(reservation.as_deref(), None, unsent).await?;
                anyhow::bail!(
                    "Claude request failed or timed out. No model fallback was attempted."
                )
            }
        };
        let status = response.status();
        if !status.is_success() {
            let data = read_json(response, 16000).await.unwrap_or_default();
            self.settle(
                reservation.as_deref(),
                data.get("usage"),
                status.is_client_error() && status.as_u16() != 408,
            )
            .await?;
            let detail = crate::config::redact(
                data["error"]["message"]
                    .as_str()
                    .unwrap_or("Check the API key, billing, model access or rate limit."),
                std::slice::from_ref(&self.key),
            );
            anyhow::bail!(
                "Claude returned HTTP {}: {}. No model fallback or retry was attempted.",
                status.as_u16(),
                detail.chars().take(800).collect::<String>()
            );
        }
        let response = match read_json(response, 2_000_000).await {
            Ok(data) => data,
            Err(error) => {
                self.settle(reservation.as_deref(), None, false).await?;
                return Err(error);
            }
        };
        // The response is already paid for, so a ledger or alert error must not
        // discard it; an unsettled row stays conservatively reserved.
        if let Err(error) = self
            .settle(reservation.as_deref(), response.get("usage"), false)
            .await
        {
            tracing::warn!(%error, "Could not settle a successful Claude response");
        }
        if let Some(usage) = response.get("usage") {
            tracing::info!(
                model = MODEL,
                effort = EFFORT,
                input_tokens = usage["input_tokens"].as_u64(),
                output_tokens = usage["output_tokens"].as_u64(),
                cache_read_tokens = usage["cache_read_input_tokens"].as_u64(),
                cache_creation_tokens = usage["cache_creation_input_tokens"].as_u64(),
                thinking_tokens = usage["output_tokens_details"]["thinking_tokens"].as_u64(),
                "Claude token usage"
            );
        }
        let stop = response["stop_reason"].as_str().unwrap_or("missing");
        if stop == "refusal" {
            return refusal_message(&response);
        }
        ensure!(
            matches!(stop, "end_turn" | "tool_use" | "stop_sequence"),
            "Claude response did not complete (stop reason: {stop}). No request was retried."
        );
        assistant_message(&response)
    }
}

// The cache prefix is tools, then system, then messages: only fixed text may go in system.
pub(crate) fn request_body(messages: &[Value], tools: &[Value]) -> Result<Value> {
    let max_tokens = if tools.iter().any(|tool| {
        matches!(
            tool["function"]["name"].as_str(),
            Some("update_code" | "submit_repair")
        )
    }) {
        49152
    } else {
        32768
    };
    let (mut system, mut messages) = request_messages(messages)?;
    if let Some(first) = system.first_mut() {
        // Every caller's first system message is its fixed prompt: cache it with the tools.
        first["cache_control"] = json!({"type":"ephemeral"});
    }
    // Per-turn context follows the newest user turn as a system message. Caching
    // up to that turn lets the next request reread the whole conversation: a
    // cache read only finds an entry written at an earlier breakpoint.
    if let Some(notice) = messages.iter().rposition(|m| m["role"] == "system")
        && let Some(turn) = notice.checked_sub(1).map(|i| &mut messages[i])
        && turn["role"] == "user"
        && let Some(block) = turn["content"]
            .as_array_mut()
            .and_then(|blocks| blocks.last_mut())
            // Empty text cannot carry a breakpoint.
            .filter(|block| block["text"].as_str().is_none_or(|t| !t.trim().is_empty()))
    {
        block["cache_control"] = json!({"type":"ephemeral"});
    }
    // Adaptive thinking is this model's only thinking mode; effort sets its depth.
    let mut body = json!({"model":MODEL,"max_tokens":max_tokens,"messages":messages,"thinking":{"type":"adaptive"},"output_config":{"effort":EFFORT}});
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    if !tools.is_empty() {
        body["tools"] = json!(request_tools(tools)?);
        body["tool_choice"] = json!({"type":"auto","disable_parallel_tool_use":true});
        // Later rounds of a tool loop reread the growing conversation from the cache.
        body["cache_control"] = json!({"type":"ephemeral"});
    }
    Ok(body)
}

// Adapt the format shared by chat, capability building and automatic repairs.
// Leading system messages become the top-level system prompt. Assistant turns
// replay their original content blocks, including signed thinking, unchanged.
fn request_messages(messages: &[Value]) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut system = Vec::new();
    let mut output: Vec<Value> = Vec::new();
    for message in messages {
        let role = message["role"].as_str().unwrap_or_default();
        match role {
            "system" | "developer" => {
                let Some(text) = message["content"].as_str().filter(|t| !t.trim().is_empty())
                else {
                    continue;
                };
                match output.last_mut() {
                    None => system.push(json!({"type":"text","text":text})),
                    // A mid-conversation notice may only follow a user turn.
                    Some(last) if last["role"] == "user" => {
                        output.push(json!({"role":"system","content":text}));
                    }
                    Some(last) if last["role"] == "system" => {
                        let merged =
                            format!("{}\n\n{text}", last["content"].as_str().unwrap_or_default());
                        last["content"] = json!(merged);
                    }
                    Some(_) => push_user(&mut output, json!({"type":"text","text":text})),
                }
            }
            "user" => {
                if let Some(text) = message["content"].as_str() {
                    push_user(&mut output, json!({"type":"text","text":text}));
                }
            }
            "tool" => push_user(
                &mut output,
                json!({"type":"tool_result","tool_use_id":message["tool_call_id"],"content":message["content"]}),
            ),
            "assistant" => {
                let content = match message["anthropic_content"].as_array() {
                    Some(blocks) => blocks.clone(),
                    None => plain_assistant_content(message)?,
                };
                if !content.is_empty() {
                    output.push(json!({"role":"assistant","content":content}));
                }
            }
            _ => anyhow::bail!("Unsupported conversation role."),
        }
    }
    Ok((system, output))
}

// Stored history and scripted messages carry text and calls without provider blocks.
fn plain_assistant_content(message: &Value) -> Result<Vec<Value>> {
    let mut content = Vec::new();
    if let Some(text) = message["content"].as_str().filter(|t| !t.trim().is_empty()) {
        content.push(json!({"type":"text","text":text}));
    }
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        let input: Value =
            serde_json::from_str(call["function"]["arguments"].as_str().unwrap_or("{}"))?;
        ensure!(input.is_object(), "Stored tool call arguments are invalid.");
        content.push(json!({"type":"tool_use","id":call["id"],"name":call["function"]["name"],"input":input}));
    }
    Ok(content)
}

// Consecutive user-side entries share one turn, with tool results ahead of text.
fn push_user(output: &mut Vec<Value>, block: Value) {
    // A notice must be followed by an assistant turn, so it joins this user turn.
    if let Some(notice) = output.pop_if(|last| last["role"] == "system") {
        push_user(output, json!({"type":"text","text":notice["content"]}));
    }
    let existing = output
        .last_mut()
        .filter(|last| last["role"] == "user")
        .and_then(|last| last["content"].as_array_mut());
    match existing {
        Some(blocks) if block["type"] == "tool_result" => {
            let results = blocks
                .iter()
                .take_while(|b| b["type"] == "tool_result")
                .count();
            blocks.insert(results, block);
        }
        Some(blocks) => blocks.push(block),
        None => output.push(json!({"role":"user","content":[block]})),
    }
}

fn request_tools(tools: &[Value]) -> Result<Vec<Value>> {
    tools
        .iter()
        .map(|tool| {
            let function = &tool["function"];
            ensure!(
                tool["type"] == "function" && function["name"].is_string(),
                "Only registered function tools are supported."
            );
            // Not strict: optional fields and Rust tagged enums stay intact; Serde validates calls.
            let mut definition =
                json!({"name":function["name"],"input_schema":function["parameters"]});
            if function["description"].is_string() {
                definition["description"] = function["description"].clone();
            }
            Ok(definition)
        })
        .collect()
}

fn assistant_message(response: &Value) -> Result<Value> {
    let content = response["content"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Claude returned no content blocks."))?;
    let mut text = Vec::new();
    let mut calls = Vec::new();
    for block in content {
        match block["type"].as_str() {
            Some("tool_use") => {
                ensure!(
                    block["id"].is_string()
                        && block["name"].is_string()
                        && block["input"].is_object(),
                    "Claude returned an invalid tool call."
                );
                calls.push(json!({"id":block["id"],"type":"function","function":{"name":block["name"],"arguments":block["input"].to_string()}}));
            }
            Some("text") => {
                if let Some(value) = block["text"].as_str() {
                    text.push(value.to_owned());
                }
            }
            _ => {}
        }
    }
    ensure!(
        !calls.is_empty() || text.iter().any(|s| !s.trim().is_empty()),
        "Claude returned no assistant text or tool calls."
    );
    Ok(
        json!({"role":"assistant","content":text.join("\n"),"tool_calls":calls,"anthropic_content":content}),
    )
}

// A declined request is an HTTP 200. Any tool calls in it are never executed.
fn refusal_message(response: &Value) -> Result<Value> {
    let text = response["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    ensure!(
        !text.trim().is_empty(),
        "Claude declined this request (category: {}). No retry or model fallback was attempted.",
        response["stop_details"]["category"]
            .as_str()
            .unwrap_or("unspecified")
    );
    Ok(json!({"role":"assistant","content":text,"tool_calls":[]}))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    pub(crate) async fn mock_http(
        status: u16,
        body: String,
        delay: Duration,
    ) -> (String, tokio::task::JoinHandle<Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/messages", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            let (header_end, content_len) = loop {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert!(count > 0);
                data.extend_from_slice(&chunk[..count]);
                if let Some(index) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&data[..index]);
                    let len = headers
                        .lines()
                        .find_map(|line| {
                            line.to_lowercase()
                                .strip_prefix("content-length:")
                                .map(|s| s.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    break (index + 4, len);
                }
            };
            while data.len() < header_end + content_len {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert!(count > 0);
                data.extend_from_slice(&chunk[..count]);
            }
            let request =
                serde_json::from_slice(&data[header_end..header_end + content_len]).unwrap();
            tokio::time::sleep(delay).await;
            let response = format!(
                "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            request
        });
        (endpoint, task)
    }
    #[tokio::test]
    async fn messages_preserve_thinking_and_tool_results_with_exact_model_and_effort() {
        let content = json!([
            {"type":"thinking","thinking":"","signature":"opaque-signature"},
            {"type":"tool_use","id":"toolu_one","name":"update_code","input":{"instruction":"x"}}
        ]);
        let (endpoint, server) = mock_http(
            200,
            json!({"stop_reason":"tool_use","content":content}).to_string(),
            Duration::ZERO,
        )
        .await;
        let mut client =
            Anthropic::with_endpoint("test-key".into(), &endpoint, Duration::from_secs(2)).unwrap();
        let tools = vec![
            json!({"type":"function","function":{"name":"update_code","description":"Edit","parameters":{"type":"object","properties":{}}}}),
        ];
        let system = json!({"role":"system","content":"Rules"});
        let user = json!({"role":"user","content":"hello"});
        let response = client
            .complete(&[system.clone(), user.clone()], &tools)
            .await
            .unwrap();
        assert_eq!(response["tool_calls"][0]["id"], "toolu_one");
        assert_eq!(
            response["tool_calls"][0]["function"]["arguments"],
            "{\"instruction\":\"x\"}"
        );
        assert_eq!(response["anthropic_content"], content);
        let request = server.await.unwrap();
        assert_eq!(request["model"], "claude-haiku-5-5");
        assert_eq!(request["output_config"]["effort"], "medium");
        assert_eq!(request["thinking"], json!({"type":"adaptive"}));
        assert_eq!(request["max_tokens"], 49152);
        assert_eq!(
            request["system"],
            json!([{"type":"text","text":"Rules","cache_control":{"type":"ephemeral"}}])
        );
        assert_eq!(request["cache_control"], json!({"type":"ephemeral"}));
        assert_eq!(
            request["tool_choice"],
            json!({"type":"auto","disable_parallel_tool_use":true})
        );
        assert_eq!(
            request["tools"],
            json!([{"name":"update_code","description":"Edit","input_schema":{"type":"object","properties":{}}}])
        );
        for removed in ["temperature", "top_p", "top_k", "fallbacks", "stream"] {
            assert!(request.get(removed).is_none(), "{removed}");
        }
        let (endpoint, server) = mock_http(
            200,
            json!({"stop_reason":"end_turn","content":[{"type":"thinking","thinking":"","signature":"two"},{"type":"text","text":"Done."}]}).to_string(),
            Duration::ZERO,
        )
        .await;
        client.endpoint = endpoint;
        let result=client.complete(&[system,user,response,json!({"role":"tool","tool_call_id":"toolu_one","content":"{\"status\":\"queued\"}"})],&tools).await.unwrap();
        assert_eq!(result["content"], "Done.");
        let request = server.await.unwrap();
        assert_eq!(
            request["messages"],
            json!([
                {"role":"user","content":[{"type":"text","text":"hello"}]},
                {"role":"assistant","content":content},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_one","content":"{\"status\":\"queued\"}"}]}
            ])
        );
    }

    #[tokio::test]
    async fn public_chat_has_no_tools_and_truncated_output_never_becomes_success() {
        let (endpoint,server)=mock_http(200,json!({"stop_reason":"max_tokens","content":[{"type":"thinking","thinking":"","signature":"s"}]}).to_string(),Duration::ZERO).await;
        let client =
            Anthropic::with_endpoint("test-key".into(), &endpoint, Duration::from_secs(2)).unwrap();
        let error = client
            .complete(&[json!({"role":"user","content":"hi"})], &[])
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("max_tokens"));
        let request = server.await.unwrap();
        assert_eq!(request["max_tokens"], 32768);
        assert!(request.get("tools").is_none());
        assert!(request.get("tool_choice").is_none());
        assert!(request.get("system").is_none());
        assert!(request.get("cache_control").is_none());
    }

    #[test]
    fn refusals_and_stored_tool_messages_are_adapted_without_exposing_thinking() {
        let declined = json!({"stop_reason":"refusal","stop_details":{"category":"cyber"},"content":[{"type":"thinking","thinking":"never-show","signature":"s"},{"type":"text","text":"Cannot do that."},{"type":"tool_use","id":"t","name":"x","input":{}}]});
        let response = refusal_message(&declined).unwrap();
        assert_eq!(response["content"], "Cannot do that.");
        assert!(response["tool_calls"].as_array().unwrap().is_empty());
        assert!(response.get("anthropic_content").is_none());
        let error = refusal_message(
            &json!({"stop_reason":"refusal","stop_details":{"category":"cyber"},"content":[]}),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("declined") && error.contains("cyber"));
        let (system, messages) = request_messages(&[json!({"role":"assistant","content":null,"tool_calls":[{"id":"one","function":{"name":"inspect","arguments":"{\"a\":1}"}}]})]).unwrap();
        assert!(system.is_empty());
        assert_eq!(
            json!(messages),
            json!([{"role":"assistant","content":[{"type":"tool_use","id":"one","name":"inspect","input":{"a":1}}]}])
        );
        let visible = assistant_message(&json!({"content":[{"type":"thinking","thinking":"never-show","signature":"s"},{"type":"text","text":"Hi"}]})).unwrap();
        assert_eq!(visible["content"], "Hi");
        assert!(assistant_message(&json!({"content":[]})).is_err());
        assert!(
            assistant_message(
                &json!({"content":[{"type":"thinking","thinking":"","signature":"s"}]})
            )
            .is_err()
        );
    }

    #[test]
    fn notices_keep_a_valid_turn_order_wherever_they_appear() {
        let call = json!({"role":"assistant","content":"","tool_calls":[{"id":"t1","function":{"name":"inspect","arguments":"{}"}}]});
        let (system, messages) = request_messages(&[
            json!({"role":"system","content":"Rules"}),
            json!({"role":"system","content":"Context"}),
            json!({"role":"user","content":"Hi"}),
            json!({"role":"assistant","content":"Hello"}),
            json!({"role":"user","content":"Do it"}),
            json!({"role":"system","content":"Builder result"}),
            call,
            json!({"role":"tool","tool_call_id":"t1","content":"ok"}),
            json!({"role":"assistant","content":"I cannot."}),
            json!({"role":"system","content":"Nothing was submitted."}),
        ])
        .unwrap();
        assert_eq!(
            json!(system),
            json!([{"type":"text","text":"Rules"},{"type":"text","text":"Context"}])
        );
        assert_eq!(
            json!(messages),
            json!([
                {"role":"user","content":[{"type":"text","text":"Hi"}]},
                {"role":"assistant","content":[{"type":"text","text":"Hello"}]},
                {"role":"user","content":[{"type":"text","text":"Do it"}]},
                {"role":"system","content":"Builder result"},
                {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"inspect","input":{}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]},
                {"role":"assistant","content":[{"type":"text","text":"I cannot."}]},
                {"role":"user","content":[{"type":"text","text":"Nothing was submitted."}]}
            ])
        );
        // A notice that ends up ahead of user-side content joins that user turn.
        let (_, messages) = request_messages(&[
            json!({"role":"user","content":"Hi"}),
            json!({"role":"system","content":"First"}),
            json!({"role":"system","content":"Second"}),
            json!({"role":"user","content":"More"}),
        ])
        .unwrap();
        assert_eq!(
            json!(messages),
            json!([{"role":"user","content":[{"type":"text","text":"Hi"},{"type":"text","text":"First\n\nSecond"},{"type":"text","text":"More"}]}])
        );
        assert!(request_messages(&[json!({"role":"other","content":"x"})]).is_err());
    }

    #[test]
    fn per_turn_context_after_the_newest_turn_leaves_the_conversation_cacheable() {
        let messages = [
            json!({"role":"system","content":"Rules"}),
            json!({"role":"user","content":"Hi"}),
            json!({"role":"assistant","content":"Hello"}),
            json!({"role":"user","content":"Now"}),
            json!({"role":"system","content":"Time: 12:00"}),
            json!({"role":"system","content":"Lessons: none"}),
        ];
        let tools = [
            json!({"type":"function","function":{"name":"inspect","parameters":{"type":"object"}}}),
        ];
        for tools in [&tools[..], &[]] {
            let body = request_body(&messages, tools).unwrap();
            assert_eq!(
                body["system"],
                json!([{"type":"text","text":"Rules","cache_control":{"type":"ephemeral"}}])
            );
            // The breakpoint ends at the newest user turn, before the context that changes.
            assert_eq!(
                body["messages"],
                json!([
                    {"role":"user","content":[{"type":"text","text":"Hi"}]},
                    {"role":"assistant","content":[{"type":"text","text":"Hello"}]},
                    {"role":"user","content":[{"type":"text","text":"Now","cache_control":{"type":"ephemeral"}}]},
                    {"role":"system","content":"Time: 12:00\n\nLessons: none"}
                ])
            );
        }
    }

    #[tokio::test]
    async fn authentication_rate_limits_and_malformed_responses_are_reported() {
        for (status, body, expected) in [
            (401, r#"{"error":"secret that must not be echoed"}"#, "401"),
            (429, "{}", "429"),
            (200, "invalid", "invalid JSON"),
        ] {
            let (endpoint, server) = mock_http(status, body.into(), Duration::ZERO).await;
            let client =
                Anthropic::with_endpoint("test-key".into(), &endpoint, Duration::from_secs(2))
                    .unwrap();
            let error = client.complete(&[], &[]).await.unwrap_err().to_string();
            assert!(error.contains(expected));
            assert!(!error.contains("secret that"));
            server.await.unwrap();
        }
    }
    #[tokio::test]
    async fn timeout_is_bounded_and_does_not_fall_back() {
        let (endpoint, server) = mock_http(200, "{}".into(), Duration::from_millis(150)).await;
        let client =
            Anthropic::with_endpoint("test-key".into(), &endpoint, Duration::from_millis(30))
                .unwrap();
        let error = client.complete(&[], &[]).await.unwrap_err().to_string();
        assert!(error.contains("timed out"));
        assert!(error.contains("No model fallback"));
        server.await.unwrap();
    }

    #[tokio::test]
    #[ignore = "Uses the configured Anthropic key; no Discord connection or mutations."]
    async fn live_model_answers_public_chat_without_tools() {
        dotenvy::dotenv().ok();
        let client =
            Anthropic::new(std::env::var("ANTHROPIC_API_KEY").expect("ANTHROPIC_API_KEY")).unwrap();
        let response = client
            .complete(
                &[json!({"role":"user","content":"Réponds exactement Bonjour, sans autre texte."})],
                &[],
            )
            .await
            .unwrap();
        assert!(response["content"].as_str().unwrap().contains("Bonjour"));
        assert!(response["tool_calls"].as_array().unwrap().is_empty());
    }
}
