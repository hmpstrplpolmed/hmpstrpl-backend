use crate::ai::AIService;
use crate::spotify::SpotifyService;
use crate::{log_err, log_info, log_warn};
use serenity::builder::{
    CreateCommand, CreateCommandOption, CreateInteractionResponse,
    CreateInteractionResponseFollowup, CreateInteractionResponseMessage,
};
use serenity::model::application::{CommandOptionType, Interaction};
use serenity::model::channel::Message;
use serenity::model::id::UserId;
use serenity::prelude::*;
use std::time::Instant;

fn help_text(bot_name: &str) -> String {
    let cmds = vec![
        "• `test` - Cek bot",
        "• `sapa` - Bot menyapamu",
        "• `ping` - Cek latency bot",
        "• `help` - Menampilkan list command",
        "• `ask <message>` - Chat dengan AI (Groq + Gemini)",
        "• `carimusic <music>` - Cari musik di Spotify",
    ];
    format!(
        "📋 **Daftar Command:**\n{}\n\nKetik `@{} <command>` untuk menjalankan.",
        cmds.join("\n"),
        bot_name
    )
}

/// Answer a message that has image attachments using the vision model. The
/// exchange is saved to memory so later text chats stay coherent.
async fn handle_vision(ctx: &Context, msg: &Message, prompt: &str, media: Vec<MediaFile>) {
    let _typing = msg.channel_id.start_typing(&ctx.http);
    log_info!("[Vision] {} file(s) from {}", media.len(), msg.author.name);
    let inline: Vec<(String, String)> = media.iter().map(MediaFile::as_inline).collect();
    let (_ok, answer) = AIService::vision(prompt, &inline).await;

    let chunks = AIService::split_long_message(&answer);
    for (i, chunk) in chunks.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        if let Err(e) = msg.channel_id.say(&ctx.http, chunk).await {
            log_err!("Failed to send vision response: {}", e);
        }
    }

    // Persist so the text chat remembers this happened.
    let guild_id = msg
        .guild_id
        .map(|g| g.to_string())
        .unwrap_or_else(|| "dm".into());
    let user_id = msg.author.id.to_string();
    let user_note = format!("[mengirim {} lampiran] {}", media.len(), prompt);
    let _ = tokio::task::spawn_blocking(move || {
        crate::ai::memory::append_turn(&guild_id, &user_id, "user", &user_note);
        crate::ai::memory::append_turn(&guild_id, &user_id, "assistant", &answer);
    })
    .await;
}

/// A downloaded attachment kept in memory: raw bytes (for storing to disk) plus
/// the metadata the vision model and DB need.
struct MediaFile {
    filename: String,
    mime: String,
    bytes: Vec<u8>,
}

impl MediaFile {
    /// `(mime_type, base64)` pair as the vision model expects.
    fn as_inline(&self) -> (String, String) {
        (self.mime.clone(), base64_encode(&self.bytes))
    }
}

/// Download the message's supported attachments (images + PDFs), capped to bound
/// payload size. PDFs are read by the multimodal model just like images.
async fn collect_media_attachments(msg: &Message) -> Vec<MediaFile> {
    let mut out = Vec::new();
    for att in &msg.attachments {
        let ext = att
            .filename
            .rsplit('.')
            .next()
            .map(|e| e.to_ascii_lowercase());
        let ct = att.content_type.as_deref().unwrap_or("");
        let is_image = ct.starts_with("image/")
            || matches!(
                ext.as_deref(),
                Some("png" | "jpg" | "jpeg" | "gif" | "webp")
            );
        let is_pdf = ct.starts_with("application/pdf") || ext.as_deref() == Some("pdf");
        if !is_image && !is_pdf {
            continue;
        }
        match att.download().await {
            Ok(bytes) => {
                let mime = att.content_type.clone().unwrap_or_else(|| {
                    if is_pdf {
                        "application/pdf"
                    } else {
                        "image/png"
                    }
                    .to_string()
                });
                out.push(MediaFile {
                    filename: att.filename.clone(),
                    mime,
                    bytes,
                });
            }
            Err(e) => log_err!("Failed to download attachment {}: {}", att.filename, e),
        }
        if out.len() >= 4 {
            break;
        }
    }
    out
}

/// Persist freshly-uploaded attachments to disk + DB (off the async worker) so a
/// later mention in the same channel can reuse them as context.
async fn store_media(msg: &Message, media: &[MediaFile]) {
    let guild_id = msg
        .guild_id
        .map(|g| g.to_string())
        .unwrap_or_else(|| "dm".into());
    let user_id = msg.author.id.to_string();
    let channel_id = msg.channel_id.to_string();
    let message_id = msg.id.to_string();
    // Clone the little bits we need into an owned payload for the blocking task.
    let files: Vec<(String, String, Vec<u8>)> = media
        .iter()
        .map(|m| (m.filename.clone(), m.mime.clone(), m.bytes.clone()))
        .collect();
    let _ = tokio::task::spawn_blocking(move || {
        for (filename, mime, bytes) in &files {
            crate::ai::attachments::save(
                &guild_id,
                &user_id,
                &channel_id,
                &message_id,
                filename,
                mime,
                bytes,
            );
        }
    })
    .await;
}

/// Load the most recent stored attachments for this user+channel (within the
/// context window) as vision-ready `MediaFile`s. Empty if none/expired.
async fn recent_media(msg: &Message) -> Vec<MediaFile> {
    let guild_id = msg
        .guild_id
        .map(|g| g.to_string())
        .unwrap_or_else(|| "dm".into());
    let user_id = msg.author.id.to_string();
    let channel_id = msg.channel_id.to_string();
    tokio::task::spawn_blocking(move || {
        crate::ai::attachments::recent(&guild_id, &user_id, &channel_id, 4)
            .into_iter()
            .filter_map(|a| {
                crate::ai::attachments::read_bytes(&a.stored_path).map(|bytes| MediaFile {
                    filename: a.filename,
                    mime: a.mime_type,
                    bytes,
                })
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// Standard base64 encoding (no external crate).
fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            T[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Natural conversation with per-member memory + tool-calling. Used for mentions
/// so the bot "remembers" each member and can search music / the web on demand.
async fn handle_chat(ctx: &Context, msg: &Message, prompt: &str) {
    let _typing = msg.channel_id.start_typing(&ctx.http);
    let guild_id = msg
        .guild_id
        .map(|g| g.to_string())
        .unwrap_or_else(|| "dm".into());
    let user_id = msg.author.id.to_string();
    let username = msg.author.name.clone();

    let reply_text = crate::ai::chat::chat(&guild_id, &user_id, &username, prompt).await;

    let chunks = AIService::split_long_message(&reply_text);
    for (i, chunk) in chunks.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        if let Err(e) = msg.channel_id.say(&ctx.http, chunk).await {
            log_err!("Failed to send AI chat response: {}", e);
        }
    }
}

/// Chat entrypoint that first checks for a file the user uploaded recently in
/// this channel. If one exists (within the context window), the question is
/// answered by the vision model using that file as context — so a follow-up like
/// "coba buat implementasinya" still refers to the earlier PDF/image. Otherwise
/// it falls back to the normal text tool-calling chat.
async fn handle_chat_with_context(ctx: &Context, msg: &Message, prompt: &str) {
    let media = recent_media(msg).await;
    if !media.is_empty() {
        log_info!(
            "[Vision] reusing {} stored file(s) as context for {}",
            media.len(),
            msg.author.name
        );
        handle_vision(ctx, msg, prompt, media).await;
    } else {
        handle_chat(ctx, msg, prompt).await;
    }
}

async fn handle_carimusic(ctx: &Context, msg: &Message, query: &str) -> String {
    let _t = msg.channel_id.start_typing(&ctx.http);
    let mut spotify = SpotifyService::new();
    let result = spotify.search_track(query).await;
    match result {
        Ok(data) => {
            let title = data["title"].as_str().unwrap_or("Unknown");
            let artist = data["artist"].as_str().unwrap_or("");
            let duration = data["duration"].as_str().unwrap_or("");
            let url = data["url"].as_str().unwrap_or("");
            format!(
                "✅ **{}**\n👤 {}\n⏱️ {}\n🔗 {}",
                title, artist, duration, url
            )
        }
        Err(e) => format!("❌ Gagal mencari musik: {}", e),
    }
}

/// Send a plain message to the channel, logging (instead of silently dropping)
/// any failure — a failed send is almost always a missing "Send Messages"
/// permission for the bot in that channel.
async fn reply(ctx: &Context, msg: &Message, text: impl Into<String>) {
    if let Err(e) = msg.channel_id.say(&ctx.http, text.into()).await {
        log_err!(
            "Failed to send message to channel {}: {} \
             (does the bot have the 'Send Messages' permission there?)",
            msg.channel_id,
            e
        );
    }
}

/// Remove the bot's mention token (`<@id>` / `<@!id>`) from anywhere in the
/// message and return the remaining text with whitespace collapsed. So both
/// `@Plana help` and `halo @Plana apa kabar` yield usable text.
fn strip_mention(content: &str, bot_id: UserId) -> String {
    let m1 = format!("<@{}>", bot_id);
    let m2 = format!("<@!{}>", bot_id);
    content
        .replace(&m1, " ")
        .replace(&m2, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub async fn handle_message(ctx: Context, msg: Message) {
    let guild_name = msg
        .guild_id
        .and_then(|gid| ctx.cache.guild(gid))
        .map(|g| g.name.clone())
        .unwrap_or_else(|| "DM".into());

    log_info!(
        "[MSG] {} #{} | {} ({}): {}",
        guild_name,
        msg.channel_id,
        msg.author.name,
        msg.author.id,
        msg.content
    );

    if msg.author.bot {
        return;
    }
    let (bot_id, bot_name) = {
        let me = ctx.cache.current_user();
        (me.id, me.name.clone())
    };

    // `mentions` is delivered by Discord even without the Message Content
    // intent, but `content` is empty without it. Detect the mention via the
    // parsed list so we still react even if the raw text is unavailable.
    let mentioned = msg.mentions.iter().any(|u| u.id == bot_id)
        || msg.content.contains(&format!("<@{}>", bot_id))
        || msg.content.contains(&format!("<@!{}>", bot_id));
    if !mentioned {
        return;
    }

    log_info!(
        "[Mention] from {} ({}): content={:?}",
        msg.author.name,
        msg.author.id,
        msg.content
    );

    let rest = strip_mention(&msg.content, bot_id);

    // If the message carries image/PDF attachments, solve it with the vision
    // model (Gemma/Gemini) instead of the text tool-calling chat. The files are
    // also stored (disk + DB) so a follow-up mention can reuse them as context.
    if !msg.attachments.is_empty() {
        let media = collect_media_attachments(&msg).await;
        if !media.is_empty() {
            store_media(&msg, &media).await;
            let prompt = if rest.trim().is_empty() {
                "Tolong jelaskan gambar/file ini.".to_string()
            } else {
                rest.clone()
            };
            handle_vision(&ctx, &msg, &prompt, media).await;
            return;
        }
    }

    if rest.is_empty() {
        // Mentioned with no text. Empty `content` means the Message Content
        // intent isn't delivering; otherwise it's a bare "@Plana" greeting.
        if msg.content.trim().is_empty() {
            log_warn!(
                "Mentioned but message content is empty — enable the \
                 'Message Content Intent' in the Discord Developer Portal \
                 and restart the bot."
            );
            reply(&ctx, &msg, help_text(&bot_name)).await;
        } else {
            reply(
                &ctx,
                &msg,
                format!(
                    "👋 Halo <@{}>! Ada yang bisa kubantu? Ketik `help` untuk daftar command.",
                    msg.author.id
                ),
            )
            .await;
        }
        return;
    }
    let parts: Vec<&str> = rest.splitn(2, |c: char| c.is_whitespace()).collect();
    let cmd = parts.first().unwrap_or(&"");
    let arg = parts.get(1).unwrap_or(&"").trim();

    log_info!("[Mention Command] {} from {}", cmd, msg.author.name);

    match *cmd {
        "test" => {
            reply(&ctx, &msg, "👋 This bot uses Rust programming language!").await;
        }
        "sapa" => {
            reply(
                &ctx,
                &msg,
                format!("👋 Halo <@{}>! Selamat datang!", msg.author.id),
            )
            .await;
        }
        "ping" => {
            let now = Instant::now();
            match msg.channel_id.say(&ctx.http, "🏓 Pong!").await {
                Ok(mut replied) => {
                    let elapsed = now.elapsed().as_millis();
                    let _ = replied
                        .edit(
                            &ctx.http,
                            serenity::builder::EditMessage::new()
                                .content(format!("🏓 Pong! Latency: {}ms", elapsed.min(9999))),
                        )
                        .await;
                }
                Err(e) => log_err!("Failed to send ping: {}", e),
            }
        }
        "help" => {
            reply(&ctx, &msg, help_text(&bot_name)).await;
        }
        "ask" => {
            if arg.is_empty() {
                reply(&ctx, &msg, "❌ Pesan tidak boleh kosong!").await;
            } else {
                handle_chat_with_context(&ctx, &msg, arg).await;
            }
        }
        "carimusic" => {
            if arg.is_empty() {
                reply(&ctx, &msg, "❌ Harap masukkan judul musik!").await;
            } else {
                let resp = handle_carimusic(&ctx, &msg, arg).await;
                reply(&ctx, &msg, resp).await;
            }
        }
        // Not a known command — treat the whole message as an AI chat prompt
        // so mentions are interactive (e.g. "halo @Plana apa kabar"). Reuses a
        // recently-uploaded file as context when present.
        _ => {
            handle_chat_with_context(&ctx, &msg, &rest).await;
        }
    }
}

// ── Slash command handler ──────────────────────────────────────────────

pub async fn interaction_create(ctx: Context, interaction: Interaction) {
    if let Interaction::Command(command) = interaction {
        log_info!(
            "[Slash Command] /{} from {} ({})",
            command.data.name,
            command.user.name,
            command.user.id
        );
        let content = match command.data.name.as_str() {
            "test" => "👋 This bot uses Rust programming language!".to_string(),
            "sapa" => {
                let user = &command.user;
                format!("👋 Halo <@{}>! Selamat datang!", user.id)
            }
            "ping" => {
                let ping = Instant::now();
                if let Err(e) = command
                    .create_response(
                        &ctx.http,
                        CreateInteractionResponse::Message(
                            CreateInteractionResponseMessage::new().content("🏓 Pong!"),
                        ),
                    )
                    .await
                {
                    log_err!("Failed to respond to /ping: {}", e);
                    return;
                }
                let elapsed = ping.elapsed().as_millis();
                if let Err(e) = command
                    .edit_response(
                        &ctx.http,
                        serenity::builder::EditInteractionResponse::new()
                            .content(format!("🏓 Pong! Latency: {}ms", elapsed.min(9999))),
                    )
                    .await
                {
                    log_err!("Failed to edit /ping response: {}", e);
                }
                return;
            }
            "help" => {
                let bot_name = ctx.cache.current_user().name.clone();
                help_text(&bot_name)
            }
            "ask" => {
                let prompt = command
                    .data
                    .options
                    .first()
                    .and_then(|o| o.value.as_str())
                    .unwrap_or("");
                if prompt.is_empty() {
                    "❌ Pesan tidak boleh kosong!".to_string()
                } else {
                    if let Err(e) = command
                        .create_response(
                            &ctx.http,
                            CreateInteractionResponse::Defer(
                                CreateInteractionResponseMessage::new(),
                            ),
                        )
                        .await
                    {
                        log_err!("Failed to defer /ask response: {}", e);
                        return;
                    }
                    let (success, response) = AIService::send_request(prompt).await;
                    let msg = if success { response } else { response };
                    let chunks = AIService::split_long_message(&msg);
                    let first = chunks.first().cloned().unwrap_or_default();
                    if let Err(e) = command
                        .edit_response(
                            &ctx.http,
                            serenity::builder::EditInteractionResponse::new().content(first),
                        )
                        .await
                    {
                        log_err!("Failed to edit AI response: {}", e);
                    }
                    for chunk in chunks.iter().skip(1) {
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        if let Err(e) = command
                            .create_followup(
                                &ctx.http,
                                CreateInteractionResponseFollowup::new().content(chunk),
                            )
                            .await
                        {
                            log_err!("Failed to send followup AI response: {}", e);
                        }
                    }
                    return;
                }
            }
            "carimusic" => {
                let query = command
                    .data
                    .options
                    .first()
                    .and_then(|o| o.value.as_str())
                    .unwrap_or("");
                if query.is_empty() {
                    "❌ Harap masukkan judul musik!".to_string()
                } else {
                    if let Err(e) = command
                        .create_response(
                            &ctx.http,
                            CreateInteractionResponse::Defer(
                                CreateInteractionResponseMessage::new(),
                            ),
                        )
                        .await
                    {
                        log_err!("Failed to defer /carimusic response: {}", e);
                        return;
                    }
                    let mut spotify = SpotifyService::new();
                    let result = spotify.search_track(query).await;
                    let msg = match result {
                        Ok(data) => {
                            let title = data["title"].as_str().unwrap_or("Unknown");
                            let artist = data["artist"].as_str().unwrap_or("");
                            let duration = data["duration"].as_str().unwrap_or("");
                            let url = data["url"].as_str().unwrap_or("");
                            format!(
                                "✅ **{}**\n👤 {}\n⏱️ {}\n🔗 {}",
                                title, artist, duration, url
                            )
                        }
                        Err(e) => format!("❌ Gagal mencari musik: {}", e),
                    };
                    if let Err(e) = command
                        .edit_response(
                            &ctx.http,
                            serenity::builder::EditInteractionResponse::new().content(msg),
                        )
                        .await
                    {
                        log_err!("Failed to edit Spotify response: {}", e);
                    }
                    return;
                }
            }
            _ => format!("❌ Command `{}` tidak dikenal!", command.data.name),
        };
        let msg = CreateInteractionResponseMessage::new().content(content);
        let resp = CreateInteractionResponse::Message(msg);
        if let Err(why) = command.create_response(&ctx.http, resp).await {
            log_err!("Cannot respond to slash command: {:?}", why);
        }
    }
}

pub async fn register_commands(ctx: &Context) -> Result<(), serenity::Error> {
    let cmds = vec![
        CreateCommand::new("test").description("Cek bot"),
        CreateCommand::new("sapa").description("Bot akan menyapamu"),
        CreateCommand::new("ping").description("Cek latency bot"),
        CreateCommand::new("help").description("Menampilkan list command"),
        CreateCommand::new("ask")
            .description("Chat dengan AI (Groq + Gemini)")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "message",
                    "Pesan yang ingin ditanyakan",
                )
                .required(true),
            ),
        CreateCommand::new("carimusic")
            .description("Cari musik di Spotify")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "music",
                    "Judul musik yang ingin dicari",
                )
                .required(true),
            ),
    ];
    let registered = ctx.http.create_global_commands(&cmds).await?;
    log_info!("Registered {} global slash commands", registered.len());
    Ok(())
}
