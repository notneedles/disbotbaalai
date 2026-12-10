use super::*;
use crate::security::OWNER_ID;
mod review_fixes;
use crate::engine::tests::{MockApi, owner};
use std::sync::atomic::Ordering;

fn panel() -> TicketPanel {
    TicketPanel {
        channel: "50".into(),
        category: Some("60".into()),
        title: "Support".into(),
        description: "Clique sur le sujet de ta demande.".into(),
        style: PanelStyle::Select,
        classic_embed: true,
        topics: vec!["Support".into(), "Signalement".into()],
        support_roles: vec![],
        message_id: None,
        name_template: None,
        welcome_embed: None,
    }
}
async fn setup() -> (TicketService, Arc<MockApi>) {
    let api = Arc::new(MockApi::default());
    (
        TicketService::new(Store::open("sqlite::memory:").await.unwrap(), api.clone()),
        api,
    )
}
fn member() -> Actor {
    Actor {
        user: 2,
        channel: 50,
        guild: Some(10),
    }
}

#[tokio::test]
async fn welcome_description_is_persistent_preserves_rich_embed_and_does_not_repost_panel() {
    let (service, api) = setup().await;
    let created=service.panel(owner(),TicketPanel {
        welcome_embed:Some(serde_json::from_value(json!({"title":"{type_of_ticket}","description":"Old","color":123,"footer":{"text":"Support team"}})).unwrap()),
        ..panel()
    }).await.unwrap();
    let request:ConfigurePanel=serde_json::from_value(json!({"operation":"update","welcome_description":"Explique ton problème ici. L’équipe de support te répondra."})).unwrap();
    assert!(
        service
            .configure(
                member(),
                serde_json::from_value(json!({"operation":"list"})).unwrap()
            )
            .await
            .is_err()
    );
    let result = service.configure(owner(), request).await.unwrap();
    assert_eq!(result["welcome_embed"]["color"], 123);
    assert_eq!(result["welcome_embed"]["footer"]["text"], "Support team");
    assert_eq!(api.writes.lock().await.len(), 1);
    let store = service.store.clone();
    drop(service);
    let service = TicketService::new(store, api.clone());
    service
        .interact(
            member(),
            88,
            &format!(
                "botai:ticket:select:{}",
                created["panel_id"].as_str().unwrap()
            ),
            &["1".into()],
        )
        .await
        .unwrap();
    let writes = api.writes.lock().await;
    assert_eq!(writes.len(), 3);
    let welcome = writes[2].2.as_ref().unwrap();
    assert_eq!(welcome["embeds"][0]["title"], "Signalement");
    assert_eq!(
        welcome["embeds"][0]["description"],
        "Explique ton problème ici. L’équipe de support te répondra."
    );
    assert_eq!(welcome["embeds"][0]["color"], 123);
    assert!(
        welcome["components"][0]["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|button| button["custom_id"]
                .as_str()
                .is_some_and(|id| id.contains("close:")))
    );
    assert_eq!(welcome["allowed_mentions"]["parse"], json!([]));
}
#[tokio::test]
async fn ticket_welcome_escapes_markdown_in_username() {
    let (service, api) = setup().await;
    api.get_values.lock().await.insert(
        "/guilds/10/members/2".into(),
        json!({"user":{"id":"2","username":"__a_b__"},"roles":["30"]}),
    );
    let created = service
        .panel(
            owner(),
            TicketPanel {
                welcome_embed: Some(
                    serde_json::from_value(json!({"description":"Bienvenue {username}"})).unwrap(),
                ),
                ..panel()
            },
        )
        .await
        .unwrap();
    service
        .interact(
            member(),
            88,
            &format!(
                "botai:ticket:select:{}",
                created["panel_id"].as_str().unwrap()
            ),
            &["0".into()],
        )
        .await
        .unwrap();
    let writes = api.writes.lock().await;
    let welcome = writes[2].2.as_ref().unwrap();
    assert_eq!(
        welcome["embeds"][0]["description"],
        r"Bienvenue \_\_a\_b\_\_"
    );
}
#[tokio::test]
async fn stale_panels_are_reconciled_but_permission_errors_do_not_remove_valid_panels() {
    let (service, api) = setup().await;
    service.panel(owner(), panel()).await.unwrap();
    let stale = service
        .panel(
            owner(),
            TicketPanel {
                message_id: Some("70".into()),
                ..panel()
            },
        )
        .await
        .unwrap();
    let path = "/channels/50/messages/70";
    api.get_errors.lock().await.insert(
        path.into(),
        DiscordHttpError::new(
            403,
            reqwest::Method::GET,
            path,
            &json!({"code":50013,"message":"Missing Permissions"}),
            &[],
        ),
    );
    let list = || serde_json::from_value::<ConfigurePanel>(json!({"operation":"list"})).unwrap();
    let unavailable = service.configure(owner(), list()).await.unwrap();
    assert_eq!(
        unavailable["unavailable_panels"][0]["status"],
        "inaccessible"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM ticket_panels WHERE status='active'")
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
    api.get_errors.lock().await.insert(
        path.into(),
        DiscordHttpError::new(
            404,
            reqwest::Method::GET,
            path,
            &json!({"code":10008,"message":"Unknown Message"}),
            &[],
        ),
    );
    let output = service.configure(owner(), list()).await.unwrap();
    assert_eq!(output["panels"].as_array().unwrap().len(), 1);
    assert_eq!(
        output["unavailable_panels"][0]["panel_id"],
        stale["panel_id"]
    );
    assert_eq!(output["checked_against_discord"], true);
    assert_eq!(api.writes.lock().await.len(), 2);
    service
        .configure(
            owner(),
            serde_json::from_value(
                json!({"operation":"update","welcome_description":"New description"}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
}
#[tokio::test]
async fn ticket_listing_exposes_exact_welcome_message_and_closes_only_missing_channel_records() {
    let (service, api) = setup().await;
    let created = service.panel(owner(), panel()).await.unwrap();
    service
        .interact(
            member(),
            88,
            &format!(
                "botai:ticket:select:{}",
                created["panel_id"].as_str().unwrap()
            ),
            &["0".into()],
        )
        .await
        .unwrap();
    let list = || serde_json::from_value::<ManageTicket>(json!({"operation":"list"})).unwrap();
    let open = service.manage(owner(), list()).await.unwrap();
    assert_eq!(open[0]["message_id"], "88");
    assert_eq!(open[0]["status"], "open");
    api.channels
        .lock()
        .await
        .retain(|channel| channel["id"] != "88");
    api.get_errors.lock().await.insert(
        "/channels/88".into(),
        DiscordHttpError::new(
            404,
            Method::GET,
            "/channels/88",
            &json!({"code":10003,"message":"Unknown Channel"}),
            &[],
        ),
    );
    let closed = service.manage(owner(), list()).await.unwrap();
    assert_eq!(closed[0]["status"], "closed");
    assert_eq!(api.writes.lock().await.len(), 3);
}
#[test]
fn rendered_welcome_is_validated_before_ticket_channel_creation() {
    let mut config:Config=serde_json::from_value(json!({"category":60,"topics":["Support"],"roles":[],"welcome_embed":{"description":"{username}".repeat(150)}})).unwrap();
    assert!(ticket_welcome(&config, "Support", &"a".repeat(32), 2).is_err());
    config.welcome_embed = Some(
        serde_json::from_value(
            json!({"title":"{topic}","description":"Hello {username} ({user_id})"}),
        )
        .unwrap(),
    );
    let embed = ticket_welcome(&config, "Support", "member", 2).unwrap();
    assert_eq!(embed.description.as_deref(), Some("Hello member (2)"));
}

#[tokio::test]
async fn owner_changes_existing_panel_naming_without_reposting_and_config_survives_restart() {
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    let id = output["panel_id"].as_str().unwrap().to_owned();
    let configure = async |actor| {
        service
            .configure(
                actor,
                ConfigurePanel {
                    operation: ConfigureOperation::Update,
                    panel_id: Some(id.clone()),
                    channel: None,
                    name_template: Some("{type_of_ticket}-{username}".into()),
                    welcome_embed: None,
                    welcome_description: None,
                },
            )
            .await
    };
    assert!(configure(member()).await.is_err());
    assert!(
        configure(Actor {
            guild: Some(11),
            ..owner()
        })
        .await
        .is_err()
    );
    assert!(
        configure(owner()).await.unwrap()["future_tickets_only"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(api.writes.lock().await.len(), 1);
    let store = service.store.clone();
    drop(service);
    let restarted = TicketService::new(store, api.clone());
    let panels = restarted
        .configure(
            owner(),
            ConfigurePanel {
                operation: ConfigureOperation::List,
                panel_id: None,
                channel: None,
                name_template: None,
                welcome_embed: None,
                welcome_description: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        panels["panels"][0]["name_template"],
        "{type_of_ticket}-{username}"
    );
    let custom = format!("botai:ticket:select:{id}");
    restarted
        .interact(member(), 88, &custom, &["1".into()])
        .await
        .unwrap();
    let writes = api.writes.lock().await;
    assert_eq!(writes[1].2.as_ref().unwrap()["name"], "signalement-member");
    assert_eq!(writes[1].2.as_ref().unwrap()["parent_id"], "60");
}

#[tokio::test]
async fn ticket_configuration_requires_unambiguous_server_bound_panel_and_valid_template() {
    let (service, api) = setup().await;
    service.panel(owner(), panel()).await.unwrap();
    service
        .panel(
            owner(),
            TicketPanel {
                message_id: Some("70".into()),
                ..panel()
            },
        )
        .await
        .unwrap();
    let request = |template: &str| ConfigurePanel {
        operation: ConfigureOperation::Update,
        panel_id: None,
        channel: Some("50".into()),
        name_template: Some(template.into()),
        welcome_embed: None,
        welcome_description: None,
    };
    assert!(
        service
            .configure(owner(), request("{type_of_ticket}-{username}"))
            .await
            .is_err()
    );
    for template in ["{token}", "{username", "literal", "{username}\n", ""] {
        assert!(service.configure(owner(), request(template)).await.is_err());
    }
    assert_eq!(api.writes.lock().await.len(), 2);
}

#[test]
fn ticket_templates_handle_legacy_records_and_sanitize_dynamic_names() {
    let config: Config =
        serde_json::from_value(json!({"category":60,"topics":["Support"],"roles":[]})).unwrap();
    assert_eq!(
        ticket_name(&config.name_template, "Support", "member", 2, "abcdef123").unwrap(),
        "ticket-2-abcdef"
    );
    assert_eq!(
        ticket_name(
            "{type_of_ticket}-{username}",
            "🎟️ | Assistance Technique",
            "EmBellit",
            2,
            "abcdef"
        )
        .unwrap(),
        "assistance-technique-embellit"
    );
    assert_eq!(
        ticket_name("{topic}-{username}", "🎟️", "@@@", 2, "abcdef").unwrap(),
        "support-2"
    );
    assert_eq!(
        ticket_name(
            "{username}",
            &"x".repeat(200),
            &"é".repeat(200),
            2,
            "abcdef"
        )
        .unwrap()
        .chars()
        .count(),
        100
    );
}

#[tokio::test]
async fn only_owner_installs_controls_and_existing_messages_can_be_upgraded() {
    let (service, api) = setup().await;
    assert!(service.panel(member(), panel()).await.is_err());
    assert_eq!(api.reads.load(Ordering::Relaxed), 0);
    let output = service
        .panel(
            owner(),
            TicketPanel {
                message_id: Some("70".into()),
                ..panel()
            },
        )
        .await
        .unwrap();
    let writes = api.writes.lock().await;
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, "PATCH");
    assert_eq!(writes[0].1, "/channels/50/messages/70");
    let body = writes[0].2.as_ref().unwrap();
    assert_eq!(body["embeds"][0]["title"], "Support");
    assert_eq!(body["components"][0]["components"][0]["type"], 3);
    assert_eq!(
        body["components"][0]["components"][0]["options"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(
        body["components"][0]["components"][0]["custom_id"]
            .as_str()
            .unwrap()
            .contains(output["panel_id"].as_str().unwrap())
    );
    assert_eq!(body["allowed_mentions"]["parse"], json!([]));
}

#[tokio::test]
async fn menu_opens_private_ticket_once_and_authorized_close_deletes_only_that_ticket() {
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    let custom = format!(
        "botai:ticket:select:{}",
        output["panel_id"].as_str().unwrap()
    );
    let text = service
        .interact(member(), 88, &custom, &["0".into()])
        .await
        .unwrap();
    assert!(text.contains("<#88>"));
    let duplicate = service
        .interact(member(), 88, &custom, &["1".into()])
        .await
        .unwrap();
    assert!(duplicate.contains("déjà un ticket"));
    let close =
        {
            let writes = api.writes.lock().await;
            assert_eq!(writes.len(), 3);
            let channel = writes[1].2.as_ref().unwrap();
            assert_eq!(channel["parent_id"], "60");
            let overwrites = channel["permission_overwrites"].as_array().unwrap();
            assert!(
                overwrites.iter().any(|overwrite| overwrite["id"] == "10"
                    && overwrite["deny"].as_str() == Some("1024"))
            );
            assert!(
                overwrites
                    .iter()
                    .any(|overwrite| overwrite["id"] == "2" && overwrite["type"] == 1)
            );
            assert!(
                overwrites
                    .iter()
                    .any(|overwrite| overwrite["id"] == "99" && overwrite["type"] == 1)
            );
            writes[2].2.as_ref().unwrap()["components"][0]["components"]
                .as_array()
                .unwrap()
                .iter()
                .find(|button| {
                    button["custom_id"]
                        .as_str()
                        .is_some_and(|id| id.contains("close:"))
                })
                .unwrap()["custom_id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
    let actor = Actor {
        channel: 88,
        ..member()
    };
    assert!(
        service
            .interact(Actor { user: 3, ..actor }, 88, &close, &[])
            .await
            .is_err()
    );
    assert!(service.interact(actor, 89, &close, &[]).await.is_err());
    assert_eq!(
        service.interact(actor, 88, &close, &[]).await.unwrap(),
        "Ticket fermé."
    );
    assert!(service.interact(actor, 88, &close, &[]).await.is_err());
    let writes = api.writes.lock().await;
    assert_eq!(writes.len(), 4);
    assert_eq!((&*writes[3].0, &*writes[3].1), ("DELETE", "/channels/88"));
}

#[tokio::test]
async fn a_new_ticket_nobody_writes_in_triggers_the_inactivity_alert() {
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    let custom = format!(
        "botai:ticket:select:{}",
        output["panel_id"].as_str().unwrap()
    );
    service
        .interact(member(), 88, &custom, &["0".into()])
        .await
        .unwrap();
    let store = service.store.clone();
    let jobs = Arc::new(crate::jobs::JobService::new(
        store.clone(),
        api.clone(),
        vec![],
    ));
    let rules = crate::automations::AutomationService::new(store.clone(), jobs, api, vec![]);
    let saved = rules
        .command(
            Actor {
                channel: 50,
                ..owner()
            },
            serde_json::from_value(json!({"operation":"save","name":"Stale","kind":"ticket_alert","inactivity_seconds":60,"interval_seconds":60}))
                .unwrap(),
        )
        .await
        .unwrap();
    let next: i64 = sqlx::query_scalar("SELECT next_run FROM automations WHERE id=?")
        .bind(saved["id"].as_str().unwrap())
        .fetch_one(&store.pool)
        .await
        .unwrap();
    rules.tick_at(next + 3600).await.unwrap();
    let alerts: Vec<String> = sqlx::query_scalar("SELECT content FROM notification_outbox")
        .fetch_all(&store.pool)
        .await
        .unwrap();
    assert_eq!(alerts.len(), 1);
    assert!(alerts[0].contains("inactivity threshold reached"));
}

#[tokio::test]
async fn forged_channel_message_topic_or_server_cannot_trigger_a_ticket() {
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    let custom = format!(
        "botai:ticket:select:{}",
        output["panel_id"].as_str().unwrap()
    );
    for (actor, message, values) in [
        (
            Actor {
                guild: Some(11),
                ..member()
            },
            88,
            vec!["0".into()],
        ),
        (
            Actor {
                channel: 60,
                ..member()
            },
            88,
            vec!["0".into()],
        ),
        (member(), 77, vec!["0".into()]),
        (member(), 88, vec!["99".into()]),
        (member(), 88, vec![]),
    ] {
        assert!(
            service
                .interact(actor, message, &custom, &values)
                .await
                .is_err()
        );
    }
    assert_eq!(api.writes.lock().await.len(), 1);
}

#[tokio::test]
async fn uncertain_channel_creation_is_not_retried_and_partial_success_keeps_the_ticket() {
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    let custom = format!(
        "botai:ticket:select:{}",
        output["panel_id"].as_str().unwrap()
    );
    api.fail_at.store(2, Ordering::Relaxed);
    assert!(
        service
            .interact(member(), 88, &custom, &["0".into()])
            .await
            .is_err()
    );
    service
        .interact(member(), 88, &custom, &["0".into()])
        .await
        .unwrap();
    assert_eq!(api.writes.lock().await.len(), 2);
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    let custom = format!(
        "botai:ticket:select:{}",
        output["panel_id"].as_str().unwrap()
    );
    api.fail_at.store(3, Ordering::Relaxed);
    let output = service
        .interact(member(), 88, &custom, &["0".into()])
        .await
        .unwrap();
    assert!(output.contains("Ticket créé"));
    service
        .interact(member(), 88, &custom, &["0".into()])
        .await
        .unwrap();
    assert_eq!(api.writes.lock().await.len(), 3);
}

#[tokio::test]
async fn permissions_and_staff_targets_are_validated_before_any_panel_write() {
    let (service, api) = setup().await;
    for args in [
        TicketPanel {
            support_roles: vec!["10".into()],
            ..panel()
        },
        TicketPanel {
            category: Some("50".into()),
            ..panel()
        },
        TicketPanel {
            message_id: Some("71".into()),
            ..panel()
        },
        TicketPanel {
            style: PanelStyle::Buttons,
            topics: vec!["Support".into(); 6],
            ..panel()
        },
    ] {
        assert!(service.panel(owner(), args).await.is_err());
    }
    api.permissions
        .store(VIEW | SEND | EMBED_LINKS, Ordering::Relaxed);
    assert!(service.panel(owner(), panel()).await.is_err());
    assert!(api.writes.lock().await.is_empty());
}

#[tokio::test]
async fn installed_panels_survive_service_restart_and_buttons_open_tickets() {
    let (service, api) = setup().await;
    let store = service.store.clone();
    let output = service
        .panel(
            owner(),
            TicketPanel {
                style: PanelStyle::Buttons,
                ..panel()
            },
        )
        .await
        .unwrap();
    let custom = format!(
        "botai:ticket:open:{}:0",
        output["panel_id"].as_str().unwrap()
    );
    drop(service);
    let service = TicketService::new(store, api.clone());
    assert!(
        service
            .interact(member(), 88, &custom, &[])
            .await
            .unwrap()
            .contains("<#88>")
    );
    assert_eq!(api.writes.lock().await.len(), 3);
}

#[tokio::test]
async fn only_owner_recovers_uncertain_tickets_without_retrying_channel_creation() {
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    api.fail_at.store(2, Ordering::Relaxed);
    let custom = format!(
        "botai:ticket:select:{}",
        output["panel_id"].as_str().unwrap()
    );
    assert!(
        service
            .interact(member(), 88, &custom, &["0".into()])
            .await
            .is_err()
    );
    assert!(
        service
            .manage(
                member(),
                ManageTicket {
                    operation: TicketOperation::List,
                    ticket_id: None
                }
            )
            .await
            .is_err()
    );
    let tickets = service
        .manage(
            owner(),
            ManageTicket {
                operation: TicketOperation::List,
                ticket_id: None,
            },
        )
        .await
        .unwrap();
    let id = tickets[0]["id"].as_str().unwrap().to_owned();
    let output = service
        .manage(
            owner(),
            ManageTicket {
                operation: TicketOperation::Reconcile,
                ticket_id: Some(id.clone()),
            },
        )
        .await
        .unwrap();
    assert_eq!(output["already_absent"], true);
    assert_eq!(
        service
            .manage(
                owner(),
                ManageTicket {
                    operation: TicketOperation::Close,
                    ticket_id: Some(id)
                }
            )
            .await
            .unwrap()["already_closed"],
        true
    );
    assert_eq!(api.writes.lock().await.len(), 2);
}

#[tokio::test]
async fn replacing_a_panel_invalidates_its_previous_controls() {
    let (service, api) = setup().await;
    let old = service
        .panel(
            owner(),
            TicketPanel {
                message_id: Some("70".into()),
                ..panel()
            },
        )
        .await
        .unwrap();
    service
        .panel(
            owner(),
            TicketPanel {
                message_id: Some("70".into()),
                style: PanelStyle::Buttons,
                ..panel()
            },
        )
        .await
        .unwrap();
    let custom = format!("botai:ticket:select:{}", old["panel_id"].as_str().unwrap());
    assert!(
        service
            .interact(member(), 70, &custom, &["0".into()])
            .await
            .is_err()
    );
    assert_eq!(api.writes.lock().await.len(), 2);
}

#[tokio::test]
async fn administrator_granted_through_everyone_can_close_a_ticket() {
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    let custom = format!(
        "botai:ticket:select:{}",
        output["panel_id"].as_str().unwrap()
    );
    service
        .interact(member(), 88, &custom, &["0".into()])
        .await
        .unwrap();
    let close = api.writes.lock().await[2].2.as_ref().unwrap()["components"][0]["components"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|button| {
            button["custom_id"]
                .as_str()
                .filter(|id| id.contains("close:"))
        })
        .unwrap()
        .to_owned();
    let other = Actor {
        user: 3,
        channel: 88,
        guild: Some(10),
    };
    assert!(service.interact(other, 88, &close, &[]).await.is_err());
    let mut roles = api
        .call(Method::GET, "/guilds/10/roles", None)
        .await
        .unwrap();
    roles[0]["permissions"] = json!(ADMIN.to_string());
    api.get_values
        .lock()
        .await
        .insert("/guilds/10/roles".into(), roles);
    assert_eq!(
        service.interact(other, 88, &close, &[]).await.unwrap(),
        "Ticket fermé."
    );
}

#[tokio::test]
async fn administrator_granted_through_everyone_can_claim_a_ticket() {
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    let custom = format!(
        "botai:ticket:select:{}",
        output["panel_id"].as_str().unwrap()
    );
    service
        .interact(member(), 88, &custom, &["0".into()])
        .await
        .unwrap();
    let claim = api.writes.lock().await[2].2.as_ref().unwrap()["components"][0]["components"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|button| {
            button["custom_id"]
                .as_str()
                .filter(|id| id.contains("claim:"))
        })
        .unwrap()
        .to_owned();
    let other = Actor {
        user: 3,
        channel: 88,
        guild: Some(10),
    };
    assert!(service.interact(other, 88, &claim, &[]).await.is_err());
    let mut roles = api
        .call(Method::GET, "/guilds/10/roles", None)
        .await
        .unwrap();
    roles[0]["permissions"] = json!(ADMIN.to_string());
    api.get_values
        .lock()
        .await
        .insert("/guilds/10/roles".into(), roles);
    assert!(
        service
            .interact(other, 88, &claim, &[])
            .await
            .unwrap()
            .starts_with("Ticket pris en charge.")
    );
}
