use crate::ai::AIService;
use crate::config;
use crate::server::http::{Request, Response};
use crate::spotify::SpotifyService;
use serde_json::{Value, json};

fn verify_signature(raw_body: &[u8], signature: &str, timestamp: &str, public_key: &str) -> bool {
    use ed25519_dalek::Verifier;
    let pub_bytes = match hex::decode(public_key) {
        Ok(b) => b,
        Err(_) => return false,
    };
    let sig_bytes = match hex::decode(signature) {
        Ok(b) => b,
        Err(_) => return false,
    };
    let arr32: [u8; 32] = match pub_bytes.try_into() {
        Ok(a) => a,
        Err(_) => return false,
    };
    let arr64: [u8; 64] = match sig_bytes.try_into() {
        Ok(a) => a,
        Err(_) => return false,
    };
    let pub_key = match ed25519_dalek::VerifyingKey::from_bytes(&arr32) {
        Ok(k) => k,
        Err(_) => return false,
    };
    let sig = ed25519_dalek::Signature::from_bytes(&arr64);
    let mut message = timestamp.as_bytes().to_vec();
    message.extend_from_slice(raw_body);
    pub_key.verify(&message, &sig).is_ok()
}

fn interaction_response(data: Value) -> Response {
    let body = serde_json::to_vec(&data).unwrap_or_default();
    Response::new(200, "application/json", body)
}

/// Run a fire-and-forget async task for a deferred interaction follow-up.
///
/// The HTTP server handles each connection on a plain OS thread with **no**
/// ambient Tokio runtime (see `server::net`), so `tokio::task::spawn` here
/// panics with "there is no reactor running". Instead we spin up a dedicated
/// current-thread runtime on its own thread and drive the future to completion.
fn spawn_async<F>(fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    std::thread::spawn(move || {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt.block_on(fut),
            Err(e) => {
                crate::log_err!("Failed to build Tokio runtime for interaction task: {}", e)
            }
        }
    });
}

fn get_option_string(data: &Value, name: &str) -> String {
    data["options"]
        .as_array()
        .and_then(|opts| opts.first())
        .and_then(|o| {
            if o["name"].as_str() == Some(name) || name.is_empty() {
                o["value"].as_str()
            } else {
                None
            }
        })
        .unwrap_or("")
        .to_string()
}

pub fn handle(req: &Request) -> Response {
    let sig = match req.header("x-signature-ed25519") {
        Some(s) => s,
        None => {
            return Response::new(
                401,
                "application/json",
                br#"{"error":"missing signature"}"#.to_vec(),
            );
        }
    };
    let timestamp = match req.header("x-signature-timestamp") {
        Some(t) => t,
        None => {
            return Response::new(
                401,
                "application/json",
                br#"{"error":"missing timestamp"}"#.to_vec(),
            );
        }
    };
    let pub_key = config::discord_public_key();
    if !pub_key.is_empty() && !verify_signature(&req.raw_body, sig, timestamp, pub_key) {
        return Response::new(
            401,
            "application/json",
            br#"{"error":"invalid signature"}"#.to_vec(),
        );
    }

    let body: Value = match serde_json::from_slice(&req.raw_body) {
        Ok(v) => v,
        Err(_) => {
            return Response::new(
                400,
                "application/json",
                br#"{"error":"invalid json"}"#.to_vec(),
            );
        }
    };
    let t = body["type"].as_u64().unwrap_or(0);

    match t {
        1 => interaction_response(json!({"type": 1})),
        2 => {
            let data = &body["data"];
            let name = data["name"].as_str().unwrap_or("");
            let username = body["member"]["user"]["username"].as_str().unwrap_or("?");
            let user_id = body["member"]["user"]["id"].as_str().unwrap_or("0");
            crate::log_info!(
                "[Discord Interaction] /{} from {} ({})",
                name,
                username,
                user_id
            );

            match name {
                "test" => interaction_response(json!({
                    "type": 4,
                    "data": { "content": "👋 This bot uses Rust programming language!" }
                })),
                "sapa" => interaction_response(json!({
                    "type": 4,
                    "data": { "content": format!("👋 Halo <@{}>! Selamat datang!", user_id) }
                })),
                "ping" => interaction_response(json!({
                    "type": 4,
                    "data": { "content": "🏓 Pong!" }
                })),
                "help" => {
                    let bot_user = body["application_id"].as_str().unwrap_or("bot");
                    let cmds = vec![
                        "• `test` - Cek bot",
                        "• `sapa` - Bot menyapamu",
                        "• `ping` - Cek latency bot",
                        "• `help` - Menampilkan list command",
                        "• `ask <message>` - Chat dengan AI (Groq + Gemini)",
                        "• `carimusic <music>` - Cari musik di Spotify",
                    ];
                    interaction_response(json!({
                        "type": 4,
                        "data": { "content": format!("📋 **Daftar Command:**\n{}\n\nKetik `@{} <command>` untuk menjalankan.", cmds.join("\n"), bot_user) }
                    }))
                }
                "ask" => {
                    let prompt = get_option_string(data, "message");
                    if prompt.is_empty() {
                        return interaction_response(json!({
                            "type": 4,
                            "data": { "content": "❌ Pesan tidak boleh kosong!" }
                        }));
                    }
                    let app_id = body["application_id"].as_str().unwrap_or("").to_string();
                    let token = body["token"].as_str().unwrap_or("").to_string();

                    crate::log_info!(
                        "[Discord Ask] from {}: {}...",
                        user_id,
                        &prompt[..prompt.len().min(50)]
                    );

                    spawn_async(async move {
                        let (_success, response) = AIService::send_request(&prompt).await;
                        let chunks = AIService::split_long_message(&response);
                        let client = reqwest::Client::new();
                        let edit_url = format!(
                            "https://discord.com/api/v10/webhooks/{}/{}/messages/@original",
                            app_id, token
                        );
                        if let Some(first) = chunks.first() {
                            let _ = client
                                .patch(&edit_url)
                                .json(&json!({"content": first}))
                                .send()
                                .await;
                        }
                        for chunk in chunks.iter().skip(1) {
                            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                            let url = format!(
                                "https://discord.com/api/v10/webhooks/{}/{}",
                                app_id, token
                            );
                            let _ = client
                                .post(&url)
                                .json(&json!({"content": chunk}))
                                .send()
                                .await;
                        }
                    });

                    interaction_response(json!({"type": 5}))
                }
                "carimusic" => {
                    let query = get_option_string(data, "music");
                    if query.is_empty() {
                        return interaction_response(json!({
                            "type": 4,
                            "data": { "content": "❌ Harap masukkan judul musik!" }
                        }));
                    }
                    let app_id = body["application_id"].as_str().unwrap_or("").to_string();
                    let token = body["token"].as_str().unwrap_or("").to_string();

                    crate::log_info!("[Discord carimusic] from {}: {}", user_id, &query);

                    spawn_async(async move {
                        let mut spotify = SpotifyService::new();
                        let result = spotify.search_track(&query).await;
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
                        let client = reqwest::Client::new();
                        let url = format!(
                            "https://discord.com/api/v10/webhooks/{}/{}/messages/@original",
                            app_id, token
                        );
                        let _ = client
                            .patch(&url)
                            .json(&json!({"content": msg}))
                            .send()
                            .await;
                    });

                    interaction_response(json!({"type": 5}))
                }
                _ => interaction_response(json!({
                    "type": 4,
                    "data": { "content": format!("❌ Command `{}` tidak dikenal!", name) }
                })),
            }
        }
        _ => interaction_response(json!({
            "type": 4,
            "data": { "content": "Unknown interaction type" }
        })),
    }
}
