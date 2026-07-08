use crate::config;
use crate::discord::command;
use crate::{log_err, log_info, log_warn};
use serenity::async_trait;
use serenity::model::application::Interaction;
use serenity::model::channel::Message;
use serenity::model::gateway::Ready;
use serenity::prelude::*;

struct Handler;

#[async_trait]
impl EventHandler for Handler {
    async fn ready(&self, ctx: Context, ready: Ready) {
        log_info!("{} is connected and ready!", ready.user.name);
        if let Err(e) = command::register_commands(&ctx).await {
            log_err!("Failed to register commands: {}", e);
        }
    }

    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        command::interaction_create(ctx, interaction).await;
    }

    async fn message(&self, ctx: Context, msg: Message) {
        log_info!("Receive a message {}", msg.content);
        // Ignore messages sent by the bot itself to prevent infinite loops
        if msg.author.bot {
            return;
        }
        command::handle_message(ctx, msg).await;
    }
}

pub async fn client() {
    let token = config::discord_token();
    if token.is_empty() {
        log_warn!("DISCORD_TOKEN not set, skipping Discord bot");
        return;
    }
    let intents = GatewayIntents::GUILD_MESSAGES
        | GatewayIntents::DIRECT_MESSAGES
        | GatewayIntents::MESSAGE_CONTENT
        | GatewayIntents::GUILDS;
    let mut client = Client::builder(token, intents)
        .event_handler(Handler)
        .await
        .expect("Err creating Discord client");
    if let Err(why) = client.start().await {
        log_err!("Discord client error: {:?}", why);
    }
}
