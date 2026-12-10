use super::*;

/// https://discord.com/developers/docs/reference#locales
const DISCORD_LOCALES: [&str; 32] = [
    "id", "da", "de", "en-GB", "en-US", "es-ES", "es-419", "fr", "hr", "it", "lt", "hu", "nl",
    "no", "pl", "pt-BR", "ro", "fi", "sv-SE", "vi", "tr", "cs", "el", "bg", "ru", "uk", "hi", "th",
    "zh-CN", "ja", "zh-TW", "ko",
];

pub(super) async fn prepare(
    p: &mut Prepared,
    w: &World,
    api: &dyn DiscordApi,
    actor: Actor,
    action: Action,
) -> Result<()> {
    let guild = w.id;
    match action {
        Action::CloneChannel {
            channel,
            name,
            parent,
        } => {
            text(&name, 100, "Channel name")?;
            let channel = w.channel_id(&channel)?;
            let source = w.channel(channel)?;
            let kind = source["type"].as_u64().unwrap_or(u64::MAX);
            ensure!(
                matches!(kind, 0 | 2 | 4 | 5 | 13 | 15),
                "This channel type cannot be cloned."
            );
            p.guards.push(Guard::Permission(
                Some(channel),
                VIEW | MANAGE_CHANNELS | MANAGE_ROLES,
            ));
            let mut body = json!({"name":name,"type":kind});
            let fields: &[&str] = match kind {
                2 | 13 => &["bitrate", "user_limit", "rtc_region", "video_quality_mode"],
                0 | 5 => &[
                    "topic",
                    "nsfw",
                    "rate_limit_per_user",
                    "default_auto_archive_duration",
                ],
                15 => &[
                    "topic",
                    "nsfw",
                    "rate_limit_per_user",
                    "default_auto_archive_duration",
                    "default_thread_rate_limit_per_user",
                    "default_reaction_emoji",
                    "default_sort_order",
                    "default_forum_layout",
                ],
                _ => &[],
            };
            for field in fields {
                if let Some(value) = source.get(*field) {
                    body[*field] = value.clone();
                }
            }
            if kind == 15 {
                body["available_tags"] = json!(
                    source["available_tags"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|tag| {
                            let mut tag = tag.clone();
                            if let Some(tag) = tag.as_object_mut() {
                                tag.remove("id");
                            }
                            tag
                        })
                        .collect::<Vec<_>>()
                );
            }
            let mut overwrites = source["permission_overwrites"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let dropped = validate_overwrites(p, w, api, None, &mut overwrites).await?;
            body["permission_overwrites"] = json!(overwrites);
            let parent = if let Some(parent) = parent {
                Some(w.channel_id(&parent)?)
            } else {
                source["parent_id"]
                    .as_str()
                    .map(discord::parse_id)
                    .transpose()?
            };
            if let Some(parent) = parent {
                ensure!(
                    kind != 4 && w.channel(parent)?["type"] == 4,
                    "Only non-category channels can be placed under a category."
                );
                p.guards
                    .push(Guard::Permission(Some(parent), VIEW | MANAGE_CHANNELS));
                body["parent_id"] = json!(parent.to_string());
            }
            write(
                p,
                Method::POST,
                format!("/guilds/{guild}/channels"),
                Some(body),
                format!(
                    "Clone channel {channel} as {name}; no messages or children copied{}",
                    departed(dropped)
                ),
            );
        }
        Action::ChannelAccess {
            channel,
            role,
            mode,
        } => {
            let channel = w.channel_id(&channel)?;
            let role = role
                .map(|role| w.role_id(&role))
                .transpose()?
                .unwrap_or(guild);
            guard(p, ExtendedGuard::Role(role));
            p.guards
                .push(Guard::Permission(Some(channel), VIEW | MANAGE_ROLES));
            let kind = w.channel(channel)?["type"].as_u64();
            let mask = if matches!(kind, Some(2 | 13)) {
                CONNECT
            } else {
                SEND | SEND_THREADS | PUBLIC_THREADS | PRIVATE_THREADS
            };
            let old = overwrite(w.channel(channel)?, role)?;
            let (allow, deny) = old.unwrap_or((0, 0));
            let (allow, deny) = match mode {
                Access::Lock => (allow & !mask, deny | mask),
                Access::Unlock => (allow | mask, deny & !mask),
                Access::Inherit => (allow & !mask, deny & !mask),
            };
            guard(p, ExtendedGuard::Overwrite { channel, role, old });
            p.guards.push(Guard::Grant(mask));
            let summary = format!(
                "{mode:?} access for role {role} in channel {channel}; preserve unrelated permission bits"
            );
            if (allow, deny) != (0, 0) {
                write(
                    p,
                    Method::PUT,
                    format!("/channels/{channel}/permissions/{role}"),
                    Some(json!({"type":0,"allow":allow.to_string(),"deny":deny.to_string()})),
                    summary,
                );
            } else if old.is_some() {
                // An overwrite with nothing allowed or denied is an empty entry
                // that Discord still lists, so remove it instead.
                write(
                    p,
                    Method::DELETE,
                    format!("/channels/{channel}/permissions/{role}"),
                    None,
                    summary,
                );
            } else {
                p.summary = format!("Role {role} already inherits access in channel {channel}");
            }
        }
        Action::SyncPermissions { channel } => {
            let channel = w.channel_id(&channel)?;
            let source = w.channel(channel)?;
            ensure!(
                !source["parent_id"].is_null(),
                "This channel has no category to sync with."
            );
            let parent = snowflake(source, "parent_id")?;
            ensure!(
                w.channel(parent)?["type"] == 4,
                "This channel has no category to sync with."
            );
            p.guards.extend([
                Guard::Permission(Some(channel), VIEW | MANAGE_CHANNELS | MANAGE_ROLES),
                Guard::Permission(Some(parent), VIEW | MANAGE_ROLES),
            ]);
            let mut overwrites = w.channel(parent)?["permission_overwrites"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let dropped = validate_overwrites(p, w, api, Some(channel), &mut overwrites).await?;
            guard(
                p,
                ExtendedGuard::Settings {
                    channel: parent,
                    field: "permission_overwrites".into(),
                    old: w.channel(parent)?["permission_overwrites"].clone(),
                },
            );
            guard(
                p,
                ExtendedGuard::Settings {
                    channel,
                    field: "parent_id".into(),
                    old: source["parent_id"].clone(),
                },
            );
            guard(
                p,
                ExtendedGuard::Settings {
                    channel,
                    field: "permission_overwrites".into(),
                    old: source["permission_overwrites"].clone(),
                },
            );
            write(
                p,
                Method::PATCH,
                format!("/channels/{channel}"),
                Some(json!({"permission_overwrites":overwrites})),
                format!(
                    "Sync channel {channel} overwrites with category {parent}{}",
                    departed(dropped)
                ),
            );
        }
        Action::VoiceMove {
            member: target,
            channel,
        } => {
            let member = resolve_member(p, w, api, actor, &target).await?;
            guard(
                p,
                ExtendedGuard::Voice {
                    member,
                    permission: MOVE,
                    stage: false,
                },
            );
            let destination = channel.map(|channel| w.channel_id(&channel)).transpose()?;
            if let Some(channel) = destination {
                ensure!(
                    matches!(w.channel(channel)?["type"].as_u64(), Some(2 | 13)),
                    "Destination must be a voice or Stage channel."
                );
                p.guards
                    .push(Guard::Permission(Some(channel), VIEW | CONNECT | MOVE));
            }
            write(
                p,
                Method::PATCH,
                format!("/guilds/{guild}/members/{member}"),
                Some(json!({"channel_id":destination.map(|id|id.to_string())})),
                format!("Move/disconnect member {member}; destination {destination:?}"),
            );
        }
        Action::VoiceMute {
            member: target,
            mute,
        } => {
            let member = resolve_member(p, w, api, actor, &target).await?;
            guard(
                p,
                ExtendedGuard::Voice {
                    member,
                    permission: MUTE,
                    stage: false,
                },
            );
            write(
                p,
                Method::PATCH,
                format!("/guilds/{guild}/members/{member}"),
                Some(json!({"mute":mute})),
                format!("Set server voice mute={mute} for member {member}"),
            );
        }
        Action::VoiceDeafen {
            member: target,
            deaf,
        } => {
            let member = resolve_member(p, w, api, actor, &target).await?;
            guard(
                p,
                ExtendedGuard::Voice {
                    member,
                    permission: DEAFEN,
                    stage: false,
                },
            );
            write(
                p,
                Method::PATCH,
                format!("/guilds/{guild}/members/{member}"),
                Some(json!({"deaf":deaf})),
                format!("Set server voice deaf={deaf} for member {member}"),
            );
        }
        Action::VoiceStatus { channel, status } => {
            let channel = w.channel_id(&channel)?;
            ensure!(
                w.channel(channel)?["type"] == 2,
                "A voice channel is required."
            );
            if let Some(status) = &status {
                ensure!(
                    status.chars().count() <= 500,
                    "Voice status must be at most 500 characters."
                );
            }
            guard(p, ExtendedGuard::VoiceStatus(channel));
            write(
                p,
                Method::PUT,
                format!("/channels/{channel}/voice-status"),
                Some(json!({"status":status})),
                format!("Set voice status of channel {channel}"),
            );
        }
        Action::StageSpeaker {
            member: target,
            suppress,
        } => {
            let member = resolve_member(p, w, api, actor, &target).await?;
            let state = voice(w, api, member).await?;
            let channel = snowflake(&state, "channel_id")?;
            guard(
                p,
                ExtendedGuard::Voice {
                    member,
                    permission: if member == w.bot && suppress { 0 } else { MUTE },
                    stage: true,
                },
            );
            write(
                p,
                Method::PATCH,
                format!(
                    "/guilds/{guild}/voice-states/{}",
                    if member == w.bot {
                        "@me".into()
                    } else {
                        member.to_string()
                    }
                ),
                Some(json!({"channel_id":channel.to_string(),"suppress":suppress})),
                format!("Set Stage audience/speaker state suppress={suppress} for {member}"),
            );
        }
        Action::StageSession {
            channel,
            operation,
            topic,
        } => {
            let channel = w.channel_id(&channel)?;
            ensure!(
                w.channel(channel)?["type"] == 13,
                "A Stage channel is required."
            );
            p.guards.push(Guard::Permission(
                Some(channel),
                VIEW | MANAGE_CHANNELS | MUTE | MOVE,
            ));
            let (method, path, body) = match operation {
                StageOperation::Create => {
                    let topic = required(&topic, "Stage topic")?;
                    text(topic, 120, "Stage topic")?;
                    (
                        Method::POST,
                        "/stage-instances".into(),
                        Some(
                            json!({"channel_id":channel.to_string(),"topic":topic,"privacy_level":2,"send_start_notification":false}),
                        ),
                    )
                }
                StageOperation::Edit => {
                    let topic = required(&topic, "Stage topic")?;
                    text(topic, 120, "Stage topic")?;
                    guard(
                        p,
                        ExtendedGuard::Entity {
                            kind: Entity::Stage,
                            id: channel,
                        },
                    );
                    (
                        Method::PATCH,
                        format!("/stage-instances/{channel}"),
                        Some(json!({"topic":topic})),
                    )
                }
                StageOperation::End => {
                    guard(
                        p,
                        ExtendedGuard::Entity {
                            kind: Entity::Stage,
                            id: channel,
                        },
                    );
                    (Method::DELETE, format!("/stage-instances/{channel}"), None)
                }
            };
            write(
                p,
                method,
                path,
                body,
                format!("{operation:?} Stage session in channel {channel}"),
            );
        }
        Action::CreateThread {
            channel,
            name,
            message_id,
            private,
            archive_minutes,
        } => {
            let channel = w.channel_id(&channel)?;
            text(&name, 100, "Thread name")?;
            let kind = w.channel(channel)?["type"].as_u64();
            ensure!(
                matches!(kind, Some(0 | 5)),
                "Use forum_post for forum channels; ordinary threads require a text/news parent."
            );
            ensure!(
                !private || (kind == Some(0) && message_id.is_none()),
                "Private threads require a text parent and cannot start from a message."
            );
            ensure!(
                kind != Some(5) || message_id.is_some(),
                "Announcement threads must start from an existing message."
            );
            p.guards.push(Guard::Permission(
                Some(channel),
                VIEW | if private {
                    PRIVATE_THREADS
                } else {
                    PUBLIC_THREADS
                },
            ));
            let mut body = json!({"name":name});
            archive(&mut body, archive_minutes)?;
            let path = if let Some(message) = message_id {
                let message = discord::parse_id(&message)?;
                p.guards.push(Guard::Message(channel, message, false));
                format!("/channels/{channel}/messages/{message}/threads")
            } else {
                body["type"] = json!(if private { 12 } else { 11 });
                body["invitable"] = json!(false);
                format!("/channels/{channel}/threads")
            };
            write(
                p,
                Method::POST,
                path,
                Some(body),
                format!(
                    "Create {} thread {name} in channel {channel}",
                    if private { "private" } else { "public" }
                ),
            );
        }
        Action::EditThread {
            thread_id,
            name,
            archived,
            locked,
            slowmode,
            archive_minutes,
            pinned,
            tags,
        } => {
            let id = discord::parse_id(&thread_id)?;
            let current = thread(w, api, id).await?;
            let parent = snowflake(&current, "parent_id")?;
            p.guards
                .push(Guard::Permission(Some(parent), VIEW | MANAGE_THREADS));
            let was_archived = current["thread_metadata"]["archived"]
                .as_bool()
                .unwrap_or(false);
            guard(
                p,
                ExtendedGuard::ThreadState {
                    id,
                    archived: was_archived,
                    locked: current["thread_metadata"]["locked"]
                        .as_bool()
                        .unwrap_or(false),
                },
            );
            guard(
                p,
                ExtendedGuard::Thread {
                    id,
                    parent,
                    flags: pinned.map(|_| current["flags"].as_u64().unwrap_or(0)),
                },
            );
            let mut body = json!({});
            if let Some(name) = name {
                text(&name, 100, "Thread name")?;
                body["name"] = json!(name);
            }
            if let Some(archived) = archived {
                body["archived"] = json!(archived);
            }
            if let Some(locked) = locked {
                body["locked"] = json!(locked);
            }
            if let Some(slowmode) = slowmode {
                ensure!(slowmode <= 21600, "Slowmode must be 0–21600 seconds.");
                body["rate_limit_per_user"] = json!(slowmode);
            }
            archive(&mut body, archive_minutes)?;
            if let Some(pinned) = pinned {
                ensure!(
                    matches!(w.channel(parent)?["type"].as_u64(), Some(15 | 16)),
                    "Only forum/media posts can be pinned this way."
                );
                let flags = current["flags"].as_u64().unwrap_or(0);
                body["flags"] = json!(if pinned { flags | 2 } else { flags & !2 });
            }
            if let Some(tags) = tags {
                body["applied_tags"] = tags_for(w, parent, &tags)?;
            }
            ensure!(
                body.as_object().is_some_and(|body| !body.is_empty()),
                "Specify a thread change."
            );
            let restore_archive = was_archived && archived.unwrap_or(true);
            if was_archived
                && body.as_object().is_some_and(|value| value.len() == 1)
                && body["archived"] == true
            {
                p.read_result =
                    Some(json!({"id":id.to_string(),"archived":true,"already_archived":true}));
                p.summary = format!("Thread {id} is already archived");
                return Ok(());
            }
            if was_archived {
                // Discord permits edits to archived threads only when the same
                // request unarchives them. Restore the requested final state.
                body["archived"] = json!(false);
            }
            write(
                p,
                Method::PATCH,
                format!("/channels/{id}"),
                Some(body),
                format!("Edit/archive/lock thread {id}"),
            );
            if restore_archive {
                p.operations.push(Operation {
                    method: "PATCH".into(),
                    path: format!("/channels/{id}"),
                    body: Some(json!({"archived":true})),
                    reason: None,
                });
            }
        }
        Action::DeleteThread { thread_id } => {
            let id = discord::parse_id(&thread_id)?;
            let current = thread(w, api, id).await?;
            let parent = snowflake(&current, "parent_id")?;
            p.guards
                .push(Guard::Permission(Some(parent), VIEW | MANAGE_THREADS));
            guard(
                p,
                ExtendedGuard::Thread {
                    id,
                    parent,
                    flags: None,
                },
            );
            write(
                p,
                Method::DELETE,
                format!("/channels/{id}"),
                None,
                format!("Delete thread {id}"),
            );
        }
        Action::ThreadMember {
            thread_id,
            member: target,
            remove,
        } => {
            let id = discord::parse_id(&thread_id)?;
            let current = thread(w, api, id).await?;
            let parent = snowflake(&current, "parent_id")?;
            let member = resolve_member(p, w, api, actor, &target).await?;
            let permission = if remove && member != w.bot {
                MANAGE_THREADS
            } else if !remove {
                SEND_THREADS
            } else {
                0
            };
            p.guards
                .push(Guard::Permission(Some(parent), VIEW | permission));
            guard(
                p,
                ExtendedGuard::Thread {
                    id,
                    parent,
                    flags: None,
                },
            );
            let target = if member == w.bot {
                "@me".into()
            } else {
                member.to_string()
            };
            write(
                p,
                if remove { Method::DELETE } else { Method::PUT },
                format!("/channels/{id}/thread-members/{target}"),
                None,
                format!(
                    "{} member {member} {} thread {id}",
                    if remove { "Remove" } else { "Add" },
                    if remove { "from" } else { "to" }
                ),
            );
        }
        Action::ForumPost {
            channel,
            title,
            content,
            embeds,
            tags,
        } => {
            let channel = w.channel_id(&channel)?;
            text(&title, 100, "Post title")?;
            ensure!(
                matches!(w.channel(channel)?["type"].as_u64(), Some(15 | 16)),
                "Specify a forum/media parent channel."
            );
            let has_embeds = !embeds.is_empty();
            let message = tools::message_body(content, Some(embeds), false)?;
            p.guards.push(Guard::Permission(
                Some(channel),
                VIEW | SEND | if has_embeds { EMBED_LINKS } else { 0 },
            ));
            if w.channel(channel)?["flags"].as_u64().unwrap_or(0) & 16 != 0 {
                ensure!(!tags.is_empty(), "This forum requires at least one tag.");
            }
            let tags = tags_for(w, channel, &tags)?;
            write(
                p,
                Method::POST,
                format!("/channels/{channel}/threads"),
                Some(json!({"name":title,"message":message,"applied_tags":tags})),
                format!("Create forum post {title} in channel {channel}"),
            );
        }
        Action::ForumTags {
            channel,
            tags,
            require_tag,
        } => {
            let channel = w.channel_id(&channel)?;
            let current = w.channel(channel)?;
            ensure!(
                matches!(current["type"].as_u64(), Some(15 | 16)),
                "Specify a forum/media channel."
            );
            ensure!(tags.len() <= 20, "A forum supports at most 20 tags.");
            p.guards
                .push(Guard::Permission(Some(channel), VIEW | MANAGE_CHANNELS));
            let mut output = Vec::new();
            for tag in tags {
                text(&tag.name, 20, "Tag name")?;
                ensure!(
                    tag.emoji.is_none() || tag.emoji_id.is_none(),
                    "Use one tag emoji format."
                );
                let mut value = json!({"name":tag.name,"moderated":tag.moderated});
                if let Some(id) = tag.id {
                    let id = discord::parse_id(&id)?;
                    ensure!(
                        current["available_tags"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|tag| tag["id"].as_str() == Some(id.to_string().as_str())),
                        "Tag belongs to another forum."
                    );
                    value["id"] = json!(id.to_string());
                }
                if let Some(emoji) = tag.emoji {
                    let emoji = emoji.trim();
                    text(emoji, 32, "Tag emoji")?;
                    ensure!(
                        !emoji.is_ascii() && !emoji.chars().any(char::is_control),
                        "Tag emoji must be a Unicode emoji; use emoji_id for a custom emoji."
                    );
                    value["emoji_name"] = json!(emoji);
                }
                if let Some(id) = tag.emoji_id {
                    let id = discord::parse_id(&id)?;
                    entity(w, api, Entity::Emoji, id).await?;
                    guard(
                        p,
                        ExtendedGuard::Entity {
                            kind: Entity::Emoji,
                            id,
                        },
                    );
                    value["emoji_id"] = json!(id.to_string());
                }
                output.push(value);
            }
            let mut body = json!({"available_tags":output});
            if let Some(required) = require_tag {
                let flags = current["flags"].as_u64().unwrap_or(0);
                body["flags"] = json!(if required { flags | 16 } else { flags & !16 });
                guard(
                    p,
                    ExtendedGuard::Settings {
                        channel,
                        field: "flags".into(),
                        old: current["flags"].clone(),
                    },
                );
            }
            guard(
                p,
                ExtendedGuard::Settings {
                    channel,
                    field: "available_tags".into(),
                    old: current["available_tags"].clone(),
                },
            );
            write(
                p,
                Method::PATCH,
                format!("/channels/{channel}"),
                Some(body),
                format!("Set available forum tags in channel {channel}"),
            );
        }
        Action::PublishMessage {
            channel,
            message_id,
        } => {
            let channel = w.channel_id(&channel)?;
            ensure!(
                w.channel(channel)?["type"] == 5,
                "Publishing requires an announcement channel."
            );
            let id = discord::parse_id(&message_id)?;
            w.require(Some(channel), VIEW | SEND | HISTORY)?;
            let message = api
                .call(
                    Method::GET,
                    &format!("/channels/{channel}/messages/{id}"),
                    None,
                )
                .await?;
            ensure!(
                message["flags"].as_u64().unwrap_or(0) & 1 == 0,
                "This message is already published."
            );
            p.guards.push(Guard::Permission(
                Some(channel),
                VIEW | SEND
                    | HISTORY
                    | if message["author"]["id"].as_str() == Some(w.bot.to_string().as_str()) {
                        0
                    } else {
                        MANAGE_MESSAGES
                    },
            ));
            p.guards.push(Guard::Message(channel, id, false));
            write(
                p,
                Method::POST,
                format!("/channels/{channel}/messages/{id}/crosspost"),
                None,
                format!("Publish announcement message {id} from channel {channel}"),
            );
        }
        Action::DeleteMessage {
            channel,
            message_id,
        } => {
            let channel = w.channel_id(&channel)?;
            let id = discord::parse_id(&message_id)?;
            p.guards.extend([
                Guard::Permission(Some(channel), VIEW | HISTORY | MANAGE_MESSAGES),
                Guard::Message(channel, id, false),
            ]);
            write(
                p,
                Method::DELETE,
                format!("/channels/{channel}/messages/{id}"),
                None,
                format!("Moderate-delete exact message {id} in channel {channel}"),
            );
        }
        Action::React {
            channel,
            message_id,
            operation,
            emoji,
        } => {
            let channel = w.channel_id(&channel)?;
            let id = discord::parse_id(&message_id)?;
            let permission = match operation {
                Reaction::Add => 1 << 6,
                Reaction::RemoveOwn => 0,
                Reaction::Clear => MANAGE_MESSAGES,
            };
            p.guards.extend([
                Guard::Permission(Some(channel), VIEW | HISTORY | permission),
                Guard::Message(channel, id, false),
            ]);
            let encoded = if let Some(emoji) = emoji {
                Some(reaction(p, w, api, &emoji).await?)
            } else {
                None
            };
            let (method, path) = match operation {
                Reaction::Add | Reaction::RemoveOwn => {
                    let emoji =
                        encoded.ok_or_else(|| anyhow::anyhow!("Specify the reaction emoji."))?;
                    (
                        if matches!(operation, Reaction::Add) {
                            Method::PUT
                        } else {
                            Method::DELETE
                        },
                        format!("/channels/{channel}/messages/{id}/reactions/{emoji}/@me"),
                    )
                }
                Reaction::Clear => (
                    Method::DELETE,
                    format!(
                        "/channels/{channel}/messages/{id}/reactions{}",
                        encoded.map(|emoji| format!("/{emoji}")).unwrap_or_default()
                    ),
                ),
            };
            write(
                p,
                method,
                path,
                None,
                format!("{operation:?} reactions on message {id} in channel {channel}"),
            );
        }
        Action::ServerSettings {
            afk_channel,
            afk_timeout,
            system_channel,
            rules_channel,
            updates_channel,
            preferred_locale,
            system_channel_flags,
        } => {
            p.guards.push(Guard::Permission(None, MANAGE_GUILD));
            let mut body = json!({});
            for (field, target, voice) in [
                ("afk_channel_id", afk_channel, true),
                ("system_channel_id", system_channel, false),
                ("rules_channel_id", rules_channel, false),
                ("public_updates_channel_id", updates_channel, false),
            ] {
                if let Some(target) = target {
                    if target == "none" {
                        body[field] = Value::Null;
                    } else {
                        let channel = w.channel_id(&target)?;
                        ensure!(
                            if voice {
                                w.channel(channel)?["type"] == 2
                            } else {
                                matches!(w.channel(channel)?["type"].as_u64(), Some(0 | 5))
                            },
                            "Server setting channel has the wrong type."
                        );
                        p.guards.push(Guard::Permission(Some(channel), VIEW));
                        body[field] = json!(channel.to_string());
                    }
                }
            }
            if let Some(timeout) = afk_timeout {
                ensure!(
                    [60, 300, 900, 1800, 3600].contains(&timeout),
                    "AFK timeout must be 60, 300, 900, 1800 or 3600 seconds."
                );
                body["afk_timeout"] = json!(timeout);
            }
            if let Some(locale) = preferred_locale {
                ensure!(
                    DISCORD_LOCALES.contains(&locale.as_str()),
                    "Specify a valid Discord locale code: {}.",
                    DISCORD_LOCALES.join(", ")
                );
                body["preferred_locale"] = json!(locale);
            }
            if let Some(flags) = system_channel_flags {
                ensure!(
                    flags <= 63,
                    "System channel flags support only the documented first six bits."
                );
                body["system_channel_flags"] = json!(flags);
            }
            ensure!(
                body.as_object().is_some_and(|body| !body.is_empty()),
                "Specify a server setting to change."
            );
            write(
                p,
                Method::PATCH,
                format!("/guilds/{guild}"),
                Some(body),
                format!("Edit AFK/system/community-channel settings of server {guild}"),
            );
        }
        _ => bail!("This action belongs to a different management module."),
    }
    Ok(())
}
async fn resolve_member(
    p: &mut Prepared,
    w: &World,
    api: &dyn DiscordApi,
    actor: Actor,
    target: &str,
) -> Result<u64> {
    member(w, api, p, tools::member_target(actor, w.bot, target)).await
}
async fn validate_overwrites(
    p: &mut Prepared,
    w: &World,
    api: &dyn DiscordApi,
    channel: Option<u64>,
    overwrites: &mut Vec<Value>,
) -> Result<usize> {
    let total = overwrites.len();
    let mut kept = Vec::with_capacity(total);
    for overwrite in overwrites.drain(..) {
        let id = discord::id(&overwrite)?;
        if overwrite["type"] == 0 {
            w.role(id)?;
            guard(p, ExtendedGuard::Role(id));
        } else {
            match w.member(api, &id.to_string()).await {
                Ok(_) => p.guards.push(Guard::MemberExists(id)),
                // Discord keeps member overwrites after the member leaves the server.
                Err(error)
                    if error
                        .downcast_ref::<discord::DiscordHttpError>()
                        .is_some_and(|error| error.missing_target()) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        p.guards.push(Guard::OverwriteGrant(
            channel,
            bits(&overwrite["allow"])? | bits(&overwrite["deny"])?,
        ));
        kept.push(overwrite);
    }
    let dropped = total - kept.len();
    *overwrites = kept;
    Ok(dropped)
}
fn departed(dropped: usize) -> String {
    match dropped {
        0 => String::new(),
        1 => "; dropped 1 overwrite for a member who left the server".into(),
        n => format!("; dropped {n} overwrites for members who left the server"),
    }
}
fn archive(body: &mut Value, minutes: Option<u16>) -> Result<()> {
    if let Some(minutes) = minutes {
        ensure!(
            [60, 1440, 4320, 10080].contains(&minutes),
            "Thread archive duration must be 60, 1440, 4320 or 10080 minutes."
        );
        body["auto_archive_duration"] = json!(minutes);
    }
    Ok(())
}
fn tags_for(w: &World, channel: u64, tags: &[String]) -> Result<Value> {
    ensure!(tags.len() <= 5, "A post supports at most five tags.");
    let current = w.channel(channel)?;
    let mut output = Vec::new();
    for tag in tags {
        let id = discord::parse_id(tag)?;
        let entry = current["available_tags"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|tag| tag["id"].as_str() == Some(id.to_string().as_str()))
            .ok_or_else(|| anyhow::anyhow!("Tag does not belong to the target forum."))?;
        if entry["moderated"] == true {
            w.require(Some(channel), MANAGE_THREADS)?;
        }
        ensure!(!output.contains(&id.to_string()), "Duplicate forum tag.");
        output.push(id.to_string());
    }
    Ok(json!(output))
}
async fn reaction(
    p: &mut Prepared,
    w: &World,
    api: &dyn DiscordApi,
    emoji: &str,
) -> Result<String> {
    text(emoji, 100, "Reaction emoji")?;
    let emoji = emoji.trim();
    ensure!(
        !emoji.chars().any(char::is_control),
        "Invalid reaction emoji."
    );
    let raw = emoji.trim_matches(['<', '>']);
    let raw = raw
        .strip_prefix("a:")
        .or_else(|| raw.strip_prefix(':'))
        .unwrap_or(raw);
    let value = if let Some((name, id)) = raw.rsplit_once(':') {
        let id = discord::parse_id(id)?;
        ensure!(
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "Invalid custom emoji name."
        );
        let emoji = entity(w, api, Entity::Emoji, id).await?;
        guard(
            p,
            ExtendedGuard::Entity {
                kind: Entity::Emoji,
                id,
            },
        );
        let current_name = emoji["name"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Custom emoji has no current name."))?;
        format!("{current_name}:{id}")
    } else {
        ensure!(
            !raw.is_ascii(),
            "Use a Unicode emoji or name:EMOJI_ID, not an emoji name alone."
        );
        raw.into()
    };
    let mut url = reqwest::Url::parse("https://discord.com/")?;
    url.path_segments_mut().expect("base URL").push(&value);
    Ok(url.path().trim_start_matches('/').into())
}
