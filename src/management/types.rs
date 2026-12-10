use crate::embeds::Embed;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Resource {
    Bans,
    AuditLog,
    Emojis,
    Stickers,
    Events,
    AutoMod,
    Webhooks,
    Integrations,
    ActiveThreads,
    ArchivedThreads,
    PrivateArchivedThreads,
    VoiceState,
    Pins,
    Stage,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Lock,
    Unlock,
    Inherit,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Reaction {
    Add,
    RemoveOwn,
    Clear,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Voice,
    Stage,
    External,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventState {
    Start,
    Complete,
    Cancel,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StageOperation {
    Create,
    Edit,
    End,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForumTag {
    /// Omit for a new tag; an existing tag ID preserves that tag on edit.
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub moderated: bool,
    /// Optional Unicode emoji. Custom emojis use emoji_id instead.
    pub emoji: Option<String>,
    pub emoji_id: Option<String>,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Keyword,
    Spam,
    MentionSpam,
    KeywordPreset,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Profanity,
    SexualContent,
    Slurs,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub regex: Vec<String>,
    #[serde(default)]
    pub allow_list: Vec<String>,
    #[serde(default)]
    pub presets: Vec<Preset>,
    pub mention_limit: Option<u8>,
    pub mention_raid_protection: Option<bool>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "effect", rename_all = "snake_case", deny_unknown_fields)]
pub enum Effect {
    Block { message: Option<String> },
    Alert { channel: String },
    Timeout { seconds: u32 },
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Inspect {
        resource: Resource,
        target: Option<String>,
        /// Read-only page size, 1–100.
        #[schemars(range(min = 1, max = 100))]
        limit: Option<u8>,
    },
    CloneChannel {
        channel: String,
        name: String,
        parent: Option<String>,
    },
    /// Change only the send/connect bits for a role, preserving unrelated overwrites.
    /// Unlock explicitly allows access; Inherit clears those bits rather than restoring a snapshot.
    ChannelAccess {
        channel: String,
        role: Option<String>,
        mode: Access,
    },
    SyncPermissions {
        channel: String,
    },
    /// Move a connected member. Omit channel to disconnect them.
    VoiceMove {
        member: String,
        channel: Option<String>,
    },
    VoiceMute {
        member: String,
        mute: bool,
    },
    VoiceDeafen {
        member: String,
        deaf: bool,
    },
    VoiceStatus {
        channel: String,
        status: Option<String>,
    },
    StageSpeaker {
        member: String,
        suppress: bool,
    },
    StageSession {
        channel: String,
        operation: StageOperation,
        topic: Option<String>,
    },
    CreateThread {
        channel: String,
        name: String,
        message_id: Option<String>,
        #[serde(default)]
        private: bool,
        archive_minutes: Option<u16>,
    },
    EditThread {
        thread_id: String,
        name: Option<String>,
        archived: Option<bool>,
        locked: Option<bool>,
        slowmode: Option<u16>,
        archive_minutes: Option<u16>,
        pinned: Option<bool>,
        tags: Option<Vec<String>>,
    },
    DeleteThread {
        thread_id: String,
    },
    ThreadMember {
        thread_id: String,
        member: String,
        #[serde(default)]
        remove: bool,
    },
    ForumPost {
        channel: String,
        title: String,
        content: Option<String>,
        #[serde(default)]
        embeds: Vec<Embed>,
        #[serde(default)]
        tags: Vec<String>,
    },
    ForumTags {
        channel: String,
        /// Full replacement list. Preserve existing tags/IDs unless their removal was requested.
        tags: Vec<ForumTag>,
        require_tag: Option<bool>,
    },
    PublishMessage {
        channel: String,
        message_id: String,
    },
    DeleteMessage {
        channel: String,
        message_id: String,
    },
    React {
        channel: String,
        message_id: String,
        operation: Reaction,
        emoji: Option<String>,
    },
    CreateEvent {
        name: String,
        description: Option<String>,
        kind: EventKind,
        channel: Option<String>,
        location: Option<String>,
        start_time: String,
        end_time: Option<String>,
    },
    EditEvent {
        event_id: String,
        name: Option<String>,
        description: Option<String>,
        start_time: Option<String>,
        end_time: Option<String>,
        location: Option<String>,
    },
    EventStatus {
        event_id: String,
        status: EventState,
    },
    DeleteEvent {
        event_id: String,
    },
    CreateAutoMod {
        name: String,
        trigger: Trigger,
        #[serde(default)]
        filter: Filter,
        effects: Vec<Effect>,
        #[serde(default)]
        enabled: bool,
        #[serde(default)]
        exempt_roles: Vec<String>,
        #[serde(default)]
        exempt_channels: Vec<String>,
    },
    EditAutoMod {
        rule_id: String,
        name: Option<String>,
        enabled: Option<bool>,
        filter: Option<Filter>,
        effects: Option<Vec<Effect>>,
        exempt_roles: Option<Vec<String>>,
        exempt_channels: Option<Vec<String>>,
    },
    DeleteAutoMod {
        rule_id: String,
    },
    /// image must be a small PNG/JPEG/GIF data URI or an HTTPS Discord CDN URL.
    CreateEmoji {
        name: String,
        image: String,
        #[serde(default)]
        roles: Vec<String>,
    },
    EditEmoji {
        emoji_id: String,
        name: Option<String>,
        roles: Option<Vec<String>>,
    },
    DeleteEmoji {
        emoji_id: String,
    },
    CreateWebhook {
        channel: String,
        name: String,
    },
    EditWebhook {
        webhook_id: String,
        name: Option<String>,
        channel: Option<String>,
    },
    DeleteWebhook {
        webhook_id: String,
    },
    ServerSettings {
        afk_channel: Option<String>,
        afk_timeout: Option<u16>,
        system_channel: Option<String>,
        rules_channel: Option<String>,
        updates_channel: Option<String>,
        /// Discord locale code, e.g. fr, en-US, es-419.
        preferred_locale: Option<String>,
        system_channel_flags: Option<u32>,
    },
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagementActions {
    pub actions: Vec<Action>,
}
