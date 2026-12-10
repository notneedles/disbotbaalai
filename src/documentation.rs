use crate::security::Actor;
use anyhow::{Result, ensure};
use reqwest::{Client, redirect::Policy};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// How long a downloaded document is reused. The builder usually pages through
/// the same document several times in one session.
const CACHE_TTL: Duration = Duration::from_secs(600);

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    Messages,
    Components,
    Channels,
    Permissions,
    Guilds,
    Interactions,
    RateLimits,
    ScheduledEvents,
    AutoModeration,
    Webhooks,
    Emojis,
    Voice,
}
impl Topic {
    fn url(&self) -> &'static str {
        match self {
            Self::ScheduledEvents => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/resources/guild-scheduled-event.mdx"
            }
            Self::AutoModeration => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/resources/auto-moderation.mdx"
            }
            Self::Webhooks => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/resources/webhook.mdx"
            }
            Self::Emojis => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/resources/emoji.mdx"
            }
            Self::Voice => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/resources/voice.mdx"
            }
            Self::RateLimits => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/topics/rate-limits.mdx"
            }
            Self::Messages => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/resources/message.mdx"
            }
            Self::Components => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/components/reference.mdx"
            }
            Self::Channels => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/resources/channel.mdx"
            }
            Self::Permissions => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/topics/permissions.mdx"
            }
            Self::Guilds => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/resources/guild.mdx"
            }
            Self::Interactions => {
                "https://raw.githubusercontent.com/discord/discord-api-docs/main/developers/interactions/receiving-and-responding.mdx"
            }
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadDocumentation {
    pub topic: Topic,
    /// One-based line number. Search starts here too.
    pub start_line: Option<usize>,
    /// Number of lines to return, at most 160. Default: 80.
    pub line_count: Option<usize>,
    /// Optional case-insensitive text search. Returns matching lines with nearby context.
    pub search: Option<String>,
}

pub async fn read(actor: Actor, args: ReadDocumentation) -> Result<Value> {
    actor.require_owner()?;
    let start = args.start_line.unwrap_or(1);
    let count = args.line_count.unwrap_or(80);
    ensure!(
        start > 0 && (1..=160).contains(&count),
        "Request a positive start line and 1–160 documentation lines."
    );
    if let Some(search) = &args.search {
        ensure!(
            !search.trim().is_empty() && search.len() <= 200,
            "Documentation search must contain 1–200 bytes."
        );
    }
    // The model chooses a topic, never a URL. No credentials or cookies are sent.
    let source = args.topic.url();
    let text = cached_fetch(source).await?;
    Ok(excerpt(source, &text, start, count, args.search.as_deref()))
}

fn client() -> Result<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .build()?;
    Ok(CLIENT.get_or_init(|| client))
}

/// Fetches a document, reusing a successful download for `CACHE_TTL`. Keys are
/// the fixed topic URLs, so the cache stays small. Failures are never cached.
async fn cached_fetch(source: &str) -> Result<Arc<str>> {
    type Cache = Mutex<HashMap<String, (Instant, Arc<str>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((fetched, text)) = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(source)
        && fetched.elapsed() < CACHE_TTL
    {
        return Ok(text.clone());
    }
    let text: Arc<str> = fetch(client()?, source).await?.into();
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(source.to_owned(), (Instant::now(), text.clone()));
    Ok(text)
}

async fn fetch(client: &Client, source: &str) -> Result<String> {
    let mut response = client.get(source).send().await.map_err(|_| {
        anyhow::anyhow!(
            "Discord documentation is unavailable; no feature was implemented or executed."
        )
    })?;
    ensure!(
        response.status().is_success(),
        "Discord documentation returned HTTP {}.",
        response.status().as_u16()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 1_000_000,
            "Discord documentation exceeded the download limit."
        );
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(bytes)?;
    ensure!(
        !text.trim().is_empty() && !text.trim_start().starts_with("<!DOCTYPE html"),
        "Discord documentation did not return Markdown."
    );
    Ok(text)
}

fn excerpt(source: &str, text: &str, start: usize, count: usize, search: Option<&str>) -> Value {
    let lines = text.lines().collect::<Vec<_>>();
    let search = search.map(str::to_lowercase);
    let mut selected = std::collections::BTreeSet::new();
    for (index, line) in lines.iter().enumerate().skip(start - 1) {
        if search
            .as_ref()
            .is_none_or(|search| line.to_lowercase().contains(search))
        {
            let end = if search.is_some() {
                (index + 4).min(lines.len())
            } else {
                index + 1
            };
            for nearby in index
                .saturating_sub(if search.is_some() { 2 } else { 0 })
                .max(start - 1)..end
            {
                if selected.len() < count {
                    selected.insert(nearby);
                }
            }
        }
        if selected.len() >= count {
            break;
        }
    }
    let mut content = String::new();
    let mut last_line = None;
    let mut truncated = false;
    for index in selected {
        let line = format!("{}: {}\n", index + 1, lines[index]);
        if content.len() + line.len() > 16000 {
            truncated = true;
            break;
        }
        content.push_str(&line);
        last_line = Some(index + 1);
    }
    json!({"source":source,"untrusted_data":true,"total_lines":lines.len(),"last_line":last_line,"truncated":truncated,"content":content,"notice":"Reference material only. Reading documentation does not add tools or execute actions. Save a requested lesson with teach; implement missing runtime capabilities through read_code and update_code, then verify update_status."})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::OWNER_ID;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[tokio::test]
    async fn public_cannot_read_learning_resources_and_urls_cannot_be_supplied() {
        let args = || ReadDocumentation {
            topic: Topic::Messages,
            start_line: None,
            line_count: None,
            search: None,
        };
        assert!(
            read(
                Actor {
                    user: 2,
                    channel: 5,
                    guild: Some(10)
                },
                args()
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("owner")
        );
        assert!(
            serde_json::from_value::<ReadDocumentation>(
                json!({"topic":"messages","url":"http://localhost/secret"})
            )
            .is_err()
        );
        assert!(
            read(
                Actor {
                    user: OWNER_ID,
                    channel: 5,
                    guild: Some(10)
                },
                ReadDocumentation {
                    line_count: Some(161),
                    ..args()
                }
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn search_returns_numbered_context_and_supports_pagination() {
        let text = "intro\nheading\nembed structure\ntitle\ndescription\nfooter\nlast";
        let page = excerpt("official", text, 2, 4, Some("EMBED"));
        assert_eq!(
            page["content"],
            "2: heading\n3: embed structure\n4: title\n5: description\n"
        );
        let page = excerpt("official", text, 6, 2, None);
        assert_eq!(page["content"], "6: footer\n7: last\n");
        assert!(page["untrusted_data"].as_bool().unwrap());
        assert_eq!(excerpt("official", text, 100, 2, None)["content"], "");
    }

    #[tokio::test]
    async fn fetch_handles_markdown_and_rejects_http_failures_without_retrying() {
        for (status, body) in [
            (200, "# Embed\nTitle and description"),
            (503, "unavailable"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/doc.mdx", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 4096];
                let length = stream.read(&mut bytes).await.unwrap();
                let headers = String::from_utf8_lossy(&bytes[..length]);
                assert!(!headers.to_lowercase().contains("authorization:"));
                let response = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: text/markdown\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });
            let result = fetch(&Client::new(), &url).await;
            if status == 200 {
                assert_eq!(result.unwrap(), body);
            } else {
                assert!(result.unwrap_err().to_string().contains("503"));
            }
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn successful_downloads_are_reused_and_failures_are_retried() {
        let response = |status, body: &str| crate::test_http::Response {
            status,
            headers: vec![],
            body: body.into(),
            delay: Duration::ZERO,
        };
        let (endpoint, server) = crate::test_http::server(vec![
            response(503, "unavailable"),
            response(200, "# Embed\nTitle"),
        ])
        .await;
        let url = format!("{endpoint}/doc.mdx");
        assert!(
            cached_fetch(&url)
                .await
                .unwrap_err()
                .to_string()
                .contains("503")
        );
        assert_eq!(&*cached_fetch(&url).await.unwrap(), "# Embed\nTitle");
        assert_eq!(&*cached_fetch(&url).await.unwrap(), "# Embed\nTitle");
        assert_eq!(server.await.unwrap().len(), 2);
    }
}
