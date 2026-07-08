use crate::config;
use serde_json::Value;
use std::time::Instant;

pub struct SpotifyService {
    access_token: String,
    token_expiry: Instant,
}

impl SpotifyService {
    pub fn new() -> Self {
        Self {
            access_token: String::new(),
            token_expiry: Instant::now(),
        }
    }

    async fn ensure_token(&mut self) -> Result<(), String> {
        if !self.access_token.is_empty() && Instant::now() < self.token_expiry {
            return Ok(());
        }
        let id = config::spotify_client_id();
        let secret = config::spotify_client_secret();
        if id.is_empty() || secret.is_empty() {
            return Err("SPOTIFY_CLIENT_ID or SPOTIFY_CLIENT_SECRET not configured".into());
        }
        let client = reqwest::Client::new();
        let resp = client
            .post("https://accounts.spotify.com/api/token")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .basic_auth(id, Some(secret))
            .body("grant_type=client_credentials")
            .send()
            .await
            .map_err(|e| format!("Spotify auth request failed: {}", e))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Failed to read Spotify auth response: {}", e))?;
        if !status.is_success() {
            return Err(format!("Spotify auth error ({}): {}", status, text));
        }
        let v: Value =
            serde_json::from_str(&text).map_err(|e| format!("JSON parse error: {}", e))?;
        self.access_token = v["access_token"]
            .as_str()
            .ok_or("No access_token in response")?
            .to_string();
        let expires_in = v["expires_in"].as_u64().unwrap_or(3600);
        self.token_expiry = Instant::now() + std::time::Duration::from_secs(expires_in - 60);
        Ok(())
    }

    pub async fn search_track(&mut self, query: &str) -> Result<serde_json::Value, String> {
        self.ensure_token().await?;
        let client = reqwest::Client::new();
        let resp = client
            .get("https://api.spotify.com/v1/search")
            .header("Authorization", format!("Bearer {}", self.access_token))
            .query(&[("q", query), ("type", "track"), ("limit", "1")])
            .send()
            .await
            .map_err(|e| format!("Spotify search request failed: {}", e))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Failed to read Spotify search response: {}", e))?;
        if !status.is_success() {
            return Err(format!("Spotify search error ({}): {}", status, text));
        }
        let v: Value =
            serde_json::from_str(&text).map_err(|e| format!("JSON parse error: {}", e))?;
        let track = &v["tracks"]["items"][0];
        let name = track["name"].as_str().unwrap_or("Unknown");
        let artists: Vec<&str> = track["artists"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x["name"].as_str()).collect())
            .unwrap_or_default();
        let artist = artists.join(", ");
        let url = track["external_urls"]["spotify"].as_str().unwrap_or("");
        let duration_ms = track["duration_ms"].as_u64().unwrap_or(0);
        let minutes = duration_ms / 60000;
        let seconds = (duration_ms % 60000) / 1000;
        let duration = format!("{}:{:02}", minutes, seconds);
        Ok(serde_json::json!({
            "title": name,
            "artist": artist,
            "duration": duration,
            "url": url,
        }))
    }
}
