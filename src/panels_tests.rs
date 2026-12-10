use crate::{
    discord::{DiscordApi, SEND, VIEW},
    engine::tests::{MockApi, owner},
    panels::{self, PanelArgs},
    security::Actor,
    store::Store,
};
use serde_json::{Value, json};
use std::{sync::Arc, sync::atomic::Ordering};
fn actor() -> Actor {
    Actor {
        channel: 50,
        ..owner()
    }
}
fn args(value: Value) -> PanelArgs {
    serde_json::from_value(value).unwrap()
}
fn screenshot() -> Value {
    json!({"title":"Messagerie du Serveur","description":"Partagez vos pensées, vos remerciements ou vos secrets.","paragraphs":["*Cliquez sur un bouton ci-dessous pour rédiger votre lettre*"],"buttons":[{"action":"reply","label":"Lettre Anonyme","text":"Voici les instructions configurées par le propriétaire."}]})
}
fn gateway_message(components: Value) -> Value {
    json!({"id":"88","channel_id":"50","guild_id":"10","author":{"id":"99","username":"bot","discriminator":"0001","avatar":null,"bot":true},"content":"","timestamp":"2026-10-30T00:00:00Z","edited_timestamp":null,"tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"pinned":false,"type":0,"components":components,"flags":panels::FLAG})
}
#[tokio::test]
async fn screenshot_layout_has_a_real_container_heading_separator_and_gray_working_button() {
    let store = Store::open("sqlite::memory:").await.unwrap();
    let api = MockApi::default();
    let prepared = panels::prepare(
        &store,
        &api,
        actor(),
        args(json!({"panel":screenshot()})),
        &[],
    )
    .await
    .unwrap();
    prepared.validate(actor(), &api).await.unwrap();
    let body = prepared.operations[0].body.as_ref().unwrap();
    assert_eq!(body["flags"], 32768);
    assert!(body.get("embeds").is_none());
    assert!(body.get("content").is_none());
    let card = &body["components"][0];
    assert_eq!(card["type"], 17);
    assert!(card.get("accent_color").is_none());
    let blocks = &card["components"];
    assert_eq!(blocks[0]["content"], "## Messagerie du Serveur");
    assert_eq!(blocks[1]["type"], 10);
    assert_eq!(blocks[3]["type"], 14);
    assert_eq!(blocks[4]["components"][0]["style"], 2);
    assert_eq!(body["allowed_mentions"]["parse"], json!([]));
    let custom = blocks[4]["components"][0]["custom_id"].as_str().unwrap();
    let message = gateway_message(body["components"].clone());
    let parsed: poise::serenity_prelude::Message =
        serde_json::from_value(message).expect("SDK must decode the actual V2 Gateway message");
    let serialized = serde_json::to_value(parsed).unwrap();
    api.get_values.lock().await.insert(
        "/channels/50/messages/88".into(),
        gateway_message(body["components"].clone()),
    );
    let text = panels::resolve(
        &store,
        &api,
        Actor { user: 2, ..actor() },
        &serialized,
        custom,
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        "Voici les instructions configurées par le propriétaire."
    );
    assert!(api.writes.lock().await.is_empty());
    assert!(
        panels::reply(
            &store,
            Actor {
                user: 2,
                channel: 60,
                ..actor()
            },
            &serialized,
            custom,
            api.bot_id()
        )
        .await
        .is_err()
    );
    let mut forged = gateway_message(body["components"].clone());
    forged["author"]["id"] = json!("2");
    assert!(
        panels::reply(&store, actor(), &forged, custom, 99)
            .await
            .is_err()
    );
    forged = gateway_message(body["components"].clone());
    forged["components"] = json!([]);
    assert!(
        panels::reply(&store, actor(), &forged, custom, 99)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn modern_panels_are_owner_only_and_invalid_payloads_do_not_reserve_handlers() {
    let store = Store::open("sqlite::memory:").await.unwrap();
    let api = MockApi::default();
    assert!(
        panels::prepare(
            &store,
            &api,
            Actor { user: 2, ..actor() },
            args(json!({"panel":screenshot()})),
            &[]
        )
        .await
        .is_err()
    );
    for panel in [
        json!({"title":"x","color":16777216}),
        json!({"description":"x".repeat(4001)}),
        json!({"title":"x","buttons":[{"action":"link","label":"Bad","url":"javascript:alert(1)"}]}),
        json!({"title":"x","buttons":[{"action":"reply","label":"Bad","text":"😀".repeat(1000)}]}),
    ] {
        assert!(
            panels::prepare(&store, &api, actor(), args(json!({"panel":panel})), &[])
                .await
                .is_err()
        );
    }
    assert!(
        serde_json::from_value::<PanelArgs>(
            json!({"panel":{"title":"x","buttons":[{"action":"ban","label":"Ban","member":"2"}]}})
        )
        .is_err()
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM panel_replies")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(api.writes.lock().await.is_empty());
}
#[tokio::test]
async fn link_button_urls_are_limited_to_512_characters() {
    let store = Store::open("sqlite::memory:").await.unwrap();
    let api = MockApi::default();
    let base = "https://example.com/";
    for (len, accepted) in [(512, true), (513, false)] {
        let target = format!("{base}{}", "a".repeat(len - base.len()));
        assert_eq!(target.len(), len);
        let panel = json!({"title":"x","buttons":[{"action":"link","label":"Open","url":target}]});
        let result =
            panels::prepare(&store, &api, actor(), args(json!({"panel":panel})), &[]).await;
        assert_eq!(result.is_ok(), accepted, "{len}");
    }
}
#[tokio::test]
async fn editing_upgrades_legacy_messages_clears_incompatible_fields_and_rechecks_authorship() {
    let store = Store::open("sqlite::memory:").await.unwrap();
    let api = MockApi::default();
    let p = panels::prepare(
        &store,
        &api,
        actor(),
        args(json!({"message_id":"70","panel":{"title":"Updated"}})),
        &[],
    )
    .await
    .unwrap();
    let body = p.operations[0].body.as_ref().unwrap();
    assert_eq!(p.operations[0].method, "PATCH");
    assert!(body.get("content").unwrap().is_null());
    assert_eq!(body["embeds"], json!([]));
    assert_eq!(body["sticker_ids"], json!([]));
    assert!(body.get("poll").unwrap().is_null());
    api.get_values.lock().await.insert(
        "/channels/50/messages/70".into(),
        json!({"id":"70","author":{"id":"2"}}),
    );
    assert!(p.validate(actor(), &api).await.is_err());
    assert!(
        panels::prepare(
            &store,
            &api,
            actor(),
            args(json!({"message_id":"71","panel":{"title":"Bad"}})),
            &[]
        )
        .await
        .is_err()
    );
    api.permissions.store(VIEW | SEND, Ordering::Relaxed);
    panels::prepare(
        &store,
        &api,
        actor(),
        args(json!({"panel":{"title":"No Embed Links needed"}})),
        &[],
    )
    .await
    .unwrap();
    api.permissions.store(VIEW, Ordering::Relaxed);
    assert!(
        panels::prepare(
            &store,
            &api,
            actor(),
            args(json!({"panel":{"title":"Forbidden"}})),
            &[]
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn buttons_survive_service_restart_and_secrets_never_become_button_responses() {
    let path = std::env::temp_dir().join(format!("botai-panels-{}.db", uuid::Uuid::new_v4()));
    let url = format!("sqlite://{}", path.display());
    let api = MockApi::default();
    let store = Store::open(&url).await.unwrap();
    let p=panels::prepare(&store,&api,actor(),args(json!({"panel":{"title":"Help","buttons":[{"action":"reply","label":"Help","text":"never share my-private-key"}]}})),&["my-private-key".into()]).await.unwrap();
    let body = p.operations[0].body.as_ref().unwrap();
    let id = body["components"][0]["components"][2]["components"][0]["custom_id"]
        .as_str()
        .unwrap();
    let message = gateway_message(body["components"].clone());
    store.pool.close().await;
    let store = Store::open(&url).await.unwrap();
    assert_eq!(
        panels::reply(&store, actor(), &message, id, 99)
            .await
            .unwrap(),
        "never share [REDACTED]"
    );
    store.pool.close().await;
    crate::store::remove_test_db(&path);
}
#[tokio::test]
async fn native_ticket_panels_and_opening_messages_default_to_v2_with_working_controls() {
    let store = Store::open("sqlite::memory:").await.unwrap();
    let api = Arc::new(MockApi::default());
    let tickets = crate::tickets::TicketService::new(store, api.clone());
    let args=serde_json::from_value(json!({"channel":"50","category":"60","title":"Support","description":"Choisissez votre sujet.","style":"buttons","topics":["Support"]})).unwrap();
    let receipt = tickets.panel(actor(), args).await.unwrap();
    let button = {
        let writes = api.writes.lock().await;
        let body = writes[0].2.as_ref().unwrap();
        assert_eq!(body["flags"], 32768);
        assert!(body.get("embeds").is_none());
        body["components"][0]["components"][3]["components"][0]["custom_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(button.contains(receipt["panel_id"].as_str().unwrap()));
    tickets
        .interact(Actor { user: 2, ..actor() }, 88, &button, &[])
        .await
        .unwrap();
    let writes = api.writes.lock().await;
    assert_eq!(writes.len(), 3);
    let welcome = writes[2].2.as_ref().unwrap();
    assert_eq!(welcome["flags"], 32768);
    let controls = welcome["components"][0]["components"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert!(
        controls["components"][0]["custom_id"]
            .as_str()
            .unwrap()
            .contains(":claim:")
    );
    assert!(
        controls["components"][1]["custom_id"]
            .as_str()
            .unwrap()
            .contains(":close:")
    );
}

#[tokio::test]
async fn editing_ticket_card_preserves_registered_controls() {
    let store = Store::open("sqlite::memory:").await.unwrap();
    let api = MockApi::default();
    let controls = json!([{"type":1,"components":[{"type":2,"style":1,"label":"Support","custom_id":"botai:ticket:open:abc:0"}]}]);
    api.get_values.lock().await.insert(
        "/channels/50/messages/70".into(),
        json!({"id":"70","author":{"id":"99"},"components":controls}),
    );
    let prepared = panels::prepare(
        &store,
        &api,
        actor(),
        args(json!({"message_id":"70","panel":{"title":"Nouveau Support"}})),
        &[],
    )
    .await
    .unwrap();
    let card = &prepared.operations[0].body.as_ref().unwrap()["components"][0];
    assert_eq!(card["components"][2], controls[0]);
    assert!(
        panels::prepare(
            &store,
            &api,
            actor(),
            args(json!({"message_id":"70","panel":{"title":"Bad","buttons":[]}})),
            &[]
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn full_sdk_component_interaction_decodes_a_nested_v2_button() {
    let store = Store::open("sqlite::memory:").await.unwrap();
    let api = MockApi::default();
    let p = panels::prepare(
        &store,
        &api,
        actor(),
        args(json!({"panel":screenshot()})),
        &[],
    )
    .await
    .unwrap();
    let body = p.operations[0].body.as_ref().unwrap();
    let custom = body["components"][0]["components"][4]["components"][0]["custom_id"]
        .as_str()
        .unwrap();
    let event = json!({"id":"123","application_id":"99","type":3,"guild_id":"10","channel_id":"50","data":{"custom_id":custom,"component_type":2},"user":{"id":"2","username":"user"},"member":{"user":{"id":"2","username":"user"},"roles":[],"deaf":false,"mute":false,"flags":0,"joined_at":"2026-10-30T00:00:00Z"},"token":"test-only-interaction-token","version":1,"message":gateway_message(body["components"].clone()),"locale":"fr","guild_locale":"fr","entitlements":[],"attachment_size_limit":10485760});
    let interaction: poise::serenity_prelude::ComponentInteraction =
        serde_json::from_value(event).unwrap();
    assert_eq!(interaction.data.custom_id, custom);
    api.get_values.lock().await.insert(
        "/channels/50/messages/88".into(),
        gateway_message(body["components"].clone()),
    );
    let response = panels::resolve(
        &store,
        &api,
        Actor {
            user: interaction.user.id.get(),
            channel: interaction.channel_id.get(),
            guild: interaction.guild_id.map(|g| g.get()),
        },
        &serde_json::to_value(&interaction.message).unwrap(),
        custom,
    )
    .await
    .unwrap();
    assert!(response.contains("instructions configurées"));
}

#[tokio::test]
async fn durable_jobs_can_send_modern_panels_using_returned_channel_ids() {
    let store = Store::open("sqlite::memory:").await.unwrap();
    let api = Arc::new(MockApi::default());
    let jobs = crate::jobs::JobService::new(store.clone(), api.clone(), vec![]);
    let args=serde_json::from_value(json!({"operation":"submit","name":"modern support","steps":[{"key":"channel","tool":"server_actions","action":{"action":"create_channel","kind":"text","name":"messagerie"}},{"key":"panel","tool":"message_panel","action":{"channel":"{{steps.channel.id}}","panel":{"title":"Messagerie du Serveur","description":"Partagez vos pensées."}}}]})).unwrap();
    let r = jobs.command(actor(), args).await.unwrap();
    jobs.tick().await.unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM management_jobs WHERE id=?")
        .bind(r["job_id"].as_str().unwrap())
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(status, "succeeded");
    let writes = api.writes.lock().await;
    assert_eq!(writes[1].1, "/channels/88/messages");
    assert_eq!(writes[1].2.as_ref().unwrap()["flags"], 32768);
}

#[test]
fn modern_layout_converts_a_valid_embed_with_every_field_author_and_url() {
    let fields: Vec<Value> = (1..=25)
        .map(|i| json!({"name":format!("Règle {i}"),"value":format!("Détail {i}")}))
        .collect();
    let embed: crate::embeds::Embed = serde_json::from_value(json!({"title":"Bienvenue","author":{"name":"Support"},"url":"https://example.com/regles","fields":fields})).unwrap();
    crate::embeds::validate(std::slice::from_ref(&embed)).unwrap();
    let body = panels::from_embed(&embed, vec![], false).unwrap();
    let text = body.to_string();
    for i in 1..=25 {
        assert!(
            text.contains(&format!("### Règle {i}\\nDétail {i}")),
            "{text}"
        );
    }
    assert!(text.contains("**Support**") && text.contains("https://example.com/regles"));
}
