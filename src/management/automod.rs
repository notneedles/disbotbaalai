use super::*;

pub(super) async fn prepare(
    p: &mut Prepared,
    w: &World,
    api: &dyn DiscordApi,
    action: Action,
) -> Result<()> {
    p.guards.push(Guard::Permission(None, MANAGE_GUILD));
    let guild = w.id;
    match action {
        Action::CreateAutoMod {
            name,
            trigger,
            filter,
            effects,
            enabled,
            exempt_roles,
            exempt_channels,
        } => {
            text(&name, 100, "AutoMod rule name")?;
            let trigger = match trigger {
                Trigger::Keyword => 1,
                Trigger::Spam => 3,
                Trigger::KeywordPreset => 4,
                Trigger::MentionSpam => 5,
            };
            let mut body = json!({"name":name,"event_type":1,"trigger_type":trigger,"enabled":enabled,"trigger_metadata":metadata(trigger,&filter)?,"actions":effects_body(p,w,trigger,&effects)?});
            exemptions(p, w, &mut body, Some(exempt_roles), Some(exempt_channels))?;
            write(
                p,
                Method::POST,
                format!("/guilds/{guild}/auto-moderation/rules"),
                Some(body),
                format!("Create AutoMod rule {name}; enabled={enabled}"),
            );
        }
        Action::EditAutoMod {
            rule_id,
            name,
            enabled,
            filter,
            effects,
            exempt_roles,
            exempt_channels,
        } => {
            let id = discord::parse_id(&rule_id)?;
            let current = entity(w, api, Entity::AutoMod, id).await?;
            guard(
                p,
                ExtendedGuard::Entity {
                    kind: Entity::AutoMod,
                    id,
                },
            );
            let trigger = current["trigger_type"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("AutoMod trigger type is missing."))?;
            let mut body = json!({});
            if let Some(name) = name {
                text(&name, 100, "AutoMod rule name")?;
                body["name"] = json!(name);
            }
            if let Some(enabled) = enabled {
                body["enabled"] = json!(enabled);
            }
            if let Some(filter) = filter {
                body["trigger_metadata"] = metadata(trigger, &filter)?;
            }
            if let Some(effects) = effects {
                body["actions"] = effects_body(p, w, trigger, &effects)?;
            }
            exemptions(p, w, &mut body, exempt_roles, exempt_channels)?;
            ensure!(
                body.as_object().is_some_and(|body| !body.is_empty()),
                "Specify an AutoMod change."
            );
            write(
                p,
                Method::PATCH,
                format!("/guilds/{guild}/auto-moderation/rules/{id}"),
                Some(body),
                format!("Edit AutoMod rule {id}"),
            );
        }
        Action::DeleteAutoMod { rule_id } => {
            let id = discord::parse_id(&rule_id)?;
            entity(w, api, Entity::AutoMod, id).await?;
            guard(
                p,
                ExtendedGuard::Entity {
                    kind: Entity::AutoMod,
                    id,
                },
            );
            write(
                p,
                Method::DELETE,
                format!("/guilds/{guild}/auto-moderation/rules/{id}"),
                None,
                format!("Delete AutoMod rule {id}"),
            );
        }
        _ => bail!("Expected an AutoMod action."),
    }
    Ok(())
}
fn metadata(trigger: u64, filter: &Filter) -> Result<Value> {
    let mut body = json!({});
    match trigger {
        1 => {
            ensure!(
                filter.keywords.len() <= 1000 && filter.regex.len() <= 10,
                "AutoMod supports at most 1000 keywords and 10 regex patterns."
            );
            ensure!(
                !filter.keywords.is_empty() || !filter.regex.is_empty(),
                "A keyword rule needs keywords or regex patterns."
            );
            ensure!(
                filter.presets.is_empty()
                    && filter.mention_limit.is_none()
                    && filter.mention_raid_protection.is_none(),
                "Keyword rules do not accept mention/preset options."
            );
            for value in &filter.keywords {
                text(value, 60, "Keyword")?;
            }
            for value in &filter.regex {
                text(value, 260, "Regex pattern")?;
            }
            body["keyword_filter"] = json!(filter.keywords);
            body["regex_patterns"] = json!(filter.regex);
        }
        4 => {
            ensure!(
                !filter.presets.is_empty() && filter.presets.len() <= 3,
                "Select one to three keyword presets."
            );
            ensure!(
                filter.keywords.is_empty()
                    && filter.regex.is_empty()
                    && filter.mention_limit.is_none()
                    && filter.mention_raid_protection.is_none(),
                "Preset rules do not accept keyword/regex/mention options."
            );
            body["presets"] = json!(
                filter
                    .presets
                    .iter()
                    .map(|preset| match preset {
                        Preset::Profanity => 1,
                        Preset::SexualContent => 2,
                        Preset::Slurs => 3,
                    })
                    .collect::<Vec<_>>()
            );
        }
        5 => {
            ensure!(
                filter.keywords.is_empty()
                    && filter.regex.is_empty()
                    && filter.presets.is_empty()
                    && filter.allow_list.is_empty(),
                "Mention rules do not accept keyword/preset filters."
            );
            let limit = filter
                .mention_limit
                .ok_or_else(|| anyhow::anyhow!("Specify mention_limit for a mention-spam rule."))?;
            ensure!((1..=50).contains(&limit), "Mention limit must be 1–50.");
            body["mention_total_limit"] = json!(limit);
            if let Some(enabled) = filter.mention_raid_protection {
                body["mention_raid_protection_enabled"] = json!(enabled);
            }
        }
        3 => ensure!(
            filter.keywords.is_empty()
                && filter.regex.is_empty()
                && filter.presets.is_empty()
                && filter.allow_list.is_empty()
                && filter.mention_limit.is_none()
                && filter.mention_raid_protection.is_none(),
            "Spam triggers do not accept custom metadata."
        ),
        _ => bail!(
            "Editing this AutoMod trigger's metadata is not supported; its name/enabled flag can still be changed."
        ),
    }
    if matches!(trigger, 1 | 4) {
        let max = if trigger == 1 { 100 } else { 1000 };
        ensure!(
            filter.allow_list.len() <= max,
            "Too many allow-list entries."
        );
        for value in &filter.allow_list {
            text(value, 60, "Allow-list entry")?;
        }
        body["allow_list"] = json!(filter.allow_list);
    }
    Ok(body)
}
fn effects_body(p: &mut Prepared, w: &World, trigger: u64, effects: &[Effect]) -> Result<Value> {
    ensure!(
        !effects.is_empty() && effects.len() <= 3,
        "Use one to three AutoMod effects."
    );
    let mut seen = Vec::new();
    let mut output = Vec::new();
    for effect in effects {
        let (kind, metadata) = match effect {
            Effect::Block { message } => {
                let mut metadata = json!({});
                if let Some(message) = message {
                    text(message, 150, "Block message")?;
                    metadata["custom_message"] = json!(message);
                }
                (1, metadata)
            }
            Effect::Alert { channel } => {
                let channel = w.channel_id(channel)?;
                ensure!(
                    matches!(w.channel(channel)?["type"].as_u64(), Some(0 | 5)),
                    "AutoMod alerts require a text/news channel."
                );
                p.guards.push(Guard::Permission(Some(channel), VIEW | SEND));
                (2, json!({"channel_id":channel.to_string()}))
            }
            Effect::Timeout { seconds } => {
                ensure!(
                    matches!(trigger, 1 | 5),
                    "Timeout effects require keyword or mention-spam triggers."
                );
                ensure!(
                    (1..=2419200).contains(seconds),
                    "AutoMod timeout must be 1 second to 28 days."
                );
                p.guards.push(Guard::Permission(None, MODERATE));
                (3, json!({"duration_seconds":seconds}))
            }
        };
        ensure!(
            !seen.contains(&kind),
            "AutoMod effect types must not be duplicated."
        );
        seen.push(kind);
        output.push(json!({"type":kind,"metadata":metadata}));
    }
    Ok(json!(output))
}
fn exemptions(
    p: &mut Prepared,
    w: &World,
    body: &mut Value,
    roles: Option<Vec<String>>,
    channels: Option<Vec<String>>,
) -> Result<()> {
    if let Some(roles) = roles {
        ensure!(roles.len() <= 20, "At most 20 roles may be exempt.");
        let roles = roles
            .iter()
            .map(|role| w.role_id(role))
            .collect::<Result<Vec<_>>>()?;
        for role in &roles {
            guard(p, ExtendedGuard::Role(*role));
        }
        body["exempt_roles"] = json!(roles.iter().map(u64::to_string).collect::<Vec<_>>());
    }
    if let Some(channels) = channels {
        ensure!(channels.len() <= 50, "At most 50 channels may be exempt.");
        let channels = channels
            .iter()
            .map(|channel| w.channel_id(channel))
            .collect::<Result<Vec<_>>>()?;
        for channel in &channels {
            guard(p, ExtendedGuard::Channel(*channel));
        }
        body["exempt_channels"] = json!(channels.iter().map(u64::to_string).collect::<Vec<_>>());
    }
    Ok(())
}
