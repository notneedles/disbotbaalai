# botai

A Discord bot written in Rust ([Poise](https://github.com/serenity-rs/poise) + [Claude](https://platform.claude.com/docs/en/agents-and-tools/tool-use/overview)). Everyone can chat with it, and members can ask it to moderate within their own Discord permissions. Its owner can run a whole server by talking to it: channels, roles, moderation, tickets, welcome messages, scheduled reports, and even new features that the bot writes, tests and deploys itself.

## Features

- **Chat for everyone**: `/chat`, `/help`, `/reset`, or just mention the bot or reply to it.
- **Moderation for members**: nicknames, kick, ban, timeout and roles, limited to what each member's own Discord permissions and role allow.
- **Server administration by conversation** (owner only): channels and categories, roles and permissions, moderation, nicknames, messages, pins, invites, threads, forum posts, voice and Stage controls, scheduled events, AutoMod rules, emoji and webhooks.
- **Its own server profile** (owner only): attach an image and ask it to change its avatar or banner on the server, or give it a bio. The global profile stays in the Discord Developer Portal.
- **Message cards and embeds**: modern Discord cards with buttons by default, classic embeds on request, and exact copies of an existing embed from a message link.
- **Tickets**: panels with a menu or buttons, private ticket channels, assignment, priorities and text transcripts.
- **Welcomes and automation**: join messages, reminders, daily digests, inactivity alerts and an automatic join role. These run without AI calls.
- **Server review**: `/review` gives an honest read-only assessment of the server with suggested fixes.
- **Jobs and templates**: multi-step management jobs that survive restarts, reusable templates with parameters, channel/role aliases and configuration snapshots.
- **Memory**: lessons ("remember that…") and saved workflows.
- **Self-updates**: ask it to learn a missing capability and it edits its own source, which an isolated worker builds, tests and deploys with automatic rollback.
- **Spending limit**: a monthly AI budget with alerts.

## Quick start

1. Create an application in the [Discord Developer Portal](https://discord.com/developers/applications), add a bot, and enable **Message Content Intent** and **Server Members Intent**.
2. Invite it with the `bot` and `applications.commands` scopes:
   `https://discord.com/oauth2/authorize?client_id=YOUR_APP_ID&scope=bot+applications.commands&permissions=8`
   (`permissions=8` is Administrator; grant less if you prefer.) Place the bot's role above the roles and members it should manage.
3. Copy `.env.example` to `.env`, fill it in, and keep it private (`chmod 600 .env`).
4. Start it:

   ```bash
   docker compose up -d --build
   docker compose logs --tail=50 botai updater
   ```

The log line `botai connected; owner access is fixed` means it is online.

### Configuration

| Variable | Required | Purpose |
|---|---|---|
| `DISCORD_TOKEN` | yes | The bot token. |
| `OWNER_IDS` | yes | Discord user IDs that may administer through the bot, separated by commas. |
| `ANTHROPIC_API_KEY` | yes | Key for the Claude API. |
| `BOTAI_UPDATER_TOKEN` | with Docker | Internal token between the bot and its update worker. Generate one with `openssl rand -hex 32`. |
| `DATABASE_URL` | no | SQLite location. Defaults to `sqlite://data/botai.db`. |
| `RUST_LOG` | no | Log level. Defaults to `botai=info`. |
| `TEST_GUILD_ID` | no | Registers slash commands in one test server instead of globally. |

After editing `.env`, run `docker compose up -d --force-recreate`.

## Who is the owner

Put your own Discord user ID in `OWNER_IDS`. To find it, turn on Developer Mode in Discord (Settings → Advanced), right-click your name and choose **Copy User ID**.

Only those IDs can administer servers, teach lessons, run jobs or update the bot's code. The list is read once at startup. It cannot be changed from Discord, and the bot's self-updates cannot change it either.

## What other members can do

Anyone can chat. In a server, a member can also ask the bot to moderate, and the bot acts only if Discord would let that member do the same thing by hand:

| Request | Permission the member needs | Role rule |
|---|---|---|
| Change their own nickname | Change Nickname | none |
| Change someone else's nickname | Manage Nicknames | target below the member |
| Kick | Kick Members | target below the member |
| Ban, unban | Ban Members | for a ban, target below the member |
| Time out, end a timeout | Timeout Members | target below the member |
| Give or remove a role | Manage Roles | role below the member's highest role |

- "Below" means a strictly lower highest role. The server owner and administrators hold every permission, but only the server owner is exempt from the role rule, and nobody can act on the server owner.
- The bot has to be able to do it too: it needs the same permission and a role above the target. Discord never lets a bot rename or moderate the server owner.
- These checks run in code on the member's real Discord roles. The AI cannot skip them, and what a message claims does not count.
- Each action appears in the server's audit log with the name of the member who asked.

Everything else stays reserved for the owner.

## Using it

Mention the bot or reply to one of its messages. Once the owner starts a conversation, their next messages in that channel continue it for ten minutes without another mention. In DMs, ask it to list its servers and pick one first.

```text
/review focus: security and onboarding
@botai Create a text channel called project-updates under Projects.
Lock #general for everyone, then clone it as project-chat.
Move member 123456789012345678 to the Meeting voice channel and mute them.
Create a support panel in #support with Support and Report topics, tickets under the Support category.
Assign ticket <ticket_id> to @staff and set its priority to urgent.
Give new members the Member role automatically.
Send a server digest to #staff daily at 09:00 Europe/Paris.
Remember that announcements belong in #announcements.
Create a project category, a discussion channel and a helper role as one management job.
Show configuration snapshots and restore snapshot <snapshot_id>.
Learn how to add reactions and add it to your tools.
How is the code update going?
AI budget
```

How it behaves:

- **No confirmation step.** An owner request, or a member's moderation request, runs immediately. The bot asks only when a target or intent is ambiguous.
- **Discord rules still apply.** The bot needs the matching permission and a high enough role for each action.
- **It stops at the first failure.** A write with an uncertain outcome is never repeated automatically.
- **Mentions are suppressed.** Only the person who asked can be pinged, and only when they ask for it.
- **Limits.** 20 messages of history per conversation (in memory), 10 AI requests per minute per user, 4 concurrent requests, 8 tool rounds per request.

## AI model and cost

The bot calls `claude-haiku-5-5` at `medium` effort through the Anthropic Messages API. The fixed part of each prompt and every tool loop use prompt caching. There is no fallback model and no automatic retry.

The bot keeps its own ledger with a default limit of **$100 per UTC month**:

- Each call first reserves the most it could cost, then records the real usage at the [published rates](https://platform.claude.com/docs/en/about-claude/pricing).
- Calls with an unknown outcome keep their reservation until the owner reconciles them.
- `AI budget` and `set AI budget <dollars>` work without an AI call. Alerts at 80%, 90% and 100% are optional.
- Tickets, welcomes and automation keep working when the budget is exhausted.

The ledger is an estimate for this bot only. It is not your account invoice, so keep a spending limit in the Claude Console as well.

## Self-updates

When the owner asks for a missing capability, a builder reads the current source, writes the change with tests, and submits it to a separate worker container. The worker:

1. formats and compiles the candidate,
2. runs a protected policy test, the full test suite and Clippy,
3. builds a release binary.

The running bot stays online throughout. If everything passes, the supervisor restarts on the new binary and rolls back unless it reconnects to Discord within 90 seconds. A failed build gets up to two automatic repair attempts and never touches the running version. The request that led to an update is not replayed: send it again once the bot says the update is live.

The builder can edit Rust source and tests, new SQL migrations, `Cargo.toml`, `Cargo.lock` and this README. It cannot edit the update pipeline, the Docker setup or `.env`. The worker has no Discord token, no Anthropic key and no access to the database.

## Deployment notes

- Both containers run as an unprivileged user with a read-only filesystem, no Docker socket and no published ports.
- The `botai-data` volume holds the SQLite database (memory, jobs, tickets, ledger). The other volumes hold update history and build caches.
- `docker compose down` keeps the volumes. Adding `--volumes` deletes them, including memory and self-updates.
- Rebuilding from a changed source tree replaces the self-updated code with that source as the new baseline.

## Development

Rust **1.94** or newer. With `.env` filled in, `cargo run --locked` runs the bot without Docker; self-updates need the worker, which Compose sets up.

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s deployment -p 'test_*.py'
```

Opt-in checks call the real Claude API with Discord mocked. They post nothing and cost a few cents:

```bash
cargo test --locked live_model_ -- --ignored --test-threads=1 --skip live_model_reaches_real_discord
```

`live_model_reaches_real_discord` additionally needs `BOTAI_SMOKE_GUILD_ID` set to a server the bot is in. It makes read-only requests to Discord.

## License

[MIT](LICENSE)
