use anyhow::{Result, ensure};
use serde_json::{Map, Value, json};

/// Read-only requests can safely narrow an AI-supplied page size to Discord's range.
pub(crate) fn limit(requested: Option<u8>) -> u8 {
    requested.unwrap_or(25).clamp(1, 100)
}

/// Keep inventory pages structured and below the enclosing tool-result budget.
pub(crate) fn page(
    mut values: Vec<Value>,
    target: Option<&str>,
    limit: u8,
    offset: usize,
    fields: Option<&[String]>,
    channels: bool,
) -> Result<Value> {
    if let Some(target) = target {
        let id = crate::discord::resolve(&values, target)?.to_string();
        values.retain(|value| value["id"].as_str() == Some(id.as_str()));
    }
    if let Some(fields) = fields {
        ensure!(
            !fields.is_empty()
                && fields.len() <= 25
                && fields
                    .iter()
                    .all(|field| !field.is_empty() && field.len() <= 64),
            "Specify 1–25 inventory field names of at most 64 bytes."
        );
    }
    let total = values.len();
    ensure!(
        offset <= total,
        "Inventory offset exceeds the result count."
    );
    let channel_fields = [
        "id",
        "name",
        "type",
        "parent_id",
        "position",
        "nsfw",
        "flags",
    ];
    let role_fields = [
        "id",
        "name",
        "position",
        "permissions",
        "managed",
        "mentionable",
        "hoist",
        "color",
        "colors",
    ];
    let mut items = Vec::new();
    let mut bytes = 0;
    let mut next = offset;
    for value in values.into_iter().skip(offset).take(usize::from(limit)) {
        let keys = fields
            .map(|fields| fields.iter().map(String::as_str).collect::<Vec<_>>())
            .or_else(|| {
                target.is_none().then(|| {
                    if channels {
                        channel_fields.as_slice()
                    } else {
                        role_fields.as_slice()
                    }
                    .to_vec()
                })
            });
        let mut item = if let Some(keys) = keys {
            let mut output = Map::new();
            for key in std::iter::once("id").chain(keys) {
                if let Some(value) = value.get(key) {
                    output.insert(key.into(), value.clone());
                }
            }
            Value::Object(output)
        } else {
            value.clone()
        };
        let mut size = serde_json::to_vec(&item)?.len();
        if size > 20000 {
            item = json!({"id":value["id"],"requires_fields":true,"available_fields":value.as_object().map(|object|object.keys().collect::<Vec<_>>()),"notice":"Request this exact target with a smaller fields list to retrieve complete details."});
            size = serde_json::to_vec(&item)?.len();
        }
        if !items.is_empty() && bytes + size > 20000 {
            break;
        }
        bytes += size;
        items.push(item);
        next += 1;
    }
    Ok(
        json!({"items":items,"total":total,"offset":offset,"next_offset":(next<total).then_some(next),"notice":"Use next_offset for subsequent pages. Set target to an exact ID/name for full details, or fields to select properties. Request one inventory page per tool call."}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn large_inventories_are_structured_pageable_and_targetable() {
        let values=(1..=180).map(|id|json!({"id":id.to_string(),"name":format!("room-{id}"),"type":0,"topic":"x".repeat(1500),"permission_overwrites":[],"parent_id":null})).collect::<Vec<_>>();
        let mut offset = 0;
        let mut ids = Vec::new();
        loop {
            let page = page(values.clone(), None, 25, offset, None, true).unwrap();
            assert!(serde_json::to_vec(&page).unwrap().len() < 24000);
            ids.extend(
                page["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|value| value["id"].as_str().unwrap().to_owned()),
            );
            if let Some(next) = page["next_offset"].as_u64() {
                offset = next as usize;
            } else {
                break;
            }
        }
        assert_eq!(ids, (1..=180).map(|id| id.to_string()).collect::<Vec<_>>());
        let target = page(
            values,
            Some("room-180"),
            25,
            0,
            Some(&["id".into(), "topic".into()]),
            true,
        )
        .unwrap();
        assert_eq!(target["items"][0]["id"], "180");
        assert_eq!(target["items"][0]["topic"].as_str().unwrap().len(), 1500);
    }
    #[test]
    fn large_role_pages_and_single_large_details_keep_retrieval_metadata() {
        let values=(1..=100).map(|id|json!({"id":id.to_string(),"name":"é".repeat(100),"permissions":"18446744073709551615","position":id,"managed":false})).collect::<Vec<_>>();
        let roles = page(values, None, 100, 0, None, false).unwrap();
        assert!(roles["next_offset"].as_u64().unwrap() < 100);
        assert!(serde_json::to_vec(&roles).unwrap().len() < 24000);
        let value =
            json!({"id":"1","name":"large","topic":"x".repeat(15000),"other":"y".repeat(15000)});
        let detail = page(vec![value.clone()], Some("1"), 25, 0, None, true).unwrap();
        assert_eq!(detail["items"][0]["requires_fields"], true);
        let narrowed = page(vec![value], Some("1"), 25, 0, Some(&["topic".into()]), true).unwrap();
        assert_eq!(narrowed["items"][0]["topic"].as_str().unwrap().len(), 15000);
    }
}
