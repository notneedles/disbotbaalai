use super::*;
use crate::engine::tests::{MockApi, MockModel, owner, tool};
use std::sync::{Arc, atomic::Ordering};

const LINK: &str = "https://discord.com/channels/10/50/70";
fn source() -> Value {
    json!({"id":"70","channel_id":"50","author":{"id":"2"},"embeds":[{"type":"rich","title":"Links","description":"<:site:100> **Website** : https://baal.li/\n<:telegram:101> **Telegram** : https://t.me/baalosint\n<:discord:102> **Discord** : https://discord.gg/example","color":5793266,"content_scan_version":4,"timestamp":"2026-10-29T10:00:00Z","footer":{"text":"Footer","icon_url":"https://example.com/icon.png","proxy_icon_url":"https://proxy.example/icon.png"},"thumbnail":{"url":"https://example.com/logo.png","height":128,"width":128,"proxy_url":"https://proxy.example/logo.png"},"fields":[{"name":"Status","value":"Open","inline":true}]}]})
}
fn request() -> CopyEmbed {
    serde_json::from_value(json!({"source_message_link":LINK,"append_links":[{"label":"Telegram Bot","url":"https://t.me/zem4bot"}]})).unwrap()
}
async fn api() -> Arc<MockApi> {
    let api = Arc::new(MockApi::default());
    api.get_values
        .lock()
        .await
        .insert("/channels/50/messages/70".into(), source());
    api
}
fn actor() -> Actor {
    Actor {
        channel: 50,
        ..owner()
    }
}

#[test]
fn message_links_separate_ids_and_reject_other_sites_or_serverless_urls() {
    let link = MessageLink::parse(LINK).unwrap();
    assert_eq!(
        (link.guild_id, link.channel_id, link.message_id),
        (10, 50, 70)
    );
    for url in [
        "https://discord.com.evil.test/channels/10/50/70",
        "http://discord.com/channels/10/50/70",
        "https://discord.com/channels/@me/50/70",
        "https://user:pass@discord.com/channels/10/50/70",
        "https://discord.com/channels/10/50",
        "https://discord.com/channels/10/50/70/80",
    ] {
        assert!(MessageLink::parse(url).is_err(), "{url}");
    }
    let refs = references(&format!(
        "copie [ce message]({LINK}) puis {LINK}\nQuoted earlier bot reply: https://discord.com/channels/99/1/2"
    ));
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0]["channel_id"], "50");
    assert_eq!(refs[0]["message_id"], "70");
}

#[tokio::test]
async fn copy_preserves_writable_embed_fields_and_appends_matching_link_style() {
    let api = api().await;
    let prepared = prepare(actor(), api.as_ref(), request(), &[])
        .await
        .unwrap();
    assert_eq!(prepared.operations.len(), 1);
    let operation = &prepared.operations[0];
    assert_eq!(operation.method, "POST");
    assert_eq!(operation.path, "/channels/50/messages");
    let body = operation.body.as_ref().unwrap();
    let embed = &body["embeds"][0];
    let original = source();
    let original = &original["embeds"][0];
    for key in ["title", "color", "timestamp", "fields"] {
        assert_eq!(embed[key], original[key]);
    }
    assert_eq!(
        embed["description"],
        format!(
            "{}\n<:telegram:101> **Telegram Bot** : https://t.me/zem4bot",
            original["description"].as_str().unwrap()
        )
    );
    assert_eq!(
        embed["thumbnail"],
        json!({"url":"https://example.com/logo.png"})
    );
    assert_eq!(
        embed["footer"],
        json!({"text":"Footer","icon_url":"https://example.com/icon.png"})
    );
    assert!(embed.get("content_scan_version").is_none());
    assert!(body.get("content").is_none());
    assert_eq!(body["allowed_mentions"]["parse"], json!([]));
    assert!(api.writes.lock().await.is_empty());
    prepared.validate(actor(), api.as_ref()).await.unwrap();
    crate::tools::execute_operations(&prepared, api.as_ref())
        .await
        .unwrap();
    assert_eq!(api.writes.lock().await.len(), 1);
}

#[tokio::test]
async fn foreign_ids_public_requests_and_permission_failures_never_copy() {
    let api = api().await;
    assert!(
        prepare(Actor { user: 2, ..actor() }, api.as_ref(), request(), &[])
            .await
            .is_err()
    );
    assert_eq!(api.reads.load(Ordering::Relaxed), 0);
    let mut args = request();
    args.source_message_link = "https://discord.com/channels/11/50/70".into();
    assert!(prepare(actor(), api.as_ref(), args, &[]).await.is_err());
    assert_eq!(api.reads.load(Ordering::Relaxed), 0);
    let mut args = request();
    args.channel = Some("70".into());
    assert!(prepare(actor(), api.as_ref(), args, &[]).await.is_err());
    api.permissions.store(VIEW | HISTORY, Ordering::Relaxed);
    assert!(
        prepare(actor(), api.as_ref(), request(), &[])
            .await
            .is_err()
    );
    assert!(api.writes.lock().await.is_empty());
}

#[tokio::test]
async fn limits_and_source_identity_are_checked_without_silent_truncation() {
    let api = api().await;
    let mut bad = source();
    bad["channel_id"] = json!("999");
    api.get_values
        .lock()
        .await
        .insert("/channels/50/messages/70".into(), bad);
    assert!(
        prepare(actor(), api.as_ref(), request(), &[])
            .await
            .is_err()
    );
    let mut bad = source();
    bad["embeds"][0]["description"] = json!("x".repeat(4090));
    api.get_values
        .lock()
        .await
        .insert("/channels/50/messages/70".into(), bad);
    assert!(
        prepare(actor(), api.as_ref(), request(), &[])
            .await
            .is_err()
    );
    assert!(api.writes.lock().await.is_empty());
}

#[tokio::test]
async fn source_and_destination_permissions_are_rechecked_before_posting() {
    let api = api().await;
    let prepared = prepare(actor(), api.as_ref(), request(), &[])
        .await
        .unwrap();
    for permissions in [VIEW | HISTORY, VIEW | SEND | EMBED_LINKS] {
        api.permissions.store(permissions, Ordering::Relaxed);
        assert!(prepared.validate(actor(), api.as_ref()).await.is_err());
    }
    assert!(api.writes.lock().await.is_empty());
}

#[tokio::test]
async fn an_uncertain_copy_failure_is_never_replayed_by_the_model() {
    let api = api().await;
    api.fail_at.store(1, Ordering::Relaxed);
    let model = Arc::new(MockModel::scripted(vec![
        tool("copy_embed", json!({"source_message_link":LINK})),
        tool("copy_embed", json!({"source_message_link":LINK})),
    ]));
    let engine = crate::engine::Engine::new(
        crate::store::Store::open("sqlite::memory:").await.unwrap(),
        api.clone(),
        model.clone(),
        vec![],
    );
    let reply = engine.chat(actor(), "copy this embed").await.unwrap();
    assert!(reply.text.contains("Stopped"));
    assert_eq!(api.writes.lock().await.len(), 1);
    assert_eq!(model.requests.lock().await.len(), 1);
}

#[tokio::test]
async fn message_inspection_accepts_the_complete_link_without_using_message_id_as_channel() {
    let api = api().await;
    let action =
        serde_json::from_value(json!({"action":"inspect","resource":"messages","target":LINK}))
            .unwrap();
    let prepared = crate::tools::prepare(actor(), api.as_ref(), action)
        .await
        .unwrap();
    assert_eq!(prepared.read_result.as_ref().unwrap()["id"], "70");
    assert!(
        api.get_paths
            .lock()
            .await
            .iter()
            .any(|path| path == "/channels/50/messages/70")
    );
    assert!(api.writes.lock().await.is_empty());
}

#[tokio::test]
async fn owner_tool_dispatch_copies_once_and_public_cannot_invoke_it() {
    let api = api().await;
    let model = Arc::new(MockModel::scripted(vec![
        tool(
            "copy_embed",
            json!({"source_message_link":LINK,"append_links":[{"label":"Telegram Bot","url":"https://t.me/zem4bot"}]}),
        ),
        json!({"role":"assistant","content":"Embed copied."}),
    ]));
    let engine = crate::engine::Engine::new(
        crate::store::Store::open("sqlite::memory:").await.unwrap(),
        api.clone(),
        model.clone(),
        vec![],
    );
    let reply = engine
        .chat(
            actor(),
            &format!("Copy the embed from {LINK} and add Telegram Bot https://t.me/zem4bot"),
        )
        .await
        .unwrap();
    assert!(reply.text.contains("copied"));
    assert_eq!(api.writes.lock().await.len(), 1);
    assert!(model.requests.lock().await[0].0.iter().any(|m| {
        m["content"]
            .as_str()
            .is_some_and(|s| s.contains("message_id is the message"))
    }));
    let model = Arc::new(MockModel::scripted(vec![tool(
        "copy_embed",
        json!({"source_message_link":LINK}),
    )]));
    let engine = crate::engine::Engine::new(
        crate::store::Store::open("sqlite::memory:").await.unwrap(),
        api.clone(),
        model,
        vec![],
    );
    assert!(
        engine
            .chat(Actor { user: 2, ..actor() }, "copy it")
            .await
            .is_err()
    );
    assert_eq!(api.writes.lock().await.len(), 1);
}

#[tokio::test]
#[ignore = "Uses real Claude with mocked Discord; never sends a real message."]
async fn live_model_copies_the_exact_french_link_request_without_channel_confusion() {
    dotenvy::dotenv().ok();
    let key = std::env::var("ANTHROPIC_API_KEY").expect("ANTHROPIC_API_KEY");
    let guild = "1550962852637057114";
    let channel = "1550964249113919652";
    let message = "1564196961995722813";
    let destination = "1552642533966749703";
    let api = Arc::new(MockApi::default());
    let mut values = api.get_values.lock().await;
    values.insert(
        format!("/guilds/{guild}"),
        json!({"id":guild,"name":"Test","owner_id":"1"}),
    );
    values.insert(format!("/guilds/{guild}/roles"),json!([{"id":guild,"name":"@everyone","permissions":"0"},{"id":"20","name":"bot","permissions":"8"}]));
    values.insert(
        format!("/guilds/{guild}/members/99"),
        json!({"user":{"id":"99"},"roles":["20"]}),
    );
    values.insert(format!("/guilds/{guild}/channels"),json!([{"id":channel,"guild_id":guild,"name":"🔗・liens","type":0,"permission_overwrites":[]},{"id":destination,"guild_id":guild,"name":"jarvis","type":0,"permission_overwrites":[]}]));
    let mut original = source();
    original["id"] = json!(message);
    original["channel_id"] = json!(channel);
    values.insert(
        format!("/channels/{channel}/messages/{message}"),
        original.clone(),
    );
    drop(values);
    let engine = crate::engine::Engine::new(
        crate::store::Store::open("sqlite::memory:").await.unwrap(),
        api.clone(),
        Arc::new(crate::ai::Anthropic::new(key.clone()).unwrap()),
        vec![key],
    );
    let actor = Actor {
        guild: Some(guild.parse().unwrap()),
        channel: destination.parse().unwrap(),
        ..owner()
    };
    let reply=engine.chat(actor,"renvois un embed copier de celui la https://discord.com/channels/1550962852637057114/1550964249113919652/1564196961995722813\n\ntout pareil juste rajoute une ligne Telegram Bot et met https://t.me/zem4bot").await.unwrap();
    assert!(!reply.text.contains("Stopped:"), "{}", reply.text);
    let writes = api.writes.lock().await;
    assert_eq!(writes.len(), 1, "{}", reply.text);
    assert_eq!(writes[0].1, format!("/channels/{destination}/messages"));
    let embed = &writes[0].2.as_ref().unwrap()["embeds"][0];
    assert_eq!(embed["title"], original["embeds"][0]["title"]);
    assert_eq!(embed["color"], original["embeds"][0]["color"]);
    let description = embed["description"].as_str().unwrap();
    assert!(description.starts_with(original["embeds"][0]["description"].as_str().unwrap()));
    assert!(description.contains("Telegram Bot") && description.contains("https://t.me/zem4bot"));
}
