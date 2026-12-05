use super::*;
use crate::engine::tests::{MockApi, MockModel, owner, tool};
use std::sync::atomic::Ordering;

fn args(value: Value) -> ConfigureWelcome {
    serde_json::from_value(value).unwrap()
}
fn member(count: Option<u64>) -> MemberJoin {
    MemberJoin {
        guild: 10,
        user: 2,
        username: "new_member".into(),
        avatar: "https://cdn.discordapp.com/embed/avatars/0.png".into(),
        joined_at: "2026-10-30T02:15:00+00:00".into(),
        cached_count: count,
    }
}
async fn setup() -> (WelcomeService, Arc<MockApi>) {
    let api = Arc::new(MockApi::default());
    let service = WelcomeService::new(Store::open("sqlite::memory:").await.unwrap(), api.clone());
    service
        .configure(owner(), args(json!({"channel":"50"})))
        .await
        .unwrap();
    (service, api)
}

#[tokio::test]
async fn cached_total_is_used_once_without_increment_or_http_count_request() {
    let (service, api) = setup().await;
    service.member_join(member(Some(252))).await.unwrap();
    let writes = api.writes.lock().await;
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].1, "/channels/50/messages");
    let body = writes[0].2.as_ref().unwrap();
    let description = body["embeds"][0]["description"].as_str().unwrap();
    assert!(description.contains("maintenant **252** membres"));
    assert!(!description.contains("253"));
    assert!(description.contains("new\\_member"));
    assert_eq!(body["allowed_mentions"]["parse"], json!([]));
    assert_eq!(body["allowed_mentions"]["users"], json!(["2"]));
    assert!(
        api.get_paths
            .lock()
            .await
            .iter()
            .all(|path| !path.contains("with_counts"))
    );
}

#[tokio::test]
async fn missing_cache_uses_count_aware_fallback_and_labels_approximation() {
    let (service, api) = setup().await;
    api.get_values.lock().await.insert(
        "/guilds/10?with_counts=true".into(),
        json!({"id":"10","approximate_member_count":252}),
    );
    service.member_join(member(None)).await.unwrap();
    let writes = api.writes.lock().await;
    let description = writes[0].2.as_ref().unwrap()["embeds"][0]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("environ **252**"));
    assert!(!description.contains("252e"));
    assert!(
        api.get_paths
            .lock()
            .await
            .iter()
            .any(|path| path == "/guilds/10?with_counts=true")
    );
}

#[tokio::test]
async fn missing_zero_or_failed_counts_never_render_zero_or_prevent_a_welcome() {
    for value in [
        json!({"id":"10"}),
        json!({"id":"10","approximate_member_count":0}),
        json!({"id":"77","approximate_member_count":999}),
    ] {
        let (service, api) = setup().await;
        api.get_values
            .lock()
            .await
            .insert("/guilds/10?with_counts=true".into(), value);
        service.member_join(member(Some(0))).await.unwrap();
        let writes = api.writes.lock().await;
        let description = writes[0].2.as_ref().unwrap()["embeds"][0]["description"]
            .as_str()
            .unwrap();
        assert!(!description.contains("0e"));
        assert!(!description.contains("membre !"));
        assert!(description.contains("vient de nous rejoindre !"));
    }
    let (service, api) = setup().await; // No mock route: simulate a failed count lookup.
    service.member_join(member(None)).await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 1);
}

#[tokio::test]
async fn deliveries_survive_restart_and_uncertain_writes_are_never_replayed() {
    let (service, api) = setup().await;
    api.fail_at.store(1, Ordering::Relaxed);
    assert!(service.member_join(member(Some(252))).await.is_err());
    let restarted = WelcomeService::new(service.store.clone(), api.clone());
    restarted.member_join(member(Some(252))).await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 1);
    let status: String = sqlx::query_scalar("SELECT status FROM welcome_deliveries")
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
    assert_eq!(status, "failed_or_unknown");
    let mut rejoin = member(Some(253));
    rejoin.joined_at = "2026-10-31T02:15:00+00:00".into();
    restarted.member_join(rejoin).await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 2);
}

#[tokio::test]
async fn configuration_is_owner_only_scoped_persistent_and_does_not_post() {
    let (service, api) = setup().await;
    assert!(
        service
            .configure(Actor { user: 2, ..owner() }, args(json!({"channel":"50"})))
            .await
            .is_err()
    );
    assert!(
        service
            .configure(owner(), args(json!({"channel":"999"})))
            .await
            .is_err()
    );
    assert!(
        service
            .configure(owner(), args(json!({"description":"{unsupported}"})))
            .await
            .is_err()
    );
    assert!(
        service
            .configure(owner(), args(json!({"title":"x".repeat(257)})))
            .await
            .is_err()
    );
    assert!(api.writes.lock().await.is_empty());
    let restarted = WelcomeService::new(service.store.clone(), api.clone());
    assert_eq!(
        restarted.configure(owner(), args(json!({}))).await.unwrap()["config"]["channel"],
        "50"
    );
    let reads = api.reads.load(Ordering::Relaxed);
    let mut other = member(Some(20));
    other.guild = 11;
    restarted.member_join(other).await.unwrap();
    assert_eq!(api.reads.load(Ordering::Relaxed), reads);
    assert!(api.writes.lock().await.is_empty());
    restarted
        .configure(owner(), args(json!({"enabled":false})))
        .await
        .unwrap();
    restarted.member_join(member(Some(252))).await.unwrap();
    assert!(api.writes.lock().await.is_empty());
}

#[tokio::test]
async fn permissions_are_checked_again_before_automatic_delivery() {
    let (service, api) = setup().await;
    api.permissions.store(VIEW | SEND, Ordering::Relaxed);
    assert!(service.member_join(member(Some(252))).await.is_err());
    assert!(api.writes.lock().await.is_empty());
}

#[tokio::test]
async fn welcome_configuration_and_delivery_diagnostics_redact_credentials() {
    let api = Arc::new(MockApi::default());
    let service = WelcomeService::new(Store::open("sqlite::memory:").await.unwrap(), api.clone())
        .with_secrets(vec!["actual-secret".into()]);
    let result = service
        .configure(
            owner(),
            args(json!({"channel":"50","title":"actual-secret"})),
        )
        .await
        .unwrap();
    assert!(!result.to_string().contains("actual-secret"));
    service.member_join(member(Some(252))).await.unwrap();
    assert!(
        !api.writes.lock().await[0]
            .2
            .as_ref()
            .unwrap()
            .to_string()
            .contains("actual-secret")
    );
}

#[test]
fn legacy_welcome_is_bound_to_its_verified_server_and_missing_counts_are_optional() {
    assert!(WelcomeConfig::legacy(11).is_none());
    let config = WelcomeConfig::legacy(LEGACY_GUILD).unwrap();
    assert_eq!(config.channel, LEGACY_CHANNEL.to_string());
    let mut join = member(Some(252));
    join.username = "name{count}**@everyone".into();
    let body = render(&config, &join, Count::Exact(252)).unwrap();
    assert_eq!(
        body["embeds"][0]["title"],
        "👋 Bienvenue sur Astral Searcher"
    );
    assert!(
        body["embeds"][0]["description"]
            .as_str()
            .unwrap()
            .contains("{count}\\*\\*@everyone")
    );
    assert_eq!(body["allowed_mentions"]["parse"], json!([]));
    assert!(
        body["embeds"][0]["description"]
            .as_str()
            .unwrap()
            .contains("1550964276016185466")
    );
}

#[tokio::test]
async fn gateway_member_count_and_delivery_future_are_owned_and_send() {
    let cache = serenity::Cache::default();
    let count = cached_member_count(&cache, serenity::GuildId::new(10));
    assert!(count.is_none());
    let (service, _) = setup().await;
    fn assert_send<T: Send>(_: T) {}
    assert_send(service.member_join(member(count)));
}

#[tokio::test]
async fn real_gateway_cache_counts_join_and_leave_once_and_preview_never_posts() {
    let cache = Arc::new(serenity::Cache::default());
    let mut guild = serenity::Guild::default();
    guild.id = serenity::GuildId::new(10);
    guild.owner_id = serenity::UserId::new(1);
    guild.member_count = 2320;
    guild.name = "Test".into();
    let mut create: serenity::GuildCreateEvent =
        serde_json::from_value(serde_json::to_value(guild).unwrap()).unwrap();
    cache.update(&mut create);
    assert_eq!(
        cached_member_count(&cache, serenity::GuildId::new(10)),
        Some(2320)
    );
    let mut person = serenity::Member::default();
    person.guild_id = serenity::GuildId::new(10);
    person.user.id = serenity::UserId::new(2);
    person.user.name = "new_member".into();
    let user = person.user.clone();
    let mut added: serenity::GuildMemberAddEvent =
        serde_json::from_value(serde_json::to_value(person).unwrap()).unwrap();
    cache.update(&mut added);
    assert_eq!(
        cached_member_count(&cache, serenity::GuildId::new(10)),
        Some(2321)
    );
    let (service, api) = setup().await;
    service.attach_cache(cache.clone());
    let shown = service.configure(owner(), args(json!({}))).await.unwrap();
    assert_eq!(shown["member_count"]["value"], 2321);
    assert_eq!(shown["member_count"]["source"], "gateway_cache");
    assert_eq!(shown["preview_sent"], false);
    assert!(api.writes.lock().await.is_empty());
    assert!(
        shown["preview"]["embeds"][0]["description"]
            .as_str()
            .unwrap()
            .contains("maintenant **2321** membres")
    );
    service.member_join(member(None)).await.unwrap();
    assert_eq!(api.writes.lock().await.len(), 1);
    assert!(
        api.get_paths
            .lock()
            .await
            .iter()
            .all(|path| !path.contains("with_counts"))
    );
    let mut removed: serenity::GuildMemberRemoveEvent =
        serde_json::from_value(json!({"guild_id":"10","user":user})).unwrap();
    cache.update(&mut removed);
    assert_eq!(
        cached_member_count(&cache, serenity::GuildId::new(10)),
        Some(2320)
    );
    assert_eq!(count_snapshot(&cache)["guilds"][0]["member_count"], 2320);
    assert_eq!(
        service.configure(owner(), args(json!({}))).await.unwrap()["member_count"]["value"],
        2320
    );
    assert_eq!(api.writes.lock().await.len(), 1);
}

#[tokio::test]
async fn inspection_preview_uses_rest_only_when_cache_is_unavailable() {
    let (service, api) = setup().await;
    api.get_values.lock().await.insert(
        "/guilds/10?with_counts=true".into(),
        json!({"id":"10","approximate_member_count":2320}),
    );
    let shown = service.configure(owner(), args(json!({}))).await.unwrap();
    assert_eq!(shown["member_count"]["value"], 2320);
    assert_eq!(shown["member_count"]["approximate"], true);
    assert!(
        shown["preview"]["embeds"][0]["description"]
            .as_str()
            .unwrap()
            .contains("environ **2320**")
    );
    assert!(api.writes.lock().await.is_empty());
}

#[tokio::test]
async fn natural_welcome_configuration_uses_the_native_tool_without_updater() {
    let api = Arc::new(MockApi::default());
    let model = Arc::new(MockModel::scripted(vec![
        tool(
            "welcome_configure",
            json!({"channel":"50","title":"Welcome","description":"**{username}** joined{member_count_sentence}"}),
        ),
        json!({"role":"assistant","content":"Welcome settings saved."}),
    ]));
    let engine = crate::engine::Engine::new(
        Store::open("sqlite::memory:").await.unwrap(),
        api.clone(),
        model,
        vec![],
    );
    let reply = engine
        .chat(owner(), "Configure a welcome embed for new members here")
        .await
        .unwrap();
    assert!(reply.text.contains("saved"));
    assert!(api.writes.lock().await.is_empty());
}

#[tokio::test]
#[ignore = "Uses real Claude with mocked Discord and a real Serenity cache. Never posts a Discord message."]
async fn live_model_checks_the_welcome_count_through_the_native_preview() {
    dotenvy::dotenv().ok();
    let key = std::env::var("ANTHROPIC_API_KEY").expect("ANTHROPIC_API_KEY");
    let (service, api) = setup().await;
    let cache = Arc::new(serenity::Cache::default());
    let mut guild = serenity::Guild::default();
    guild.id = serenity::GuildId::new(10);
    guild.owner_id = serenity::UserId::new(1);
    guild.member_count = 2320;
    guild.name = "Test".into();
    let mut event: serenity::GuildCreateEvent =
        serde_json::from_value(serde_json::to_value(guild).unwrap()).unwrap();
    cache.update(&mut event);
    let mut engine = crate::engine::Engine::new(
        service.store.clone(),
        api.clone(),
        Arc::new(crate::ai::Anthropic::new(key.clone()).unwrap()),
        vec![key],
    );
    engine.attach_gateway_cache(cache);
    engine.set_updater(Arc::new(crate::updater::UpdaterClient::fixture(
        "http://127.0.0.1:1".into(),
    )));
    let reply=engine.chat(owner(),"Le compteur des membres du message autojoin n'est pas bon. Vérifie le nombre actuel et montre-moi l'aperçu, sans modifier ton code ni publier de message.").await.unwrap();
    let compact = reply
        .text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',' && *c != '.')
        .collect::<String>();
    assert!(compact.contains("2320"), "{}", reply.text);
    assert!(!reply.text.contains("Stopped:"), "{}", reply.text);
    assert!(api.writes.lock().await.is_empty());
}
