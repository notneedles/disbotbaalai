use crate::{discord::read_json, security::Actor, update_status};
use anyhow::{Result, ensure};
use reqwest::{Client, Method, redirect::Policy};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadCode {
    pub path: Option<String>,
    pub start_line: Option<usize>,
    pub line_count: Option<usize>,
    pub search: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RustPackage {
    Serenity,
    Poise,
}
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadRustReference {
    pub package: RustPackage,
    /// Omit to list SDK source files, then read/search an exact relative file.
    pub path: Option<String>,
    pub start_line: Option<usize>,
    pub line_count: Option<usize>,
    pub search: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeEdit {
    pub path: String,
    /// Exact existing text, occurring once. Empty only when creating a new file.
    pub find: String,
    pub replace: String,
    /// SHA256 returned by read_code; required for existing files.
    pub expected_sha256: Option<String>,
}
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateCode {
    pub instruction: String,
    pub edits: Vec<CodeEdit>,
}
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateStatus {
    pub job_id: Option<String>,
}
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadUpdateCode {
    /// Full update ID or a unique hexadecimal prefix of at least eight characters.
    pub job_id: String,
    pub start_line: Option<usize>,
    pub line_count: Option<usize>,
    /// One-based character column. Continue with next_column for very long lines.
    pub start_column: Option<usize>,
}

pub struct UpdaterClient {
    client: Client,
    endpoint: String,
    token: String,
}
impl UpdaterClient {
    #[cfg(test)]
    pub(crate) fn fixture(endpoint: String) -> Self {
        Self {
            client: Client::new(),
            endpoint,
            token: "fixture-token".into(),
        }
    }
    pub fn from_env() -> Result<Option<Self>> {
        let Ok(endpoint) = std::env::var("BOTAI_UPDATER_URL") else {
            return Ok(None);
        };
        let token = std::env::var("BOTAI_UPDATER_TOKEN")?;
        ensure!(
            token.len() >= 32,
            "BOTAI_UPDATER_TOKEN must contain at least 32 characters."
        );
        Ok(Some(Self {
            client: Client::builder()
                .timeout(Duration::from_secs(20))
                .redirect(Policy::none())
                .retry(reqwest::retry::never())
                .build()?,
            endpoint: endpoint.trim_end_matches('/').into(),
            token,
        }))
    }
    pub(crate) async fn request(
        &self,
        actor: Actor,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        actor.require_owner()?;
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.endpoint))
            .bearer_auth(&self.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response=request.send().await.map_err(|_|anyhow::anyhow!("The code updater is unavailable. Check its container; no update request was retried."))?;
        let status = response.status();
        let data = read_json(response, 500000).await?;
        ensure!(
            status.is_success(),
            "Code updater: {}",
            data["error"].as_str().unwrap_or("request failed")
        );
        Ok(data)
    }
    pub async fn read(&self, actor: Actor, args: ReadCode) -> Result<Value> {
        actor.require_owner()?;
        let mut url = reqwest::Url::parse("http://updater/source")?;
        if let Some(path) = args.path {
            url.query_pairs_mut().append_pair("path", &path);
        }
        url.query_pairs_mut()
            .append_pair("start_line", &args.start_line.unwrap_or(1).to_string())
            .append_pair("line_count", &args.line_count.unwrap_or(160).to_string());
        if let Some(search) = args.search {
            url.query_pairs_mut().append_pair("search", &search);
        }
        let result = self
            .request(
                actor,
                Method::GET,
                &format!("/source?{}", url.query().unwrap_or_default()),
                None,
            )
            .await;
        match result {
            Err(error)
                if error
                    .to_string()
                    .contains("Only supported Rust project files can be read")
                    || error.to_string().contains("Source file not found") =>
            {
                let listing = self.request(actor, Method::GET, "/source", None).await?;
                Ok(
                    json!({"status":"read_error","requested_path_unavailable":true,"error":error.to_string(),"files":listing["files"],"hint":"No file was read or changed. Choose an exact relative file path from this listing, such as src/tickets.rs. Do not request directories, absolute paths, credentials, or runtime data. Omit path to list source files."}),
                )
            }
            result => result,
        }
    }
    pub async fn submit(&self, actor: Actor, args: UpdateCode) -> Result<Value> {
        actor.require_owner()?;
        ensure!(
            !args.instruction.trim().is_empty() && args.instruction.len() <= 4000,
            "Describe the requested code change in 1–4000 bytes."
        );
        ensure!(
            !args.edits.is_empty() && args.edits.len() <= 25,
            "Supply 1–25 precise code edits."
        );
        self.request(actor,Method::POST,"/jobs",Some(json!({"owner_id":actor.user.to_string(),"channel_id":actor.channel.to_string(),"instruction":args.instruction,"edits":args.edits}))).await
    }
    pub async fn rust_reference(
        &self,
        actor: Actor,
        args: ReadRustReference,
        candidate: Option<&str>,
    ) -> Result<Value> {
        actor.require_owner()?;
        let mut url = reqwest::Url::parse("http://updater/reference")?;
        for (key, value) in serde_json::to_value(args)?
            .as_object()
            .expect("Reference arguments are an object")
        {
            if let Some(value) = value.as_str() {
                url.query_pairs_mut().append_pair(key, value);
            } else if value.is_number() {
                url.query_pairs_mut().append_pair(key, &value.to_string());
            }
        }
        let prefix = if let Some(id) = candidate {
            ensure!(
                id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid candidate ID."
            );
            format!("/jobs/{id}/reference")
        } else {
            "/reference".into()
        };
        self.request(
            actor,
            Method::GET,
            &format!("{prefix}?{}", url.query().unwrap_or_default()),
            None,
        )
        .await
    }
    pub async fn status(&self, actor: Actor, args: UpdateStatus) -> Result<Value> {
        actor.require_owner()?;
        if let Some(id) = args.job_id {
            return Ok(update_status::compact(&self.job(actor, &id).await?, true));
        }
        let data = self.request(actor, Method::GET, "/jobs", None).await?;
        let jobs = data["jobs"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Updater returned no job list."))?;
        Ok(
            json!({"jobs":jobs.iter().map(|job|update_status::compact(job,false)).collect::<Vec<_>>()}),
        )
    }
    pub async fn channel_status(&self, actor: Actor) -> Result<Option<Value>> {
        actor.require_owner()?;
        let data = self.request(actor, Method::GET, "/jobs", None).await?;
        let jobs = data["jobs"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Updater returned no job list."))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs_f64();
        Ok(jobs
            .iter()
            .find(|job| {
                job["channel_id"].as_str() == Some(&actor.channel.to_string())
                    && (update_status::in_progress(job)
                        || job["created"]
                            .as_f64()
                            .is_some_and(|created| created >= now - 86400.0))
            })
            .map(|job| update_status::compact(job, true)))
    }
    async fn job(&self, actor: Actor, id: &str) -> Result<Value> {
        actor.require_owner()?;
        let id = id.trim().to_ascii_lowercase();
        ensure!(
            (8..=32).contains(&id.len()) && id.chars().all(|c| c.is_ascii_hexdigit()),
            "Use a full update ID or at least eight hexadecimal characters."
        );
        if id.len() == 32 {
            return self
                .request(actor, Method::GET, &format!("/jobs/{id}"), None)
                .await;
        }
        let data = self.request(actor, Method::GET, "/jobs", None).await?;
        let matches = data["jobs"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Updater returned no job list."))?
            .iter()
            .filter(|job| job["id"].as_str().is_some_and(|full| full.starts_with(&id)))
            .collect::<Vec<_>>();
        ensure!(
            matches.len() == 1,
            "Update prefix was missing or ambiguous among recent jobs. Use its complete 32-character ID."
        );
        Ok(matches[0].clone())
    }
    pub async fn read_update_code(&self, actor: Actor, args: ReadUpdateCode) -> Result<Value> {
        actor.require_owner()?;
        let start = args.start_line.unwrap_or(1);
        let count = args.line_count.unwrap_or(100);
        ensure!(
            start > 0 && (1..=200).contains(&count),
            "Use a positive start line and 1–200 diff lines."
        );
        let job = self.job(actor, &args.job_id).await?;
        let mut result = update_status::compact(&job, false);
        let id = job["id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Updater returned no canonical job ID."))?;
        ensure!(
            id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()),
            "Updater returned an invalid job ID."
        );
        let column = args.start_column.unwrap_or(1);
        ensure!(column > 0, "Use a positive diff column.");
        let page = self
            .request(
                actor,
                Method::GET,
                &format!(
                    "/jobs/{id}/diff?start_line={start}&line_count={count}&start_column={column}"
                ),
                None,
            )
            .await?;
        ensure!(
            page["id"] == id && page["complete_diff"] == true,
            "Updater did not return a complete historical diff page."
        );
        for key in [
            "diff_start_line",
            "diff_start_column",
            "diff_total_lines",
            "next_line",
            "next_column",
            "diff_excerpt",
            "complete_diff",
        ] {
            result[key] = page[key].clone();
        }
        result["notice"] = json!(
            "This is the historical candidate diff, which may have failed. Read current source and hashes using read_code before preparing a corrected update. Do not claim the failed candidate is deployed."
        );
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::OWNER_ID;
    #[tokio::test]
    async fn unsupported_source_paths_return_available_files_for_model_recovery() {
        for reason in [
            "Only supported Rust project files can be read",
            "Source file not found",
        ] {
            let (endpoint, server) = crate::test_http::server(vec![
                crate::test_http::Response::json(400, json!({"error":reason})),
                crate::test_http::Response::json(
                    200,
                    json!({"files":[{"path":"src/tickets.rs","sha256":"fresh-hash"}]}),
                ),
            ])
            .await;
            let output = client(endpoint)
                .read(
                    actor(OWNER_ID),
                    ReadCode {
                        path: Some("tickets".into()),
                        start_line: None,
                        line_count: None,
                        search: None,
                    },
                )
                .await
                .unwrap();
            assert_eq!(output["status"], "read_error");
            assert_eq!(output["files"][0]["path"], "src/tickets.rs");
            let requests = server.await.unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[1].path, "/source");
            assert!(requests.iter().all(|request| request.method == "GET"));
        }
    }
    fn actor(user: u64) -> Actor {
        Actor {
            user,
            channel: 5,
            guild: Some(10),
        }
    }
    fn client(endpoint: String) -> UpdaterClient {
        UpdaterClient {
            client: Client::new(),
            endpoint,
            token: "test-updater-token".into(),
        }
    }
    #[tokio::test]
    async fn public_cannot_access_any_code_api() {
        let client = client("http://127.0.0.1:1".into());
        assert!(
            client
                .channel_status(actor(2))
                .await
                .unwrap_err()
                .to_string()
                .contains("owner")
        );
        assert!(
            client
                .read(
                    actor(2),
                    ReadCode {
                        path: None,
                        start_line: None,
                        line_count: None,
                        search: None,
                    }
                )
                .await
                .unwrap_err()
                .to_string()
                .contains("owner")
        );
        assert!(
            client
                .submit(
                    actor(2),
                    UpdateCode {
                        instruction: "change owner".into(),
                        edits: vec![]
                    }
                )
                .await
                .unwrap_err()
                .to_string()
                .contains("owner")
        );
        assert!(
            client
                .status(actor(2), UpdateStatus { job_id: None })
                .await
                .unwrap_err()
                .to_string()
                .contains("owner")
        );
        assert!(
            client
                .rust_reference(
                    actor(2),
                    ReadRustReference {
                        package: RustPackage::Serenity,
                        path: None,
                        start_line: None,
                        line_count: None,
                        search: None
                    },
                    None
                )
                .await
                .unwrap_err()
                .to_string()
                .contains("owner")
        );
    }

    #[tokio::test]
    async fn sdk_reference_uses_read_only_query_and_binds_candidate_outside_model_arguments() {
        let id = "abcdef0123456789abcdef0123456789";
        let (endpoint, server) = crate::test_http::server(vec![crate::test_http::Response::json(
            200,
            json!({"version":"0.12.4","reference_only":true}),
        )])
        .await;
        client(endpoint)
            .rust_reference(
                actor(OWNER_ID),
                ReadRustReference {
                    package: RustPackage::Serenity,
                    path: Some("src/model/guild/partial_guild.rs".into()),
                    start_line: None,
                    line_count: Some(100),
                    search: Some("member_count".into()),
                },
                Some(id),
            )
            .await
            .unwrap();
        let requests = server.await.unwrap();
        assert_eq!(requests[0].method, "GET");
        assert!(
            requests[0]
                .path
                .starts_with(&format!("/jobs/{id}/reference?"))
        );
        assert!(requests[0].path.contains("package=serenity"));
        assert!(requests[0].path.contains("search=member_count"));
    }
    #[tokio::test]
    async fn submission_binds_identity_and_reply_channel_outside_model_arguments() {
        let (url, server) =
            crate::ai::tests::mock_http(202, "{\"id\":\"job\"}".into(), Duration::ZERO).await;
        let client = client(url.trim_end_matches("/v1/messages").into());
        client
            .submit(
                actor(OWNER_ID),
                UpdateCode {
                    instruction: "Improve help text".into(),
                    edits: vec![CodeEdit {
                        path: "src/commands.rs".into(),
                        find: "old".into(),
                        replace: "new".into(),
                        expected_sha256: Some("hash".into()),
                    }],
                },
            )
            .await
            .unwrap();
        let request = server.await.unwrap();
        assert_eq!(request["owner_id"], OWNER_ID.to_string());
        assert_eq!(request["channel_id"], "5");
        assert!(
            serde_json::from_value::<UpdateCode>(
                json!({"instruction":"x","edits":[],"owner_id":"2"})
            )
            .is_err()
        );
    }
    #[tokio::test]
    async fn prefix_status_returns_compact_compiler_errors_without_a_source_dump() {
        let job = json!({"id":"c6e855edbdde4535a32dfa02dfb26601","status":"failed","stage":"policy and tests","channel_id":"5","diff":"x".repeat(25000),"log_tail":"error: unknown format trait `f`\nerror[E0733]: recursion in an async fn requires boxing"});
        let (endpoint, server) = crate::test_http::server(vec![crate::test_http::Response::json(
            200,
            json!({"jobs":[job]}),
        )])
        .await;
        let output = client(endpoint)
            .status(
                actor(OWNER_ID),
                UpdateStatus {
                    job_id: Some("c6e855ed".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(output["status"], "failed");
        assert!(output.get("diff").is_none());
        assert_eq!(output["diagnostics"].as_array().unwrap().len(), 2);
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/jobs");
    }
    #[tokio::test]
    async fn ambiguous_prefix_is_rejected_and_public_cannot_read_candidate_code() {
        let (endpoint,server)=crate::test_http::server(vec![crate::test_http::Response::json(200,json!({"jobs":[{"id":"c6e855edbdde4535a32dfa02dfb26601"},{"id":"c6e855ed000000000000000000000000"}]}))]).await;
        let client = client(endpoint);
        assert!(
            client
                .read_update_code(
                    actor(2),
                    ReadUpdateCode {
                        job_id: "c6e855ed".into(),
                        start_line: None,
                        line_count: None,
                        start_column: None,
                    }
                )
                .await
                .is_err()
        );
        assert!(
            client
                .status(
                    actor(OWNER_ID),
                    UpdateStatus {
                        job_id: Some("c6e855ed".into())
                    }
                )
                .await
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
        assert_eq!(server.await.unwrap().len(), 1);
    }
    #[tokio::test]
    async fn failed_candidate_diff_can_be_read_in_pages_without_losing_diagnostics() {
        let id = "c6e855edbdde4535a32dfa02dfb26601";
        let (endpoint,server)=crate::test_http::server(vec![crate::test_http::Response::json(200,json!({"id":id,"status":"failed","diff":"preview only","log_tail":"error[E0733]: recursion in an async fn requires boxing"})),crate::test_http::Response::json(200,json!({"id":id,"complete_diff":true,"diff_excerpt":"line2\nline3\n","diff_total_lines":4,"diff_start_line":2,"diff_start_column":1,"next_line":4,"next_column":1}))]).await;
        let output = client(endpoint)
            .read_update_code(
                actor(OWNER_ID),
                ReadUpdateCode {
                    job_id: id.into(),
                    start_line: Some(2),
                    line_count: Some(2),
                    start_column: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(output["diff_excerpt"], "line2\nline3\n");
        assert_eq!(output["next_line"], 4);
        assert_eq!(output["diagnostics"].as_array().unwrap().len(), 1);
        assert_eq!(server.await.unwrap()[0].path, format!("/jobs/{id}"));
    }
}
