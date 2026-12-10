use super::*;

fn list_panels() -> ConfigurePanel {
    serde_json::from_value(json!({"operation":"list"})).unwrap()
}
async fn channel_error(api: &MockApi, channel: u64, status: u16, code: u64) {
    let path = format!("/channels/{channel}");
    api.get_errors.lock().await.insert(
        path.clone(),
        DiscordHttpError::new(
            status,
            Method::GET,
            &path,
            &json!({"code":code,"message":"Channel lookup failed"}),
            &[],
        ),
    );
}

#[tokio::test]
async fn private_ticket_overwrites_include_the_bot_owner_as_an_ordinary_member() {
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    service
        .interact(
            member(),
            88,
            &format!(
                "botai:ticket:select:{}",
                output["panel_id"].as_str().unwrap()
            ),
            &["0".into()],
        )
        .await
        .unwrap();
    let writes = api.writes.lock().await;
    let overwrites = writes[1].2.as_ref().unwrap()["permission_overwrites"]
        .as_array()
        .unwrap();
    let owner_id = OWNER_ID.to_string();
    let owner = overwrites
        .iter()
        .find(|value| value["id"].as_str() == Some(owner_id.as_str()))
        .unwrap();
    assert_eq!(owner["type"], 1);
    assert_ne!(
        owner["allow"].as_str().unwrap().parse::<u64>().unwrap() & VIEW,
        0
    );
    assert_eq!(owner["deny"], "0");
}

#[tokio::test]
async fn owner_absent_from_the_server_does_not_block_other_members_tickets() {
    let (service, api) = setup().await;
    let output = service.panel(owner(), panel()).await.unwrap();
    let path = format!("/guilds/10/members/{OWNER_ID}");
    api.get_errors.lock().await.insert(
        path.clone(),
        DiscordHttpError::new(
            404,
            Method::GET,
            &path,
            &json!({"code":10007,"message":"Unknown Member"}),
            &[],
        ),
    );
    service
        .interact(
            member(),
            88,
            &format!(
                "botai:ticket:select:{}",
                output["panel_id"].as_str().unwrap()
            ),
            &["0".into()],
        )
        .await
        .unwrap();
    assert_eq!(api.writes.lock().await.len(), 3);
}

#[tokio::test]
async fn exact_panel_update_ignores_unrelated_inaccessible_panel() {
    let (service, api) = setup().await;
    let target = service.panel(owner(), panel()).await.unwrap();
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
    let path = "/channels/50/messages/70";
    api.get_errors.lock().await.insert(
        path.into(),
        DiscordHttpError::new(
            403,
            Method::GET,
            path,
            &json!({"code":50013,"message":"Missing Permissions"}),
            &[],
        ),
    );
    api.get_paths.lock().await.clear();
    let request=serde_json::from_value(json!({"operation":"update","panel_id":target["panel_id"],"welcome_description":"Updated only the selected panel"})).unwrap();
    service.configure(owner(), request).await.unwrap();
    assert!(!api.get_paths.lock().await.iter().any(|value| value == path));
    assert_eq!(api.writes.lock().await.len(), 2);
}

#[tokio::test]
async fn hidden_panel_channel_records_survive_and_recover_after_access_returns() {
    let (service, api) = setup().await;
    service.panel(owner(), panel()).await.unwrap();
    api.channels
        .lock()
        .await
        .retain(|value| value["id"] != "50");
    channel_error(&api, 50, 403, 50001).await;
    let unavailable = service.configure(owner(), list_panels()).await.unwrap();
    assert_eq!(
        unavailable["unavailable_panels"][0]["status"],
        "inaccessible"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM ticket_panels WHERE status='active'")
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    api.get_errors.lock().await.clear();
    api.get_values.lock().await.insert(
        "/channels/50".into(),
        json!({"id":"50","guild_id":"10","type":0}),
    );
    assert_eq!(
        service.configure(owner(), list_panels()).await.unwrap()["unavailable_panels"][0]["status"],
        "inaccessible"
    );
    api.channels
        .lock()
        .await
        .push(json!({"id":"50","name":"general","type":0,"permission_overwrites":[]}));
    assert_eq!(
        service.configure(owner(), list_panels()).await.unwrap()["panels"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn invisible_open_ticket_is_closed_only_after_a_direct_unknown_channel_response() {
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
    api.channels
        .lock()
        .await
        .retain(|value| value["id"] != "88");
    channel_error(&api, 88, 403, 50001).await;
    let list = || serde_json::from_value::<ManageTicket>(json!({"operation":"list"})).unwrap();
    assert_eq!(
        service.manage(owner(), list()).await.unwrap()[0]["status"],
        "open"
    );
    api.get_errors.lock().await.clear();
    api.get_values.lock().await.insert(
        "/channels/88".into(),
        json!({"id":"88","guild_id":"10","type":0}),
    );
    assert_eq!(
        service.manage(owner(), list()).await.unwrap()[0]["status"],
        "open"
    );
    channel_error(&api, 88, 404, 10003).await;
    assert_eq!(
        service.manage(owner(), list()).await.unwrap()[0]["status"],
        "closed"
    );
    assert_eq!(api.writes.lock().await.len(), 3);
}

#[tokio::test]
async fn ticket_channel_deleted_by_hand_no_longer_blocks_a_new_ticket() {
    let (service, api) = setup().await;
    let created = service.panel(owner(), panel()).await.unwrap();
    let custom = format!(
        "botai:ticket:select:{}",
        created["panel_id"].as_str().unwrap()
    );
    service
        .interact(member(), 88, &custom, &["0".into()])
        .await
        .unwrap();
    // Staff delete the channel in Discord instead of using the Close button.
    api.channels
        .lock()
        .await
        .retain(|value| value["id"] != "88");
    sqlx::query("UPDATE tickets SET created_at=created_at-120")
        .execute(&service.store.pool)
        .await
        .unwrap();
    let statuses = || async {
        sqlx::query_scalar::<_, String>("SELECT status FROM tickets ORDER BY created_at")
            .fetch_all(&service.store.pool)
            .await
            .unwrap()
    };
    // Neither a permission error nor a transient failure proves the channel is gone.
    for (status, code) in [(403, 50001), (500, 0)] {
        channel_error(&api, 88, status, code).await;
        let refused = service
            .interact(member(), 88, &custom, &["0".into()])
            .await
            .unwrap();
        assert!(refused.contains("déjà un ticket"), "{status}: {refused}");
        assert_eq!(statuses().await, ["open"]);
    }
    channel_error(&api, 88, 404, 10003).await;
    let opened = service
        .interact(member(), 88, &custom, &["0".into()])
        .await
        .unwrap();
    assert!(opened.contains("ticket privé est prêt"), "{opened}");
    assert_eq!(statuses().await, ["closed", "open"]);
    let writes = api.writes.lock().await;
    assert_eq!(writes.len(), 5);
    assert!(!writes.iter().any(|write| write.0 == "DELETE"));
}
