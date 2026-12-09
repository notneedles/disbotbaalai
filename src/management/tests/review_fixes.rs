use super::*;

#[tokio::test]
async fn archived_thread_edits_unarchive_then_restore_the_requested_final_state() {
    let api = api().await;
    api.responses
        .lock()
        .await
        .get_mut("GET /channels/80")
        .unwrap()["thread_metadata"]["archived"] = json!(true);
    let prepared = prepare_json(
        &api,
        json!({"action":"edit_thread","thread_id":"80","name":"Renamed","locked":true}),
    )
    .await
    .unwrap();
    assert_eq!(prepared.operations.len(), 2);
    assert_eq!(
        prepared.operations[0].body.as_ref().unwrap()["archived"],
        false
    );
    assert_eq!(
        prepared.operations[0].body.as_ref().unwrap()["name"],
        "Renamed"
    );
    assert_eq!(prepared.operations[1].body, Some(json!({"archived":true})));
    prepared.validate(owner(), api.as_ref()).await.unwrap();
    tools::execute_operations(&prepared, api.as_ref())
        .await
        .unwrap();
    assert_eq!(api.inner.writes.lock().await.len(), 2);
    let open = prepare_json(
        &api,
        json!({"action":"edit_thread","thread_id":"80","name":"Open","archived":false}),
    )
    .await
    .unwrap();
    assert_eq!(open.operations.len(), 1);
    let unchanged = prepare_json(
        &api,
        json!({"action":"edit_thread","thread_id":"80","archived":true}),
    )
    .await
    .unwrap();
    assert!(unchanged.operations.is_empty());
    api.responses
        .lock()
        .await
        .get_mut("GET /channels/80")
        .unwrap()["thread_metadata"]["archived"] = json!(false);
    assert!(prepared.validate(owner(), api.as_ref()).await.is_err());
}

#[tokio::test]
async fn thread_edits_run_through_jobs_without_a_channel_snapshot() {
    let api = api().await;
    let prepared = prepare_json(
        &api,
        json!({"action":"edit_thread","thread_id":"80","name":"Renamed"}),
    )
    .await
    .unwrap();
    let jobs = crate::jobs::JobService::new(
        Store::open("sqlite::memory:").await.unwrap(),
        api.clone(),
        vec![],
    );
    let result = jobs
        .execute_prepared(owner(), vec![prepared])
        .await
        .unwrap();
    assert_eq!(result[0]["status"], "success", "{result:?}");
    let writes = api.inner.writes.lock().await;
    assert_eq!(writes.len(), 1);
    assert!(format!("{:?}", writes[0]).contains("/channels/80"));
}
