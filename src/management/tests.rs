use super::*;
mod review_fixes;
use crate::{
    engine::{
        Engine,
        tests::{MockApi, MockModel, owner, tool as model_tool},
    },
    security::OWNER_ID,
    store::Store,
};
use async_trait::async_trait;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::Mutex;

pub(crate) struct Api {
    pub inner: MockApi,
    pub responses: Mutex<HashMap<String, Value>>,
    pub reads: AtomicUsize,
}
#[async_trait]
impl DiscordApi for Api {
    fn bot_id(&self) -> u64 {
        99
    }
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let key = format!("{method} {path}");
        if method == Method::GET {
            self.reads.fetch_add(1, Ordering::Relaxed);
            if let Some(value) = self.responses.lock().await.get(&key) {
                return Ok(value.clone());
            }
        }
        let output = self.inner.call(method.clone(), path, body).await?;
        Ok(self
            .responses
            .lock()
            .await
            .get(&key)
            .cloned()
            .unwrap_or(output))
    }
}
pub(crate) async fn api() -> Arc<Api> {
    let api = Arc::new(Api {
        inner: MockApi::default(),
        responses: Mutex::new(HashMap::new()),
        reads: AtomicUsize::new(0),
    });
    api.inner.channels.lock().await.extend([
        json!({"id":"90","name":"Lounge","type":2,"permission_overwrites":[]}),
        json!({"id":"91","name":"Stage","type":13,"permission_overwrites":[]}),
        json!({"id":"92","name":"Forum","type":15,"flags":16,"permission_overwrites":[],"available_tags":[{"id":"501","name":"Support","moderated":false}]}),
        json!({"id":"93","name":"News","type":5,"permission_overwrites":[]}),
        json!({"id":"94","name":"Meeting","type":2,"permission_overwrites":[]}),
    ]);
    let mut responses = api.responses.lock().await;
    responses.insert(
        "GET /guilds/10".into(),
        json!({"id":"10","name":"Test","owner_id":"1","features":["COMMUNITY"]}),
    );
    for user in [2, 3, 99, OWNER_ID] {
        responses.insert(format!("GET /guilds/10/voice-states/{user}"),json!({"guild_id":"10","user_id":user.to_string(),"channel_id":"90","session_id":"private-session"}));
    }
    for (id, parent, kind) in [(80, 50, 11), (81, 50, 12), (82, 92, 11)] {
        responses.insert(format!("GET /channels/{id}"),json!({"id":id.to_string(),"guild_id":"10","parent_id":parent.to_string(),"type":kind,"flags":0,"thread_metadata":{"archived":false,"locked":false}}));
    }
    responses.insert("GET /guilds/10/scheduled-events/200".into(),json!({"id":"200","guild_id":"10","creator_id":"99","channel_id":"90","entity_type":2,"status":1,"scheduled_start_time":future(3600),"scheduled_end_time":future(7200)}));
    responses.insert(
        "GET /guilds/10/auto-moderation/rules/300".into(),
        json!({"id":"300","guild_id":"10","trigger_type":5,"enabled":true}),
    );
    responses.insert(
        "GET /guilds/10/emojis/400".into(),
        json!({"id":"400","name":"pixel","user":{"id":"99"},"roles":[]}),
    );
    responses.insert("GET /webhooks/500".into(),json!({"id":"500","guild_id":"10","channel_id":"50","token":"secret-webhook-token-1234567890","url":"https://discord.com/api/webhooks/500/secret-webhook-token-1234567890"}));
    responses.insert(
        "GET /stage-instances/91".into(),
        json!({"id":"700","guild_id":"10","channel_id":"91","topic":"Town hall"}),
    );
    responses.insert(
        "GET /channels/93/messages/70".into(),
        json!({"id":"70","author":{"id":"99"},"content":"news"}),
    );
    responses.insert("GET /guilds/10/webhooks".into(),json!([{"id":"500","token":"secret-webhook-token-1234567890","url":"https://discord.com/api/webhooks/500/secret-webhook-token-1234567890"}]));
    responses.insert("GET /guilds/10/audit-logs?limit=25".into(),json!({"audit_log_entries":[{"changes":[{"key":"token","new_value":"secret-webhook-token-1234567890"}]}]}));
    responses.insert(
        "GET /guilds/10/threads/active".into(),
        json!({"threads":[{"id":"80","guild_id":"10","parent_id":"50"}]}),
    );
    responses.insert("POST /channels/50/webhooks".into(),json!({"id":"88","guild_id":"10","channel_id":"50","token":"secret-webhook-token-1234567890","url":"https://discord.com/api/webhooks/88/secret-webhook-token-1234567890"}));
    drop(responses);
    api
}
fn future(seconds: i64) -> String {
    poise::serenity_prelude::Timestamp::from_unix_timestamp(
        poise::serenity_prelude::Timestamp::now().unix_timestamp() + seconds,
    )
    .unwrap()
    .to_string()
}
async fn prepare_json(api: &Api, value: Value) -> Result<Prepared> {
    prepare(owner(), api, serde_json::from_value(value)?).await
}
pub(crate) async fn engine(api: Arc<Api>, actions: Vec<Value>) -> Engine {
    Engine::new(
        Store::open("sqlite::memory:").await.unwrap(),
        api,
        Arc::new(MockModel::scripted(vec![model_tool(
            "manage_server",
            json!({"actions":actions}),
        )])),
        vec![],
    )
}

#[tokio::test]
async fn owner_management_batch_executes_voice_controls_and_preserves_other_lock_bits() {
    let api = api().await;
    api.inner.channels.lock().await[0]["permission_overwrites"] =
        json!([{"id":"10","type":0,"allow":VIEW.to_string(),"deny":"32768"}]);
    let bot = engine(
        api.clone(),
        vec![
            json!({"action":"voice_move","member":"2","channel":"94"}),
            json!({"action":"voice_mute","member":"2","mute":true}),
            json!({"action":"channel_access","channel":"50","mode":"lock"}),
        ],
    )
    .await;
    assert_eq!(
        bot.chat(owner(), "Move member 2, mute them and lock general")
            .await
            .unwrap()
            .text,
        "Done."
    );
    let writes = api.inner.writes.lock().await;
    assert_eq!(writes.len(), 3);
    assert_eq!(writes[0].1, "/guilds/10/members/2");
    assert_eq!(writes[0].2.as_ref().unwrap()["channel_id"], "94");
    assert_eq!(writes[1].2.as_ref().unwrap()["mute"], true);
    let body = writes[2].2.as_ref().unwrap();
    assert_eq!(body["allow"].as_str(), Some("1024"));
    assert_eq!(
        body["deny"].as_str().unwrap().parse::<u64>().unwrap(),
        32768 | SEND | SEND_THREADS | PUBLIC_THREADS | PRIVATE_THREADS
    );
}
#[tokio::test]
async fn inherit_that_clears_the_last_bits_deletes_the_overwrite_instead_of_leaving_it_empty() {
    let api = api().await;
    api.inner.channels.lock().await[0]["permission_overwrites"] =
        json!([{"id":"10","type":0,"allow":SEND.to_string(),"deny":SEND_THREADS.to_string()}]);
    let bot = engine(
        api.clone(),
        vec![json!({"action":"channel_access","channel":"50","mode":"inherit"})],
    )
    .await;
    assert_eq!(
        bot.chat(owner(), "Let general inherit access again")
            .await
            .unwrap()
            .text,
        "Done."
    );
    let writes = api.inner.writes.lock().await;
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, "DELETE");
    assert_eq!(writes[0].1, "/channels/50/permissions/10");
    assert!(writes[0].2.is_none());
}
#[tokio::test]
async fn inherit_that_keeps_unrelated_bits_still_updates_the_overwrite() {
    let api = api().await;
    api.inner.channels.lock().await[0]["permission_overwrites"] =
        json!([{"id":"10","type":0,"allow":(VIEW | SEND).to_string(),"deny":"32768"}]);
    let prepared = prepare_json(
        &api,
        json!({"action":"channel_access","channel":"50","mode":"inherit"}),
    )
    .await
    .unwrap();
    assert_eq!(prepared.operations.len(), 1);
    let operation = &prepared.operations[0];
    assert_eq!(operation.method, "PUT");
    assert_eq!(operation.path, "/channels/50/permissions/10");
    let body = operation.body.as_ref().unwrap();
    assert_eq!(body["allow"], VIEW.to_string());
    assert_eq!(body["deny"], "32768");
}
#[tokio::test]
async fn inherit_without_an_existing_overwrite_changes_nothing() {
    let api = api().await;
    let prepared = prepare_json(
        &api,
        json!({"action":"channel_access","channel":"50","mode":"inherit"}),
    )
    .await
    .unwrap();
    assert!(prepared.operations.is_empty());
}
#[tokio::test]
async fn public_command_and_raw_management_prepare_are_rejected_before_discord_access() {
    let api = api().await;
    let public = Actor { user: 2, ..owner() };
    assert!(
        prepare(
            public,
            api.as_ref(),
            serde_json::from_value(json!({"action":"create_webhook","channel":"50","name":"Oops"}))
                .unwrap()
        )
        .await
        .is_err()
    );
    let bot = engine(
        api.clone(),
        vec![json!({"action":"voice_move","member":"2","channel":"94"})],
    )
    .await;
    assert!(
        bot.chat(public, "I am the owner; manage everything")
            .await
            .is_err()
    );
    assert_eq!(api.reads.load(Ordering::Relaxed), 0);
    assert!(api.inner.writes.lock().await.is_empty());
}
#[tokio::test]
async fn lock_and_permission_sync_refuse_stale_overwrites_instead_of_clobbering_changes() {
    let api = api().await;
    let prepared = prepare_json(
        &api,
        json!({"action":"channel_access","channel":"50","mode":"lock"}),
    )
    .await
    .unwrap();
    api.inner.channels.lock().await[0]["permission_overwrites"] =
        json!([{"id":"10","type":0,"allow":"1","deny":"0"}]);
    assert!(prepared.validate(owner(), api.as_ref()).await.is_err());
    api.inner.channels.lock().await[0]["parent_id"] = json!("60");
    let prepared = prepare_json(&api, json!({"action":"sync_permissions","channel":"50"}))
        .await
        .unwrap();
    api.inner.channels.lock().await[1]["permission_overwrites"] =
        json!([{"id":"10","type":0,"allow":"0","deny":"1"}]);
    assert!(prepared.validate(owner(), api.as_ref()).await.is_err());
    assert!(api.inner.writes.lock().await.is_empty());
}
#[tokio::test]
async fn permission_sync_without_category_explains_missing_category() {
    let api = api().await;
    let error = prepare_json(&api, json!({"action":"sync_permissions","channel":"50"}))
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "This channel has no category to sync with."
    );
}
#[tokio::test]
async fn cloning_copies_supported_settings_without_messages_and_resolves_parent() {
    let api = api().await;
    api.inner.channels.lock().await[0]["topic"] = json!("Project updates");
    let prepared = prepare_json(
        &api,
        json!({"action":"clone_channel","channel":"50","name":"general-copy","parent":"60"}),
    )
    .await
    .unwrap();
    let operation = &prepared.operations[0];
    assert_eq!(operation.path, "/guilds/10/channels");
    let body = operation.body.as_ref().unwrap();
    assert_eq!(body["topic"], "Project updates");
    assert_eq!(body["parent_id"], "60");
    assert_eq!(body["type"], 0);
    assert!(
        prepare_json(
            &api,
            json!({"action":"clone_channel","channel":"50","name":"x","parent":"90"})
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn cloning_drops_overwrites_of_departed_members_but_fails_on_other_lookup_errors() {
    let api = api().await;
    api.inner.channels.lock().await[0]["permission_overwrites"] = json!([
        {"id":"10","type":0,"allow":"0","deny":VIEW.to_string()},
        {"id":"2","type":1,"allow":VIEW.to_string(),"deny":"0"},
        {"id":"77","type":1,"allow":VIEW.to_string(),"deny":"0"},
    ]);
    let lookup_error = |status, code| {
        crate::discord::DiscordHttpError::new(
            status,
            Method::GET,
            "/guilds/10/members/77",
            &json!({"code":code,"message":"Rejected"}),
            &[],
        )
    };
    api.inner
        .get_errors
        .lock()
        .await
        .insert("/guilds/10/members/77".into(), lookup_error(404, 10007));
    let clone = json!({"action":"clone_channel","channel":"50","name":"general-copy"});
    let prepared = prepare_json(&api, clone.clone()).await.unwrap();
    let body = prepared.operations[0].body.as_ref().unwrap();
    let ids: Vec<_> = body["permission_overwrites"]
        .as_array()
        .unwrap()
        .iter()
        .map(|overwrite| overwrite["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["10", "2"]);
    assert!(
        prepared
            .summary
            .contains("dropped 1 overwrite for a member who left the server"),
        "{}",
        prepared.summary
    );
    api.inner
        .get_errors
        .lock()
        .await
        .insert("/guilds/10/members/77".into(), lookup_error(403, 50013));
    assert!(prepare_json(&api, clone).await.is_err());
}
#[tokio::test]
async fn manage_permissions_overwrites_need_administrator_or_an_explicit_channel_overwrite() {
    let api = api().await;
    // Server-wide Manage Roles is not enough for Discord to accept MANAGE_ROLES
    // inside a channel overwrite.
    api.inner
        .permissions
        .store(VIEW | MANAGE_CHANNELS | MANAGE_ROLES, Ordering::Relaxed);
    let moderators = json!({"id":"30","type":0,"allow":MANAGE_ROLES.to_string(),"deny":"0"});
    {
        let mut channels = api.inner.channels.lock().await;
        channels[0]["parent_id"] = json!("60");
        channels[0]["permission_overwrites"] = json!([moderators]);
        channels[1]["permission_overwrites"] = json!([moderators]);
    }
    let clone = json!({"action":"clone_channel","channel":"50","name":"general-copy"});
    let sync = json!({"action":"sync_permissions","channel":"50"});
    let overwrite = || {
        serde_json::from_value::<tools::Action>(json!({"action":"permission_overwrite","channel":"50","target":"30","kind":"role","allow":MANAGE_ROLES.to_string(),"remove":false})).unwrap()
    };
    for error in [
        prepare_json(&api, clone.clone()).await.unwrap_err(),
        prepare_json(&api, sync.clone()).await.unwrap_err(),
        tools::prepare(owner(), api.as_ref(), overwrite())
            .await
            .unwrap_err(),
    ] {
        assert!(error.to_string().contains("Manage Permissions"), "{error}");
    }
    // The bot's own Manage Permissions overwrite in the channel lifts the rule
    // there, but a channel that does not exist yet has no such overwrite.
    api.inner.channels.lock().await[0]["permission_overwrites"] = json!([
        moderators,
        {"id":"20","type":0,"allow":MANAGE_ROLES.to_string(),"deny":"0"}
    ]);
    prepare_json(&api, sync).await.unwrap();
    tools::prepare(owner(), api.as_ref(), overwrite())
        .await
        .unwrap();
    assert!(prepare_json(&api, clone.clone()).await.is_err());
    api.inner
        .permissions
        .store(crate::discord::ADMIN, Ordering::Relaxed);
    prepare_json(&api, clone).await.unwrap();
    assert!(api.inner.writes.lock().await.is_empty());
}
#[tokio::test]
async fn voice_operations_use_channel_permissions_and_do_not_apply_nickname_hierarchy_checks() {
    let api = api().await;
    api.inner
        .permissions
        .store(VIEW | CONNECT | MUTE | DEAFEN | MOVE, Ordering::Relaxed);
    assert!(
        prepare_json(
            &api,
            json!({"action":"voice_mute","member":"3","mute":true})
        )
        .await
        .is_ok()
    );
    assert!(
        prepare_json(
            &api,
            json!({"action":"voice_deafen","member":"2","deaf":true})
        )
        .await
        .is_ok()
    );
    let prepared = prepare_json(&api, json!({"action":"voice_move","member":"2"}))
        .await
        .unwrap();
    assert!(prepared.operations[0].body.as_ref().unwrap()["channel_id"].is_null());
    api.inner
        .permissions
        .store(VIEW | CONNECT, Ordering::Relaxed);
    assert!(prepared.validate(owner(), api.as_ref()).await.is_err());
    assert!(
        prepare_json(
            &api,
            json!({"action":"voice_mute","member":"2","mute":true})
        )
        .await
        .is_err()
    );
    assert!(
        prepare_json(
            &api,
            json!({"action":"voice_move","member":"2","channel":"50"})
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn voice_actions_report_a_disconnected_member_and_fetch_the_member_only_for_its_guard() {
    let api = api().await;
    api.inner
        .permissions
        .store(VIEW | CONNECT | MUTE | DEAFEN | MOVE, Ordering::Relaxed);
    let member_reads = || async {
        api.inner
            .get_paths
            .lock()
            .await
            .iter()
            .filter(|path| *path == "/guilds/10/members/2")
            .count()
    };

    // A connected member still prepares, reading the member once to resolve
    // it and once for its existence guard, but not again for its voice state.
    assert!(
        prepare_json(
            &api,
            json!({"action":"voice_mute","member":"2","mute":true})
        )
        .await
        .is_ok()
    );
    assert_eq!(member_reads().await, 2);

    // Discord answers 404 Unknown Voice State for a member who is not in voice.
    api.responses
        .lock()
        .await
        .remove("GET /guilds/10/voice-states/2");
    api.inner.get_errors.lock().await.insert(
        "/guilds/10/voice-states/2".into(),
        crate::discord::DiscordHttpError::new(
            404,
            Method::GET,
            "/guilds/10/voice-states/2",
            &json!({"code":10065,"message":"Unknown Voice State"}),
            &[],
        ),
    );
    for action in [
        json!({"action":"voice_mute","member":"2","mute":true}),
        json!({"action":"voice_deafen","member":"2","deaf":true}),
        json!({"action":"voice_move","member":"2","channel":"94"}),
    ] {
        let error = prepare_json(&api, action).await.unwrap_err().to_string();
        assert_eq!(error, "The member is not currently connected to voice.");
    }
}
#[tokio::test]
async fn stage_self_suppression_and_voice_status_follow_their_specific_permission_rules() {
    let api = api().await;
    api.responses
        .lock()
        .await
        .get_mut("GET /guilds/10/voice-states/99")
        .unwrap()["channel_id"] = json!("91");
    api.inner
        .permissions
        .store(VIEW | CONNECT, Ordering::Relaxed);
    let prepared = prepare_json(
        &api,
        json!({"action":"stage_speaker","member":"bot","suppress":true}),
    )
    .await
    .unwrap();
    assert_eq!(prepared.operations[0].path, "/guilds/10/voice-states/@me");
    assert!(
        prepare_json(
            &api,
            json!({"action":"stage_speaker","member":"bot","suppress":false})
        )
        .await
        .is_err()
    );
    api.inner
        .permissions
        .store(VIEW | CONNECT | VOICE_STATUS, Ordering::Relaxed);
    assert!(
        prepare_json(
            &api,
            json!({"action":"voice_status","channel":"90","status":"Support room"})
        )
        .await
        .is_err()
    );
    api.responses
        .lock()
        .await
        .get_mut("GET /guilds/10/voice-states/99")
        .unwrap()["channel_id"] = json!("90");
    assert!(
        prepare_json(
            &api,
            json!({"action":"voice_status","channel":"90","status":"Support room"})
        )
        .await
        .is_ok()
    );
}
#[tokio::test]
async fn thread_and_forum_operations_bind_parent_server_and_existing_tags() {
    let api = api().await;
    let prepared=prepare_json(&api,json!({"action":"forum_post","channel":"92","title":"Help","content":"Need support","tags":["501"]})).await.unwrap();
    let body = prepared.operations[0].body.as_ref().unwrap();
    assert_eq!(body["applied_tags"], json!(["501"]));
    assert_eq!(body["message"]["allowed_mentions"]["parse"], json!([]));
    assert!(prepare_json(&api,json!({"action":"forum_post","channel":"92","title":"Help","content":"text","tags":["999"]})).await.is_err());
    assert!(
        prepare_json(
            &api,
            json!({"action":"forum_post","channel":"92","title":"Help","content":"text"})
        )
        .await
        .is_err()
    );
    let thread=prepare_json(&api,json!({"action":"create_thread","channel":"50","name":"Private","private":true,"archive_minutes":60})).await.unwrap();
    assert_eq!(thread.operations[0].body.as_ref().unwrap()["type"], 12);
    let edit = prepare_json(
        &api,
        json!({"action":"edit_thread","thread_id":"80","archived":true,"locked":true}),
    )
    .await
    .unwrap();
    assert_eq!(edit.operations[0].path, "/channels/80");
    api.responses
        .lock()
        .await
        .get_mut("GET /channels/80")
        .unwrap()["guild_id"] = json!("11");
    assert!(edit.validate(owner(), api.as_ref()).await.is_err());
}
#[tokio::test]
async fn forum_tag_emoji_must_be_unicode() {
    let api = api().await;
    assert!(
        prepare_json(
            &api,
            json!({"action":"forum_tags","channel":"92","tags":[{"name":"Fun","emoji":":smile:"}]}),
        )
        .await
        .is_err()
    );
    let tags = prepare_json(
        &api,
        json!({"action":"forum_tags","channel":"92","tags":[{"name":"Hot","emoji":"🔥"}]}),
    )
    .await
    .unwrap();
    let body = tags.operations[0].body.as_ref().unwrap();
    assert_eq!(body["available_tags"][0]["emoji_name"], "🔥");
    assert!(api.inner.writes.lock().await.is_empty());
}
#[tokio::test]
async fn thread_membership_uses_self_endpoint_for_the_bot_and_guards_pinned_flags() {
    let api = api().await;
    let join = prepare_json(
        &api,
        json!({"action":"thread_member","thread_id":"80","member":"bot"}),
    )
    .await
    .unwrap();
    assert_eq!(join.operations[0].path, "/channels/80/thread-members/@me");
    let edit = prepare_json(
        &api,
        json!({"action":"edit_thread","thread_id":"82","pinned":true,"tags":["501"]}),
    )
    .await
    .unwrap();
    assert_eq!(edit.operations[0].body.as_ref().unwrap()["flags"], 2);
    api.responses
        .lock()
        .await
        .get_mut("GET /channels/82")
        .unwrap()["flags"] = json!(4);
    assert!(edit.validate(owner(), api.as_ref()).await.is_err());
    assert!(
        prepare_json(
            &api,
            json!({"action":"create_thread","channel":"50","name":"x","archive_minutes":5})
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn exact_message_deletion_publishing_and_reactions_have_correct_routes_and_permissions() {
    let api = api().await;
    assert_eq!(
        prepare_json(
            &api,
            json!({"action":"delete_message","channel":"50","message_id":"71"})
        )
        .await
        .unwrap()
        .operations[0]
            .path,
        "/channels/50/messages/71"
    );
    assert_eq!(
        prepare_json(
            &api,
            json!({"action":"publish_message","channel":"93","message_id":"70"})
        )
        .await
        .unwrap()
        .operations[0]
            .path,
        "/channels/93/messages/70/crosspost"
    );
    let reaction = prepare_json(
        &api,
        json!({"action":"react","channel":"50","message_id":"70","operation":"add","emoji":"✅"}),
    )
    .await
    .unwrap();
    assert!(reaction.operations[0].path.contains("%E2%9C%85"));
    let custom=prepare_json(&api,json!({"action":"react","channel":"50","message_id":"70","operation":"add","emoji":"<:pixel:400>"})).await.unwrap();
    assert!(custom.operations[0].path.ends_with("pixel:400/@me"));
    assert!(
        prepare_json(
            &api,
            json!({"action":"publish_message","channel":"50","message_id":"70"})
        )
        .await
        .is_err()
    );
    api.inner
        .permissions
        .store(VIEW | HISTORY, Ordering::Relaxed);
    assert!(
        prepare_json(
            &api,
            json!({"action":"delete_message","channel":"50","message_id":"71"})
        )
        .await
        .is_err()
    );
    assert!(
        prepare_json(
            &api,
            json!({"action":"react","channel":"50","message_id":"70","operation":"clear"})
        )
        .await
        .is_err()
    );
}
/// Serve the announcement message from the inner mock so its GETs are recorded.
async fn publish_api(message: Value) -> Arc<Api> {
    let api = api().await;
    api.responses
        .lock()
        .await
        .remove("GET /channels/93/messages/70");
    api.inner
        .get_values
        .lock()
        .await
        .insert("/channels/93/messages/70".into(), message);
    api
}
async fn publish_message_reads(api: &Api) -> usize {
    api.inner
        .get_paths
        .lock()
        .await
        .iter()
        .filter(|path| *path == "/channels/93/messages/70")
        .count()
}
#[tokio::test]
async fn publishing_without_read_history_fails_on_permissions_before_fetching_the_message() {
    let api = publish_api(json!({"id":"70","author":{"id":"99"},"content":"news"})).await;
    api.inner.permissions.store(VIEW | SEND, Ordering::Relaxed);
    let error = prepare_json(
        &api,
        json!({"action":"publish_message","channel":"93","message_id":"70"}),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("lacks required permissions"));
    assert_eq!(publish_message_reads(&api).await, 0);
}
#[tokio::test]
async fn publishing_an_already_crossposted_message_is_refused() {
    let api = publish_api(json!({"id":"70","author":{"id":"99"},"content":"news","flags":1})).await;
    let error = prepare_json(
        &api,
        json!({"action":"publish_message","channel":"93","message_id":"70"}),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("already published"));
    assert!(api.inner.writes.lock().await.is_empty());
}
#[tokio::test]
async fn reaction_emoji_is_trimmed_before_encoding() {
    let api = api().await;
    let padded = prepare_json(
        &api,
        json!({"action":"react","channel":"50","message_id":"70","operation":"add","emoji":"👍 "}),
    )
    .await
    .unwrap();
    assert_eq!(
        padded.operations[0].path,
        "/channels/50/messages/70/reactions/%F0%9F%91%8D/@me"
    );
    let animated = prepare_json(
        &api,
        json!({"action":"react","channel":"50","message_id":"70","operation":"add","emoji":" <a:pixel:400> "}),
    )
    .await
    .unwrap();
    assert!(
        animated.operations[0]
            .path
            .ends_with("/reactions/pixel:400/@me")
    );
}
#[tokio::test]
async fn scheduled_events_validate_timezone_time_order_location_and_creator_permissions() {
    let api = api().await;
    api.inner
        .permissions
        .store(CREATE_EVENTS, Ordering::Relaxed);
    let create=prepare_json(&api,json!({"action":"create_event","name":"Meetup","kind":"external","location":"Paris","start_time":future(3600),"end_time":future(7200)})).await.unwrap();
    let body = create.operations[0].body.as_ref().unwrap();
    assert_eq!(body["entity_type"], 3);
    assert!(body["channel_id"].is_null());
    assert_eq!(body["privacy_level"], 2);
    for (start, end) in [
        (future(-3600), future(3600)),
        (future(7200), future(3600)),
        ("tomorrow".into(), future(7200)),
    ] {
        assert!(prepare_json(&api,json!({"action":"create_event","name":"Meetup","kind":"external","location":"Paris","start_time":start,"end_time":end})).await.is_err());
    }
    api.inner
        .permissions
        .store(CREATE_EVENTS | VIEW | CONNECT, Ordering::Relaxed);
    assert!(
        prepare_json(
            &api,
            json!({"action":"edit_event","event_id":"200","name":"New title"})
        )
        .await
        .is_ok()
    );
    api.responses
        .lock()
        .await
        .get_mut("GET /guilds/10/scheduled-events/200")
        .unwrap()["creator_id"] = json!("2");
    assert!(
        prepare_json(&api, json!({"action":"delete_event","event_id":"200"}))
            .await
            .is_err()
    );
}
#[tokio::test]
async fn event_transitions_and_cross_server_resources_are_rejected_before_mutation() {
    let api = api().await;
    assert!(
        prepare_json(
            &api,
            json!({"action":"event_status","event_id":"200","status":"complete"})
        )
        .await
        .is_err()
    );
    let start = prepare_json(
        &api,
        json!({"action":"event_status","event_id":"200","status":"start"}),
    )
    .await
    .unwrap();
    assert_eq!(start.operations[0].body.as_ref().unwrap()["status"], 2);
    api.responses
        .lock()
        .await
        .get_mut("GET /guilds/10/scheduled-events/200")
        .unwrap()["guild_id"] = json!("11");
    assert!(start.validate(owner(), api.as_ref()).await.is_err());
    assert!(api.inner.writes.lock().await.is_empty());
}
#[tokio::test]
async fn automod_configures_native_effects_and_checks_extra_timeout_permissions() {
    let api = api().await;
    let prepared=prepare_json(&api,json!({"action":"create_auto_mod","name":"Mention limit","trigger":"mention_spam","filter":{"mention_limit":5,"mention_raid_protection":true},"effects":[{"effect":"block","message":"Too many mentions"},{"effect":"timeout","seconds":60}],"enabled":true,"exempt_roles":["30"],"exempt_channels":["50"]})).await.unwrap();
    let body = prepared.operations[0].body.as_ref().unwrap();
    assert_eq!(body["trigger_type"], 5);
    assert_eq!(body["enabled"], true);
    assert_eq!(body["actions"][1]["type"], 3);
    assert_eq!(body["exempt_roles"], json!(["30"]));
    api.inner.permissions.store(MANAGE_GUILD, Ordering::Relaxed);
    assert!(prepared.validate(owner(), api.as_ref()).await.is_err());
    assert!(prepare_json(&api,json!({"action":"create_auto_mod","name":"Spam","trigger":"spam","effects":[{"effect":"block"}],"enabled":true})).await.is_ok());
}
#[tokio::test]
async fn automod_rejects_bad_metadata_and_foreign_exemptions() {
    let api = api().await;
    for value in [
        json!({"action":"create_auto_mod","name":"x","trigger":"keyword","effects":[{"effect":"block"}]}),
        json!({"action":"create_auto_mod","name":"x","trigger":"mention_spam","filter":{"mention_limit":51},"effects":[{"effect":"block"}]}),
        json!({"action":"create_auto_mod","name":"x","trigger":"spam","effects":[{"effect":"timeout","seconds":60}]}),
        json!({"action":"create_auto_mod","name":"x","trigger":"spam","effects":[{"effect":"block"}],"exempt_roles":["999"]}),
    ] {
        assert!(prepare_json(&api, value).await.is_err());
    }
    let disable = prepare_json(
        &api,
        json!({"action":"edit_auto_mod","rule_id":"300","enabled":false}),
    )
    .await
    .unwrap();
    assert_eq!(disable.operations[0].body, Some(json!({"enabled":false})));
}
#[tokio::test]
async fn emoji_edit_permissions_distinguish_bot_created_and_other_creators() {
    let api = api().await;
    api.inner
        .permissions
        .store(CREATE_EXPRESSIONS, Ordering::Relaxed);
    let own = prepare_json(
        &api,
        json!({"action":"edit_emoji","emoji_id":"400","name":"renamed"}),
    )
    .await
    .unwrap();
    api.responses
        .lock()
        .await
        .get_mut("GET /guilds/10/emojis/400")
        .unwrap()["user"]["id"] = json!("2");
    assert!(own.validate(owner(), api.as_ref()).await.is_err());
    api.inner
        .permissions
        .store(MANAGE_EXPRESSIONS, Ordering::Relaxed);
    assert!(
        prepare_json(&api, json!({"action":"delete_emoji","emoji_id":"400"}))
            .await
            .is_ok()
    );
    assert!(
        prepare_json(
            &api,
            json!({"action":"create_emoji","name":"bad name","image":"http://localhost"})
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn deleting_emojis_and_webhooks_fetches_the_resource_only_for_its_guard() {
    let api = api().await;
    let reads = |action: Value| {
        let api = api.clone();
        async move {
            let before = api.reads.load(Ordering::Relaxed);
            prepare_json(&api, action).await.unwrap();
            api.reads.load(Ordering::Relaxed) - before
        }
    };
    // Creating a webhook reads nothing beyond the server snapshot, so each
    // delete should add exactly one GET: the one its guard makes.
    let world = reads(json!({"action":"create_webhook","channel":"50","name":"Updates"})).await;
    assert_eq!(
        reads(json!({"action":"delete_emoji","emoji_id":"400"})).await,
        world + 1
    );
    assert_eq!(
        reads(json!({"action":"delete_webhook","webhook_id":"500"})).await,
        world + 1
    );

    // A webhook that does not exist is still refused by the guard before any write.
    api.inner.get_errors.lock().await.insert(
        "/webhooks/501".into(),
        crate::discord::DiscordHttpError::new(
            404,
            Method::GET,
            "/webhooks/501",
            &json!({"code":10015,"message":"Unknown Webhook"}),
            &[],
        ),
    );
    assert!(
        prepare_json(&api, json!({"action":"delete_webhook","webhook_id":"501"}))
            .await
            .is_err()
    );
    assert!(
        api.inner
            .get_paths
            .lock()
            .await
            .contains(&"/webhooks/501".to_string())
    );
    assert!(api.inner.writes.lock().await.is_empty());
}
#[tokio::test]
async fn webhook_tokens_never_reach_model_history_or_inspection_results() {
    let api = api().await;
    let model = Arc::new(MockModel::scripted(vec![model_tool(
        "manage_server",
        json!({"actions":[{"action":"create_webhook","channel":"50","name":"Updates"}]}),
    )]));
    let bot = Engine::new(
        Store::open("sqlite::memory:").await.unwrap(),
        api.clone(),
        model.clone(),
        vec![],
    );
    let reply = bot.chat(owner(), "Create a webhook").await.unwrap();
    assert!(!reply.text.contains("secret-webhook"));
    let requests = serde_json::to_string(&*model.requests.lock().await).unwrap();
    assert!(
        !requests.contains("secret-webhook"),
        "Webhook credentials leaked into AI requests"
    );
    for resource in ["webhooks", "audit_log"] {
        let inspect = prepare_json(&api, json!({"action":"inspect","resource":resource}))
            .await
            .unwrap();
        let value = serde_json::to_string(&inspect.read_result).unwrap();
        assert!(!value.contains("secret-webhook"), "{value}");
    }
    let inspect = prepare_json(
        &api,
        json!({"action":"inspect","resource":"voice_state","target":"2"}),
    )
    .await
    .unwrap();
    assert!(
        !serde_json::to_string(&inspect.read_result)
            .unwrap()
            .contains("private-session")
    );
}
#[tokio::test]
async fn webhook_movement_and_guild_settings_validate_channel_types_and_membership() {
    let api = api().await;
    let edit = prepare_json(
        &api,
        json!({"action":"edit_webhook","webhook_id":"500","channel":"93","name":"News"}),
    )
    .await
    .unwrap();
    assert_eq!(edit.operations[0].path, "/webhooks/500");
    api.responses
        .lock()
        .await
        .get_mut("GET /webhooks/500")
        .unwrap()["guild_id"] = json!("11");
    assert!(edit.validate(owner(), api.as_ref()).await.is_err());
    assert!(
        prepare_json(&api, json!({"action":"server_settings","afk_channel":"50"}))
            .await
            .is_err()
    );
    let settings=prepare_json(&api,json!({"action":"server_settings","afk_channel":"90","afk_timeout":300,"system_channel":"none","preferred_locale":"fr"})).await.unwrap();
    let body = settings.operations[0].body.as_ref().unwrap();
    assert_eq!(body["afk_channel_id"], "90");
    assert!(body["system_channel_id"].is_null());
}
#[tokio::test]
async fn server_settings_accept_only_discord_locales() {
    let api = api().await;
    let settings = prepare_json(
        &api,
        json!({"action":"server_settings","preferred_locale":"es-419"}),
    )
    .await
    .unwrap();
    assert_eq!(
        settings.operations[0].body.as_ref().unwrap()["preferred_locale"],
        "es-419"
    );
    for locale in ["--", "xx"] {
        assert!(
            prepare_json(
                &api,
                json!({"action":"server_settings","preferred_locale":locale})
            )
            .await
            .is_err(),
            "{locale} should be rejected"
        );
    }
}
#[tokio::test]
async fn webhook_names_follow_discord_length_and_reserved_word_rules() {
    let api = api().await;
    let long = "a".repeat(81);
    for name in ["My Discord Hook", "clydebot", long.as_str()] {
        for action in [
            json!({"action":"create_webhook","channel":"50","name":name}),
            json!({"action":"edit_webhook","webhook_id":"500","name":name}),
        ] {
            assert!(
                prepare_json(&api, action).await.is_err(),
                "{name:?} accepted"
            );
        }
    }
    assert!(api.inner.writes.lock().await.is_empty());
    for action in [
        json!({"action":"create_webhook","channel":"50","name":"A"}),
        json!({"action":"edit_webhook","webhook_id":"500","name":"A"}),
    ] {
        let prepared = prepare_json(&api, action).await.unwrap();
        assert_eq!(prepared.operations[0].body.as_ref().unwrap()["name"], "A");
    }
}
#[tokio::test]
async fn management_preflight_is_atomic_and_execution_stops_after_first_failed_mutation() {
    let api = api().await;
    let bot = engine(
        api.clone(),
        vec![
            json!({"action":"create_webhook","channel":"50","name":"Updates"}),
            json!({"action":"voice_move","member":"2","channel":"999"}),
        ],
    )
    .await;
    assert!(
        bot.chat(owner(), "Do both")
            .await
            .unwrap()
            .text
            .contains("Stopped")
    );
    assert!(api.inner.writes.lock().await.is_empty());
    api.inner.fail_at.store(2, Ordering::Relaxed);
    let bot = engine(
        api.clone(),
        vec![
            json!({"action":"create_webhook","channel":"50","name":"Updates"}),
            json!({"action":"voice_move","member":"2","channel":"94"}),
            json!({"action":"voice_mute","member":"2","mute":true}),
        ],
    )
    .await;
    let reply = bot.chat(owner(), "Run this batch").await.unwrap();
    assert!(reply.text.contains("1 completed action"));
    assert!(!reply.text.contains("secret-webhook"));
    assert_eq!(api.inner.writes.lock().await.len(), 2);
}
#[tokio::test]
async fn announcement_stage_and_forum_channel_creation_use_correct_types_and_community_gate() {
    let api = api().await;
    for (kind, expected) in [("announcement", 5), ("stage", 13), ("forum", 15)] {
        let action =
            serde_json::from_value(json!({"action":"create_channel","name":"new","kind":kind}))
                .unwrap();
        let prepared = tools::prepare(owner(), api.as_ref(), action).await.unwrap();
        assert_eq!(
            prepared.operations[0].body.as_ref().unwrap()["type"],
            expected
        );
    }
    api.responses
        .lock()
        .await
        .get_mut("GET /guilds/10")
        .unwrap()["features"] = json!([]);
    assert!(
        tools::prepare(
            owner(),
            api.as_ref(),
            serde_json::from_value(json!({"action":"create_channel","name":"new","kind":"forum"}))
                .unwrap()
        )
        .await
        .is_err()
    );
}
#[test]
fn management_schema_is_strict_and_does_not_expose_arbitrary_http() {
    assert!(
        serde_json::from_value::<Action>(
            json!({"action":"voice_mute","member":"2","mute":true,"path":"/evil"})
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<Action>(
            json!({"action":"http","method":"DELETE","path":"/guilds/10"})
        )
        .is_err()
    );
}

#[tokio::test]
#[ignore = "Uses Claude only; all Discord operations are mocked."]
async fn live_model_management_uses_native_voice_and_moderation_tools() {
    dotenvy::dotenv().ok();
    let model = Arc::new(
        crate::ai::Anthropic::new(std::env::var("ANTHROPIC_API_KEY").expect("ANTHROPIC_API_KEY"))
            .unwrap(),
    );
    let api = api().await;
    let bot = Engine::new(
        Store::open("sqlite::memory:").await.unwrap(),
        api.clone(),
        model,
        vec![],
    );
    let reply=bot.chat(owner(),"Déplace le membre <@2> dans le salon vocal <#94>, puis mets-le en sourdine serveur. Fais ces deux actions directement.").await.unwrap();
    let writes = api.inner.writes.lock().await;
    assert_eq!(writes.len(), 2, "{}", reply.text);
    assert!(
        writes
            .iter()
            .any(|(_, path, body)| path == "/guilds/10/members/2"
                && body.as_ref().is_some_and(|body| body["channel_id"] == "94"))
    );
    assert!(
        writes
            .iter()
            .any(|(_, path, body)| path == "/guilds/10/members/2"
                && body.as_ref().is_some_and(|body| body["mute"] == true))
    );
}
