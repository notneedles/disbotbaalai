use botai::{
    ai::Anthropic,
    commands::{self, Data},
    config::Config,
    discord::DiscordRest,
    engine::Engine,
    security::{owner_ids, set_owners},
    store::Store,
    update_repair::UpdateRepair,
    updater::UpdaterClient,
};
use poise::serenity_prelude as serenity;
use std::{future::Future, sync::Arc};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    set_owners(&config.owners)?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "botai=info".into()),
        )
        .init();
    let store = Store::open(&config.database_url).await?;
    let rest = Arc::new(DiscordRest::new(config.discord_token.clone())?);
    let mut secrets = vec![config.discord_token.clone(), config.anthropic_key.clone()];
    if let Ok(token) = std::env::var("BOTAI_UPDATER_TOKEN") {
        secrets.push(token);
    }
    let budget = botai::budget::Budget::new(store.clone());
    budget.recover().await?;
    let model = Arc::new(Anthropic::new(config.anthropic_key.clone())?.with_budget(budget));
    let mut engine = Engine::new(store, rest.clone(), model.clone(), secrets.clone());
    if let Some(updater) = UpdaterClient::from_env()? {
        let updater = Arc::new(updater);
        tokio::spawn(UpdateRepair::new(model, updater.clone(), secrets).run());
        engine.set_updater(updater);
    }
    let engine = Arc::new(engine);
    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: commands::all(),
            owners: owner_ids()
                .iter()
                .map(|id| serenity::UserId::new(*id))
                .collect(),
            initialize_owners: false,
            on_error: |error| Box::pin(commands::on_error(error)),
            event_handler: |framework, event| Box::pin(commands::event_handler(framework, event)),
            ..Default::default()
        })
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                rest.set_bot_id(ready.user.id.get());
                engine.attach_gateway_cache(ctx.cache.clone());
                if let Some(guild) = config.test_guild {
                    let commands =
                        poise::builtins::create_application_commands(&framework.options().commands);
                    serenity::GuildId::new(guild)
                        .set_commands(&ctx.http, commands)
                        .await?;
                } else {
                    poise::builtins::register_globally(ctx, &framework.options().commands).await?;
                    let guilds: Vec<_> = ready.guilds.iter().map(|guild| guild.id).collect();
                    let http = ctx.http.clone();
                    let failures = clear_guild_commands(guilds, move |id| {
                        let http = http.clone();
                        async move { id.set_commands(&http, Vec::new()).await.map(|_| ()) }
                    })
                    .await;
                    for (guild, error) in failures {
                        tracing::warn!(
                            guild = guild.get(),
                            error = %engine.clean(&error.to_string()),
                            "Could not clear stale guild commands; continuing"
                        );
                    }
                }
                if let Err(error)=botai::welcome::write_count_snapshot(&ctx.cache) {
                    tracing::warn!(error=%engine.clean(&error.to_string()),"Initial member-count snapshot failed");
                }
                engine.start_background().await?;
                if let Ok(path) = std::env::var("BOTAI_READY_FILE") {
                    std::fs::write(path, b"ready")?;
                }
                tracing::info!(
                    bot_id = ready.user.id.get(),
                    version = env!("CARGO_PKG_VERSION"),
                    "botai connected; owner access is fixed"
                );
                Ok(Data { engine })
            })
        })
        .build();
    let intents = serenity::GatewayIntents::GUILDS
        | serenity::GatewayIntents::GUILD_MESSAGES
        | serenity::GatewayIntents::DIRECT_MESSAGES
        | serenity::GatewayIntents::MESSAGE_CONTENT
        | serenity::GatewayIntents::GUILD_MEMBERS;
    let mut client = serenity::ClientBuilder::new(config.discord_token, intents)
        .framework(framework)
        .await?;
    let manager = client.shard_manager.clone();
    let stopped = tokio::select! {
        result=client.start()=>Some(result),
        _=tokio::signal::ctrl_c()=>{tracing::info!("Shutting down");manager.shutdown_all().await;None}
    };
    exit_status(stopped)
}

/// `None` means a shutdown signal was received; any client stop on its own is a failure.
fn exit_status(stopped: Option<Result<(), serenity::Error>>) -> anyhow::Result<()> {
    match stopped {
        None => Ok(()),
        Some(Err(_)) => Err(anyhow::anyhow!(
            "Discord gateway stopped. Check the token, privileged intents, and network connectivity."
        )),
        Some(Ok(())) => Err(anyhow::anyhow!(
            "Discord gateway stopped without a shutdown request, usually after a failed startup setup. See the logged error."
        )),
    }
}

/// Runs `clear` for every guild, even when some fail, and returns the failures.
async fn clear_guild_commands<G, E, F, Fut>(
    guilds: impl IntoIterator<Item = G>,
    mut clear: F,
) -> Vec<(G, E)>
where
    G: Copy,
    F: FnMut(G) -> Fut,
    Fut: Future<Output = Result<(), E>>,
{
    let mut failures = Vec::new();
    for guild in guilds {
        if let Err(error) = clear(guild).await {
            failures.push((guild, error));
        }
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn only_a_requested_shutdown_exits_successfully() {
        assert!(exit_status(None).is_ok());
        assert!(exit_status(Some(Ok(()))).is_err());
        assert!(exit_status(Some(Err(serenity::Error::Other("gateway closed")))).is_err());
    }

    #[tokio::test]
    async fn one_failing_guild_does_not_stop_the_others() {
        let attempted = RefCell::new(Vec::new());
        let failures = clear_guild_commands([1_u64, 2, 3], |guild| {
            attempted.borrow_mut().push(guild);
            async move {
                if guild == 2 {
                    Err("403 Missing Access")
                } else {
                    Ok(())
                }
            }
        })
        .await;
        assert_eq!(attempted.into_inner(), vec![1, 2, 3]);
        assert_eq!(failures, vec![(2, "403 Missing Access")]);
    }
}
