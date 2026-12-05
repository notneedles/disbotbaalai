use super::*;
use poise::serenity_prelude::Timestamp;

pub(super) fn permissions(w: &World, event: &Value, create: bool) -> Result<()> {
    let channel = event["channel_id"]
        .as_str()
        .map(discord::parse_id)
        .transpose()?;
    let kind = event["entity_type"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("Event has no entity type."))?;
    let scope = if kind == 3 {
        None
    } else {
        Some(channel.ok_or_else(|| anyhow::anyhow!("Voice/Stage event has no channel."))?)
    };
    let bits = w.permissions(scope)?;
    let permission = if create
        || (event["creator_id"].as_str() == Some(w.bot.to_string().as_str())
            && bits & CREATE_EVENTS != 0)
    {
        CREATE_EVENTS
    } else {
        MANAGE_EVENTS
    };
    let extra = match kind {
        1 => MANAGE_CHANNELS | MUTE | MOVE,
        2 => VIEW | CONNECT,
        3 => 0,
        _ => bail!("Unknown scheduled event type."),
    };
    w.require(scope, permission | extra)
}
pub(super) async fn prepare(
    p: &mut Prepared,
    w: &World,
    api: &dyn DiscordApi,
    action: Action,
) -> Result<()> {
    let guild = w.id;
    match action {
        Action::CreateEvent {
            name,
            description,
            kind,
            channel,
            location,
            start_time,
            end_time,
        } => {
            text(&name, 100, "Event name")?;
            let start = time(&start_time)?;
            ensure!(
                start > Timestamp::now(),
                "Event start must be in the future; include an explicit timezone."
            );
            let end = end_time.as_deref().map(time).transpose()?;
            if let Some(end) = end {
                ensure!(end > start, "Event end must be later than its start.");
            }
            let mut body =
                json!({"name":name,"privacy_level":2,"scheduled_start_time":start.to_string()});
            let (kind, channel) = match kind {
                EventKind::External => {
                    ensure!(
                        channel.is_none(),
                        "External events cannot use a voice channel."
                    );
                    let location = required(&location, "external event location")?;
                    text(location, 100, "Event location")?;
                    ensure!(end.is_some(), "External events require an end time.");
                    body["entity_metadata"] = json!({"location":location});
                    (3, None)
                }
                EventKind::Voice | EventKind::Stage => {
                    ensure!(
                        location.is_none(),
                        "Voice/Stage events do not use an external location."
                    );
                    let channel = w.channel_id(required(&channel, "event voice/Stage channel")?)?;
                    let kind = if matches!(kind, EventKind::Voice) {
                        2
                    } else {
                        1
                    };
                    ensure!(
                        w.channel(channel)?["type"] == if kind == 2 { 2 } else { 13 },
                        "Event channel has the wrong type."
                    );
                    (kind, Some(channel))
                }
            };
            body["entity_type"] = json!(kind);
            body["channel_id"] = json!(channel.map(|id| id.to_string()));
            if let Some(end) = end {
                body["scheduled_end_time"] = json!(end.to_string());
            }
            description_field(&mut body, description)?;
            permissions(w, &body, true)?;
            let extra = if kind == 1 {
                MANAGE_CHANNELS | MUTE | MOVE
            } else if kind == 2 {
                VIEW | CONNECT
            } else {
                0
            };
            p.guards
                .push(Guard::Permission(channel, CREATE_EVENTS | extra));
            write(
                p,
                Method::POST,
                format!("/guilds/{guild}/scheduled-events"),
                Some(body),
                format!("Create scheduled event {name}"),
            );
        }
        Action::EditEvent {
            event_id,
            name,
            description,
            start_time,
            end_time,
            location,
        } => {
            let id = discord::parse_id(&event_id)?;
            let current = entity(w, api, Entity::Event, id).await?;
            permissions(w, &current, false)?;
            guard(p, ExtendedGuard::EventPermission { id });
            let mut body = json!({});
            if let Some(name) = name {
                text(&name, 100, "Event name")?;
                body["name"] = json!(name);
            }
            description_field(&mut body, description)?;
            let start = if let Some(start) = start_time {
                let start = time(&start)?;
                ensure!(
                    start > Timestamp::now(),
                    "New event start must be in the future."
                );
                body["scheduled_start_time"] = json!(start.to_string());
                start
            } else {
                time(
                    current["scheduled_start_time"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("Event start is missing."))?,
                )?
            };
            if let Some(end) = end_time {
                let end = time(&end)?;
                ensure!(end > start, "Event end must be later than start.");
                body["scheduled_end_time"] = json!(end.to_string());
            } else if body.get("scheduled_start_time").is_some()
                && let Some(end) = current["scheduled_end_time"].as_str()
            {
                ensure!(
                    time(end)? > start,
                    "The existing end precedes the new start; provide a new end too."
                );
            }
            if let Some(location) = location {
                ensure!(
                    current["entity_type"] == 3,
                    "Only external events have a location."
                );
                text(&location, 100, "Event location")?;
                body["entity_metadata"] = json!({"location":location});
            }
            ensure!(
                body.as_object().is_some_and(|body| !body.is_empty()),
                "Specify an event change."
            );
            write(
                p,
                Method::PATCH,
                format!("/guilds/{guild}/scheduled-events/{id}"),
                Some(body),
                format!("Edit scheduled event {id}"),
            );
        }
        Action::EventStatus { event_id, status } => {
            let id = discord::parse_id(&event_id)?;
            let current = entity(w, api, Entity::Event, id).await?;
            permissions(w, &current, false)?;
            guard(p, ExtendedGuard::EventPermission { id });
            let next = match status {
                EventState::Start => 2,
                EventState::Complete => 3,
                EventState::Cancel => 4,
            };
            ensure!(
                matches!(
                    (current["status"].as_u64(), next),
                    (Some(1), 2 | 4) | (Some(2), 3)
                ),
                "Invalid event transition: scheduled events can start/cancel, active events can complete."
            );
            write(
                p,
                Method::PATCH,
                format!("/guilds/{guild}/scheduled-events/{id}"),
                Some(json!({"status":next})),
                format!("{status:?} scheduled event {id}"),
            );
        }
        Action::DeleteEvent { event_id } => {
            let id = discord::parse_id(&event_id)?;
            let current = entity(w, api, Entity::Event, id).await?;
            permissions(w, &current, false)?;
            guard(p, ExtendedGuard::EventPermission { id });
            write(
                p,
                Method::DELETE,
                format!("/guilds/{guild}/scheduled-events/{id}"),
                None,
                format!("Delete scheduled event {id}"),
            );
        }
        _ => bail!("Expected an event action."),
    }
    Ok(())
}
fn time(value: &str) -> Result<Timestamp> {
    Timestamp::parse(value).map_err(|_| {
        anyhow::anyhow!("Use ISO8601 timestamps with a UTC offset, e.g. 2027-01-02T19:00:00+01:00.")
    })
}
fn description_field(body: &mut Value, description: Option<String>) -> Result<()> {
    if let Some(description) = description {
        ensure!(
            description.chars().count() <= 1000,
            "Event description must be at most 1000 characters."
        );
        body["description"] = if description.is_empty() {
            Value::Null
        } else {
            json!(description)
        };
    }
    Ok(())
}
