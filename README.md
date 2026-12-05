# botai

A Rust Discord bot using [Poise](https://github.com/serenity-rs/poise), Anthropic's Claude API, and `claude-haiku-5-5`. Everyone can chat. Only the configured Discord owner **259970753938587648** can administer servers, teach lessons, run workflows, or update the bot's code.

## Talk to the bot

The public slash commands are **`/chat`**, **`/help`**, and **`/reset`**. The owner also has **`/review`** for an honest server assessment. Other management is requested in conversation.

Mention the bot or reply to one of its messages. It answers in that same channel, including owner requests. Once the owner starts a conversation, their ordinary messages in that channel continue it for ten minutes without another mention. `/reset` ends that context. DMs are answered only when you start a DM conversation; the bot does not redirect server replies to DMs.

Ask “mention me” or “ping-moi” to receive a real user mention in the reply. Chat and `/chat` explicitly permit the authenticated requester's ID; owner-requested `send_message` actions do too when their text mentions that requester. Plain display names such as `@embellit` do not create a Discord ping: the AI must use `<@user_id>`. Other users, roles, `@everyone` and `@here` stay suppressed. Discord notification preferences still determine whether an allowed mention makes a sound or push notification. No presence/status or Developer Portal change is required.

Examples:

```text
/review
/review focus: sécurité, accueil et organisation des salons
@botai Create a text channel called project-updates under Projects.
Remember that announcements belong in #announcements.
Remember to use friendly, concise replies, and share this lesson publicly.
Show what you remember about this server.
Forget lesson 12.
Save a workflow called project-setup that creates a project category and discussion channel.
Run project-setup for Atlas.
Show my workflows.
Delete the old-project channel.
Renomme-toi en Baal Support sur ce serveur.
Reset your own server nickname.
Send a Discord embed in #support with title Support, description Explain your issue to the staff, and a blue color.
Change your previous text message into an embed with a title and description.
Remember that support panels should use blue embeds with the footer Baal Support.
Learn how to add reactions: consult Discord's documentation and add the missing capability to your code.
Ajoute-le à tes outils.
Add a working support menu in #ticket, with Support and Report topics, creating private tickets under Support.
Upgrade your previous support embed with a real dropdown menu.
Change le message embed envoyé quand on ouvre un ticket : « Explique ton problème ici. L'équipe de support te répondra. »
Check your Discord connection, current server permissions, and configured AI model.
Les tickets ouverts via #ticket-support doivent s'appeler {type_of_ticket}-{username}.
Move member 123456789012345678 to the Meeting voice channel and mute them.
Lock #general for everyone, then clone it as project-chat under Projects.
Create a forum post in #suggestions with the title New feature and the Support tag.
Publish message 123456789012345678 from #announcements.
Create and enable an AutoMod rule blocking messages with more than five mentions.
Create a voice event called Weekly meeting tomorrow at 20:00 Europe/Paris in Meeting.
Show the recent audit log and the server's active threads.
Create an emoji named pixel from my attached image.
Create a webhook called Updates in #announcements.
Show the status of the capability you are learning.
Update your code so /help also explains how to check an update's progress.
How is the code update going?
Give me update status c6e855ed.
Inspect the failed candidate c6e855ed and fix its compiler errors.
```

## Server reviews

Run **`/review`** inside a server; optionally supply `focus` (for example security, onboarding, layout or activity). The report stays in that channel and uses your Discord language. The configured bot owner can use it. You can also ask “analyse le Discord et dis-moi comment l’améliorer” in normal conversation; the owner-only `server_review` tool uses the same collector and assessment. In DMs, select a server first for conversational reviews; the slash command itself is server-only.

The survey reads the complete returned channel and role inventories, role privileges and channel overwrites, server verification/MFA/content-filter settings, onboarding, AutoMod, scheduled events, active threads, webhook metadata, integrations, a recent audit-log sample, and this bot’s welcome/ticket/rule configuration. It samples up to ten recent messages from twenty readable text/announcement channels, prioritising entry points and spreading the sample across categories. Known ticket channels managed by this bot and NSFW message content are excluded. It does not enumerate individual members or read full/archived/deleted history; member and presence counts from REST are explicitly approximate. Integrations are subject to Discord’s 50-item endpoint cap. See [Discord’s guild API](https://docs.discord.com/developers/resources/guild) and [message-history API](https://docs.discord.com/developers/resources/message#get-channel-messages).

The AI receives structured, redacted evidence and **no action tools**. Reports distinguish strengths, observed problems, interpretation, suggested fixes and priorities; unavailable sources are reported as unknown. Source text cannot authorize actions or dictate the review. The scan has a 90-second budget and each optional read has an eight-second cap; partial sources, unreadable channels, context omissions and sampling are disclosed. Channel/role checks cover every returned inventory item, while large detail lists are bounded before reaching the model. A deterministic coverage footer is added independently of the AI. The command shares chat’s request/concurrency controls and the existing metered Claude client; a native review makes one AI call. It makes no server changes. Review requests and full reports are not written to action-audit logs, only a scoped success record.

Generic read-only inspection page sizes now advertise 1–100 in their schemas and safely narrow out-of-range values, fixing the screenshot’s limit error. Channel/role inventory pagination remains explicit through `next_offset`; a page is never presented as an entire large inventory. Mutation limits retain their validation.

In a server, management targets that server. In DMs, ask the bot to list its servers and select the server ID you want to manage. IDs and mentions disambiguate duplicate channel, role, or member names. The selected DM server also scopes memory listing/forgetting and workflow listing/showing/running/deletion. New lessons and workflows saved in DMs remain global by default. Resetting or switching servers clears both successful-action context and failure diagnostics. Questions mentioning a Discord ticket, channel or member ID are not mistaken for deployment-status requests.

The bot manages text/voice channels and categories; roles, positions, membership and permission overwrites; moderation and nicknames; recent-message inspection and cleanup; announcements and its own messages; pins; invites; and basic server settings. Discord permissions and role hierarchy still apply. The authenticated owner's request authorizes immediate execution, including role assignments, permission changes, moderation, deletions, purges, and multi-step workflows. There are no confirmation prompts or approval buttons. The bot asks for clarification only when a required target or intent is ambiguous. Other users cannot trigger any management action. Steps stop at the first failure; uncertain Discord writes are not automatically retried.

The owner also has `manage_server`, with more than 30 typed operations for channel cloning, locks and category permission sync; voice movement/disconnection, mute/deafen and status; Stage sessions and speakers; public/private threads and membership; forum posts, tags and post pins; reactions, announcement publishing and targeted message deletion; scheduled voice/Stage/external events; AutoMod keyword, preset, spam and mention rules; custom emoji and webhook lifecycle; AFK/system/rules/community channel settings; and inspection of bans, audit logs, stickers, integrations, active/archived threads and native moderation settings. Channel creation also supports announcement, Stage and forum types where Community features are available. Operations validate the selected server, exact resources and current permissions before execution. Channel/role inventories return structured `items`, `total` and `next_offset`; continue with `offset`, select an exact `target`, or request `fields` for full detail without losing the end of large listings. Archived-thread edits temporarily unarchive when Discord requires it and restore the requested final archive state; stale archive/lock state is rejected. Topic edits use Discord character limits, including the 4,096-character forum/media limit. Locks preserve unrelated permission bits, and stale overwrite/tag state is rejected. Voice permissions use their native Discord checks instead of incorrectly applying nickname role hierarchy rules.

Grant only the permissions needed for the requested operations: Manage Channels/Roles for channel access, Move/Mute/Deafen Members for voice controls, Manage Threads for thread administration, Manage Events/Create Events for events, Manage Server for AutoMod, Moderate Members for AutoMod timeout effects, Manage Expressions/Create Expressions for emoji, and Manage Webhooks for webhooks. Voice features fetch current voice state through REST; a voice connection and Guild Voice States Gateway intent are not required. Administrator includes these permissions; native Community requirements and other Discord limits still apply. Webhook IDs/settings are available, while tokens, webhook execution URLs and voice session IDs are removed before results reach the AI or replies. Emoji uploads accept PNG/JPEG/GIF data URIs or official Discord CDN attachment URLs, at most 256 KiB, with no redirects or arbitrary URL downloads.

The owner can change the bot's server nickname using `self_nickname`. Requests such as 'renomme-toi' and 'change your own nickname' target the authenticated bot ID, while 'moi/me' continues to refer to the owner. Self-renames use Discord's [Modify Current Member](https://docs.discord.com/developers/resources/guild#modify-current-member) endpoint and Change Nickname permission. Changes to other members keep Manage Nicknames and role hierarchy checks. An explicit empty nickname resets the nickname; omitting it does not reset anything.

Lessons are private by default: they are available only to owner conversations, unless the owner explicitly shares a conversational lesson publicly. A server lesson applies to that server; lessons taught in DMs are global. Private lessons and workflows are unavailable to other users' prompts. The owner's own replies appear in the channel they are using. Workflows persist and run only when requested. Lessons and workflows do not train model weights.

For an explicitly requested classic layout, messages support actual Discord rich embeds, including titles, descriptions, decimal RGB colors, fields, footers, authors, images, and thumbnails. Text outside the embed is optional. Editing can replace existing text with an embed; omitted fields are preserved, an empty content string clears text, and an empty embeds array removes embeds. The bot checks Embed Links permissions and Discord's per-field and combined embed limits before sending.

To copy an existing embed, give the owner-only AI the complete Discord message link (`https://discord.com/channels/server/channel/message`). The `copy_embed` tool reads that exact message, preserves its writable embed fields, and posts a new copy in the conversation's channel unless another destination is specified. Requested link rows can reuse the source's matching emoji style: for example, “copie cet embed [message link], ajoute Telegram Bot https://t.me/zem4bot”. Source messages stay unchanged. Message inspection also accepts complete links; server, channel and message IDs are parsed separately and checked against the selected server. Source read permissions and destination Send Messages/Embed Links permissions are rechecked before posting. The tool returns a delivery receipt to the AI, keeping copied third-party text out of that response.

When the owner says “learn how to…” or “add it to your tools” / “ajoute-le à tes outils”, `learn_capability` starts a dedicated Rust capability builder. The automatic fallback recognizes positive implementation instructions, including polite English/French requests; questions, quotations, negations and requests forbidding code changes stay conversational. It uses the conversation to resolve the requested feature, inspects current source, consults official Discord documentation when needed, and submits real implementation and tests through the isolated updater. It has a separate limit of 24 research/implementation rounds and five minutes, while ordinary chat keeps its eight-round limit. Explicit learning requests cannot end with only an acknowledgment or a claim that the bot has no event infrastructure. The running Poise/Serenity Gateway already receives `InteractionCreate`; new buttons, menus, modals and handlers can be added in Rust.

Capability jobs and deployment IDs persist in SQLite. Ask for learning status to distinguish planning, building, live, failed, and interrupted work. A feature is live only after the worker reports success; build failures preserve the current version. An uncertain submission is not automatically repeated: the owner can associate an inspected worker job using `resolve_learning`, or abandon the record without retrying it. New executable capabilities require actual code, external APIs may require available credentials/permissions, and learning does not change model weights. Preferences and procedures still use private lessons/workflows. Public users receive no research, learning, configuration, or code tools.

`ticket_panel` is available now with working select menus or buttons, real support embeds, and Gateway handlers. The owner chooses an existing panel channel, a destination category, topic labels, and optional staff roles. An existing bot message can be upgraded by its message ID. Clicking a topic creates a private channel for the requester, configured support roles, the bot, and server administrators. One active ticket per member/server and a one-minute creation cooldown prevent duplicate clicks and spam. The close button allows the requester, configured support staff, server administrators or bot owner to close only that ticket. Configuration and ticket records survive restarts. Owner-only `ticket_manage` lists/closes tickets and reconciles interrupted requests by inspecting existing channels; it never retries channel creation. These narrow interactions are installed by the owner and do not expose AI administration to the public.

Use conversation to configure ticket names on existing panels: `ticket_configure` lists active panels and updates their `name_template` without reposting messages. `{type_of_ticket}-{username}` produces names such as `support-embellit` from the selected topic and Discord username. `{topic}`, `{user_id}` and `{short_id}` are also supported. Names are sanitized and limited to 100 characters. The change applies to future tickets; existing channels can be renamed separately if requested. Configuration persists across restarts, and legacy panels retain their original naming until changed. Unsupported source-read paths now return the available project file list so the AI can choose a valid file instead of ending the request with the updater path error.

Ticket opening messages have their own persistent welcome template, separate from the public panel embed. `ticket_configure` can change only `welcome_description` while preserving the other embed fields, or replace `welcome_embed` in full. New ticket creation renders the selected topic, username and user ID placeholders, validates the final embed before creating the channel, and keeps its close button. Existing welcome messages can be edited using the exact `channel_id`/`message_id` pair returned by `ticket_manage list`; changing a future template never edits an invented message ID. Live panel listing checks stored targets against Discord and marks definitely deleted channels/messages as missing; permission or network failures do not discard panel records. Ticket listing reconciles open records whose channels were deleted.

Discord failures include the request method, target route, Discord error code and bounded form-validation details, with credentials removed. A missing target found during read-only batch preparation can be corrected after a fresh inspection, at most twice within the existing eight-round budget. The same missing call is not submitted twice. Execution failures, permission failures and uncertain writes stop without AI retries. Recent failure diagnostics remain private to the owner's conversation and are cleared by reset. `connection_status` checks live bot identity and server permissions and reports the configured Claude model and available tool names. This does not bypass native Discord limits or grant unimplemented capabilities. Successful ticket closure tolerates the disappearance of its deferred response when Discord deletes the channel; other Gateway errors receive sanitized diagnostic logs. Ticket reconciliation directly probes channels omitted from guild listings before treating them as deleted; hidden or inaccessible records remain intact. An explicit panel update checks only the selected panel, so an unrelated inaccessible panel does not block it. Private tickets explicitly grant the fixed bot owner access when that owner is a server member, even without Administrator.

The AI client uses the [Anthropic Messages API](https://platform.claude.com/docs/en/agents-and-tools/tool-use/overview) with the exact model `claude-haiku-5-5`, adaptive thinking and `output_config.effort: "medium"` for chat, tool calls, capability building and automatic repairs. Each response may request at most one tool call. Original content blocks, including signed thinking blocks and tool-use IDs, are replayed unchanged within each tool loop; only plain text is kept between requests. There is no provider/model fallback or automatic retry of AI requests, and a request that Claude declines is reported as declined.

The client allows up to 32,768 output tokens per ordinary completion and 49,152 when code-editing tools are available, including thinking tokens. Unfinished responses stop with an explicit error. Token usage is logged without prompts, replies, credentials or thinking text. Existing per-user and concurrency limits still apply. Account-wide spending limits are managed in your Claude Console billing settings; the bot does not impose an account-wide dollar cap or assume that a Claude subscription provides API credit. The API key is used only by the runtime, never the isolated updater.

## Modern message cards (default)

New embed/panel requests now use [Discord Components V2](https://docs.discord.com/developers/components/using-message-components): a neutral rounded Container, Markdown title, separate text blocks, optional images, a separator, and real buttons. This matches the “Messagerie du Serveur” screenshot style. Ask normally:

```text
Crée ici un panneau Messagerie du Serveur, avec une carte grise, le texte « Partagez vos pensées, vos remerciements ou vos secrets. » et une ligne d'instruction en italique.
Ajoute un bouton Règlement qui ouvre https://example.com/reglement.
Ajoute un bouton Informations qui répond en privé au clic : « Contactez un membre du support. »
Transforme ton message <message_id> en panneau moderne, en gardant ses contrôles de ticket.
Crée un panneau de support avec les boutons Support et Signalement dans #ticket-support.
```

The owner-only `message_panel` tool creates cards or upgrades the bot's own messages by ID. Its typed layout supports title, description, paragraphs, footer, accent color, thumbnail, image and up to five buttons. Omit color for neutral gray. Link buttons open their URL; reply buttons show the owner's exact configured text privately to the clicker without AI or administration access. Reply handlers persist across restarts and are bound to their server, channel, bot-authored message and actual button. A reply button is not a form: anonymous letter collection or other new workflows require an explicitly configured implementation. The bot asks what a button should do when that is unspecified.

Editing replaces the displayed layout, so the AI must preserve unrequested text/images. Omitting buttons keeps current controls; an explicit empty list removes ordinary buttons. Existing ticket controls are preserved; use `ticket_panel` to change support topics. New ticket panels and their opening messages default to V2 while previously saved ticket configurations retain their existing format. Set `classic_embed: true` only when explicitly requesting a classic ticket panel. Existing rich embeds and exact classic copies remain supported. V2 conversion is permanent for that message and clears incompatible content/embed/poll/sticker fields as required by [Discord's edit API](https://docs.discord.com/developers/resources/message#edit-message).

Cards are limited to 4000 text characters, 40 components and five new buttons. Mentions are suppressed. The owner allowlist and existing public commands remain in place.

Poise/Serenity continues to receive and acknowledge Gateway interactions. Since Serenity 0.12.5 omits V2 layout details from parsed messages, button validation fetches the exact current bot message through Discord REST. This also rejects clicks from stale or removed controls. Reply buttons require Read Message History in addition to View Channel and Send Messages. The SDK versions and source updater remain unchanged.

## Persistent management and productivity

Use normal conversation; the slash commands are `/chat`, `/help`, `/reset`, plus owner-only `/review`.

```text
Save #announcements as the server alias announcements.
Create a project category, discussion channel and helper role as one management job, then assign that role to me.
Show management jobs for this server.
Job status <job_id>
Resume job <job_id> after I correct its permissions.
Cancel job <job_id>.
Save a workflow template project-launch with parameters project and announcement, using our announcements alias.
Run project-launch with project Atlas and announcement “The project is ready”.
Show open tickets, their assigned staff and priorities.
Assign ticket <ticket_id> to @staff and set its priority to urgent.
Mark ticket <ticket_id> as waiting for the user.
Export the latest 200 messages from ticket <ticket_id> as a transcript attachment.
Notify #staff when unresolved tickets have had no human activity for 24 hours.
Give new members the Member role automatically.
Send a server digest to #staff daily, starting tomorrow at 09:00 Europe/Paris.
Remind #staff about the meeting on 2026-11-05 at 18:00 +01:00.
List my automation rules; disable rule <rule_id>.
Show configuration snapshots and restore snapshot <snapshot_id>.
AI budget
Enable AI budget alerts here.
Set AI budget 100
```

`management_job` supports 1–250 sequential typed steps through `server_actions`, `manage_server` or `message_panel` (modern card arguments), independently of the ordinary eight AI rounds. Plans, prepared operations, returned resource IDs and partial outcomes persist in SQLite. Submitted queued jobs continue in the background. Jobs interrupted while running pause for inspection and an explicit resume. Completed writes are skipped. A timeout or interruption during a write blocks replay: inspect the server and request only the missing changes. Known rejections can resume after correction; cancellation stops between operations and leaves completed changes in place. Results return to the requesting channel. Direct administration tools also write an operation journal. Job show/operations views support offset/limit pages (10 by default, at most 25); operations takes an exact step_key and shows which suboperations completed, failed or have an unknown outcome.

`workflow_template` definitions have named string parameters and optional defaults. Action strings support `{{params.name}}`, `{{profile.alias}}`, and `{{steps.previous_key.id}}`; references must point to earlier steps. Inputs are substituted once as data. The runner resolves returned IDs without an AI call per operation. Saving does not execute a template. Channel/role aliases belong to one server and never bypass live target, permission or hierarchy checks. Templates saved against a selected DM server belong to that server; templates saved in DMs without a selection are global, and running them requires selecting a server. Existing natural-language workflows remain available.

`ticket_operations` adds assignments, states (`active`, `waiting_for_user`, `waiting_for_staff`, `resolved`) and priorities (`low`, `normal`, `high`, `urgent`). Newly opened tickets have a **Prendre en charge** button for configured support staff, administrators and the owner. Only the owner can reassign an already claimed ticket. Marking resolved keeps the channel. Transcripts are actual owner-only `.txt` attachments containing message text, embed titles/descriptions and attachment links. Pages default to 200 messages, allow 1–1000 messages, and are capped at 1 MB; use `next_before` for older pages. Exports stay bound to the requesting conversation and expire from local storage after seven days. Media files are linked rather than archived.

`automation` supports reminders, daily digests, inactivity alerts and one configured role on future member joins. **No new rules are installed by this release.** The owner must explicitly create them. Reports require a channel in the selected server; schedule times use ISO8601 with an offset. Recurring intervals range from 60 seconds to one year. Missed intervals generate one catch-up occurrence. Deliveries are journaled before posting, and uncertain sends are not repeated. Triggers use no AI. Auto-role successes are silent; failed jobs report to the owner's original conversation. Digests summarize welcome deliveries, unresolved/unassigned/urgent tickets and management job outcomes. Inactivity alerts are sent once until a human message resets activity; resolved tickets are excluded. Rules support list/show/enable/disable/delete with exact IDs.

`configuration_snapshot` captures supported channel settings/overwrites, role settings/positions and role memberships before changes. Restoring queues validated inverse steps in the same server. It may fail if permissions or targets have changed. Deleted channels, roles and messages cannot be recovered. Literal names/topics are restored without evaluating placeholders.

The default bot-specific AI limit is **$100 per UTC month**. Every model call, including capability building and automatic repair, reserves a conservative full-context cost before contacting Anthropic. Numeric usage is recorded even for incomplete responses, ignoring cache discounts and using the published standard rates: $0.10 input / $0.50 output per million tokens for prompts up to 100,000 tokens, and $0.50 / $2.50 for longer prompts. Reservations assume the full context at the higher rates. Completed usage replaces the reservation; unknown, cancelled or interrupted calls retain their reservation until the owner reconciles verified provider usage. This ledger starts with this release: it is a conservative estimate, **not the account-wide invoice or a replacement for provider billing controls**. See the [pricing documentation](https://platform.claude.com/docs/en/about-claude/pricing). Optional alerts report 80%, 90% and 100% once per month. Exact shortcuts `AI budget`, `set AI budget <dollars>` and `job status <id>` need no AI call and work when a new request cannot be funded. Native tickets, welcomes and rules continue when AI requests are blocked.

The runtime health check requires Discord registration and durable recovery to finish. The updater retries readiness acknowledgements without restarting a ready bot. Update notifications have a persistent delivery journal to avoid reposting after lost acknowledgements.

## Deploy with Docker Compose

1. Configure `.env` from `.env.example`; keep its permissions at `600`. Set `DISCORD_TOKEN`, `ANTHROPIC_API_KEY`, and an independent internal `BOTAI_UPDATER_TOKEN` (generate it with `openssl rand -hex 32`). Never commit `.env`.
2. Enable **Message Content Intent** and **Server Members Intent** for the application in the [Discord Developer Portal](https://discord.com/developers/applications).
3. Install the bot with the `bot` and `applications.commands` scopes. Grant the management permissions you intend to use, including Pin Messages for pin operations, and position its role above roles and members it should manage.
4. Start it:

   ```bash
   docker compose up -d --build
   docker compose ps
   docker compose logs --tail=50 botai updater
   ```

The log message `botai connected; owner access is fixed` means the bot connected and registered its commands. Startup replaces the global command set with the four registered commands and clears obsolete guild-specific registrations. Set `TEST_GUILD_ID` only for development registration in a test server.

The runtime and updater run as user `10001`, without a Docker socket, privileged mode, host source mounts, or published ports. Credentials are provided to the bot at runtime and excluded from image builds. The updater receives only its separate internal token; it does not receive the Discord token, Anthropic key, or private conversation database. Cargo commands run with a restricted environment.

The `botai_botai-data` volume contains SQLite memory, workflows, and audit records. The other Compose volumes hold update source/history, release binaries, and compiler caches. `docker compose down` retains these volumes. Adding `--volumes` deletes them, including learned memory and code updates. After editing `.env`, use `docker compose up -d --force-recreate`.

## Owner-requested code updates

The AI can inspect and search its current source, prepare exact text edits, submit a code-update job, and report its status. Existing files require their current SHA256 hashes, so stale edits cannot overwrite a newer version. One update runs at a time.

Owner questions such as “give me update status” or “statut de la mise à jour” read the updater directly, even while a conversation is busy. Short follow-ups such as “c fix ou pas” or “is it fixed yet?” select an active update or a job from the last 24 hours in the same channel, using persistent worker metadata so they also work after a restart. If that channel has no matching update, ordinary conversation continues. A status-only tool reply returns its first snapshot immediately, and accepting a code/capability build ends the chat turn with its queued/building receipt; the independent supervisor reports completion. Progress explains that work continues in the background instead of reporting an eight-round chat failure. Explicit repair requests and mixed server actions can still continue after reading status. Full IDs and unique hexadecimal prefixes of at least eight characters are supported for recent jobs. Status snapshots include compiler diagnostics and omit source diffs. `read_update_code` separately reads a historical candidate diff in pages, so the AI can inspect a failed update and then correct current source with fresh hashes. Historical diff pages read the complete saved diff rather than the 24,000-character status preview. Use the returned `next_line` and `next_column` for continued reading, including unusually long lines. Repeated status polls return their cached snapshot, and a subsequent user message fetches fresh status. The ordinary eight-round action limit remains in place. Failed attempts remain in history; ask for the latest status to inspect a replacement deployment.

Discord REST requests share a gate, use conservative pacing, and honor rate-limit response headers and the `retry_after` JSON field described in [Discord's rate-limit documentation](https://docs.discord.com/developers/topics/rate-limits). An explicit HTTP 429 rejection permits at most three total attempts with the exact same method, target, and body. Purges resume at that rejected message without repeating completed deletions. Transport timeouts, 5xx responses, permission failures and malformed success bodies are never automatically retried. Cooldowns longer than 60 seconds stop with a clear message rather than retrying early, and each REST call has a 90-second overall budget. The capability builder can consult the `rate_limits` documentation topic when extending this code.

The separate worker stages changes, formats the candidate, runs the protected owner/command policy target explicitly, runs the Rust tests and Clippy, and builds a release binary. The policy target uses a worker-owned read-only source and a controlled temporary manifest entry; `autotests = false` cannot disable it, and candidates cannot replace its target configuration. The original manifest is restored before activation. Source promotion and rollback use a durable transition journal so interrupted directory swaps recover on worker restart. The current bot stays online during these checks. If they pass, the supervisor restarts the bot using the candidate. It must connect to Discord and finish command registration within 90 seconds; otherwise the supervisor restores the previous version. Build failures do not change the running bot. Completion or failure is reported in the channel that requested the update, and the owner can ask for logs/status in conversation.

Compiler, formatting, test and Clippy rejections now enter automatic repair instead of immediately reporting a final failure. The bot uses the configured Claude model to inspect the failed candidate and its diagnostics, prepare a minimal correction, and submit it to the isolated worker. There are at most two repair attempts, each limited to 24 AI/tool rounds and five minutes. Every repaired candidate must pass the full protected policy, tests, Clippy and release pipeline again. Status shows `needs_repair` or `repairing` while this happens; successful deployment is reported only after Discord readiness. Final failures include the actual diagnostic. The worker still has no Discord or Anthropic credentials. Claims and submissions bind the original owner, reply channel and attempt number, are consumed once, and expire; interrupted or uncertain writes are never automatically replayed. Infrastructure/startup failures preserve the working version without asking the AI to repeat mutations. Historical failed jobs remain historical; the automatic repair loop applies to newly submitted builds.

`read_rust_reference` gives the owner, capability builder and repair model read-only access to the cached Serenity/Poise SDK source for the exact version in `Cargo.lock`. Omit the path to list files, then read/search the relevant type or method. This helps avoid inventing fields such as `PartialGuild.member_count`; Discord REST documentation alone does not describe the Rust SDK's types. The reference reader cannot read arbitrary host paths or credentials.

Supported edits cover Rust source/tests, SQL migrations, `Cargo.toml`, `Cargo.lock`, and this README. The update pipeline, Docker configuration, credentials, and files outside that project are not editable through the AI. New migrations must remain backward-compatible with the previous binary. Existing migration files are immutable in the update API. Startup tolerates migration-ledger entries from newer releases while still verifying checksums of known migrations, so a compatible additive migration does not prevent rollback.

Successful updates and source snapshots persist in Docker volumes, not the host checkout. Rebuilding from a changed host source tree deliberately installs that new image source as the baseline. Back up the data and updater-state volumes if you want to preserve learned memory and source revisions before replacing the deployment.

Member-join welcomes use the native `welcome_configure` tool, so the owner can inspect or change the channel, title, description, color, mentions or enabled state by talking to the AI. Configuration persists per server. The existing Astral welcome is retained for its verified server and channel; other servers receive no welcome until configured. Templates support `{username}`, `{mention}`, `{count}` and `{member_count_sentence}`. The sentence describes the current server total rather than a lifetime joining rank: it uses the owned Gateway total, labels a count-aware REST fallback as approximate, and omits an unavailable count. Missing counts are never replaced with zero, and the joining member is not counted twice. Cache references are released before async work. Each delivery rechecks channel membership and bot permissions; only the joining member can be mentioned. Join timestamps deduplicate deliveries across restarts, and uncertain writes are never automatically repeated. `welcome_configure` also returns the live count with its source, a preview that is never posted, and recent delivery outcomes. Ask “montre le compteur actuel et l’aperçu de bienvenue” to inspect it. Guild create/delete and member join/leave events update a local `/tmp/botai-member-counts.json` diagnostic snapshot; this file is never a count source. Existing welcome messages retain their historical contents. Public chat commands remain unchanged; `/review` is owner-only.

The update worker runs `cargo check --locked --all-targets --message-format=json` before protected policy tests. This catches binary/test compilation failures, including a non-Send Gateway handler, without mislabelling them as security-policy failures. Repair feedback preserves primary compiler errors and suggestions before long trait traces, includes relevant installed SDK excerpts for guild/count failures, and explains how to copy owned values before awaiting. Protected policy checks, the test suite, Clippy and a release build still run after every repair; the two-attempt limit remains. Image deployments may have their own verified completion receipt and full diff. A historical failed attempt can link to that deployed fix while retaining its original failed outcome.

## Local development and verification

Rust **1.94 or newer** is required. With `.env` configured, `cargo run --locked` runs the bot without Docker. Live code updates additionally require the worker and `BOTAI_UPDATER_URL` pointing to it; Compose configures this automatically. Standalone local runs still support conversations and server management.

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s deployment -p 'test_*.py' -v
```

The tests cover owner enforcement, three public commands plus the owner-only review command, conversation isolation, persistent lessons/workflows, direct execution of owner requests, real embed payloads and edits, embed limits/permissions, owner-only documentation research, rejection of public management, exact targets, failures, provider requests, and the isolated update pipeline. Mock HTTP tests need localhost access. Opt-in model checks verify embed payloads, working ticket menus, ticket templates, voice controls, self-nicknames and capability-builder selection using the configured Anthropic key. Most use mocked Discord; the separate live connection case requires `BOTAI_SMOKE_GUILD_ID` as described below. No messages or code updates are posted. Chat history is in memory, limited to 20 messages per conversation, with ten AI requests per minute per user, four concurrent AI requests, and eight ordinary chat/tool rounds per request (capability planning has its own bounded 24-round budget). Neither failed Discord writes nor model requests silently switch providers or retry uncertain actions.

To include the live connection check, set `BOTAI_SMOKE_GUILD_ID` to an installed server ID and run `BOTAI_SMOKE_GUILD_ID=YOUR_SERVER_ID cargo test --locked live_model_ -- --ignored --test-threads=1`. Most cases use mocked Discord. The live case permits only identity and server-metadata GET requests through an explicit allowlist, verifies the real Claude → owner-tool dispatcher → Discord REST path, and rejects all mutations and message/history reads. It starts no extra Gateway session. The exact French welcome-template request is also covered with a deleted panel message in the fixture.
