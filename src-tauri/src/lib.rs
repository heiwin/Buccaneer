use reqwest::Client;
use serde_json::{json, Value};
use tauri::Manager;
use std::sync::Mutex;

use base64::Engine;

// This API key is intentionally embedded in the binary. It's a free, rate-limited key
// that only provides read-only access to TMDB's movie/TV database. Exposure is not a
// security concern — there are no write permissions, quotas are per-IP, and the key
// cannot be used for any privileged action.
const DEFAULT_TMDB_API_KEY: &str = "90d235c4803793948cf3cd65a6867565";

pub struct TmdbState {
    pub api_key: Mutex<String>,
}

pub struct HttpState {
    pub client: Client,
}

#[tauri::command]
async fn set_tmdb_api_key(state: tauri::State<'_, TmdbState>, key: String) -> Result<(), String> {
    let final_key = if key.trim().is_empty() {
        DEFAULT_TMDB_API_KEY.to_string()
    } else {
        key
    };
    *state.api_key.lock().map_err(|e| e.to_string())? = final_key;
    Ok(())
}

// Knaben API v2: GET-based, with tracker filtering done server-side via `t=`.
// https://knaben.org/api/v2/
const KNABEN_API_URL: &str = "https://api.knaben.org/v2/search";
// Tracker ids accepted by v2 (`t=`). Sukebei (adult anime) and RuTracker are
// intentionally excluded. See https://knaben.org/rss/ for the full list.
const KNABEN_TRACKERS: &[&str] = &[
    "1337x",
    "eztv",
    "nyaasi",
    "thepiratebay",
    "tokyotosho",
    "yts",
];
const KNABEN_PAGE_SIZE: &str = "100";

// ─── TMDB Commands ───────────────────────────────────────────────────────────

macro_rules! tmdb_key {
    ($state:expr) => {
        $state.api_key.lock().map_err(|e| e.to_string())?.clone()
    };
}

async fn tmdb_get(http_state: &HttpState, url: &str) -> Result<Value, String> {
    let mut last_err = String::new();
    for attempt in 0..3 {
        match http_state.client.get(url).send().await {
            Ok(res) => {
                let status = res.status();
                if !status.is_success() {
                    let body = res.text().await.unwrap_or_default();
                    return Err(format!("TMDB error {}: {}", status.as_u16(), body));
                }
                return res.json().await.map_err(|e| format!("TMDB parse error: {}", e));
            }
            Err(e) => {
                last_err = format!("TMDB network error: {}", e);
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * (attempt + 1))).await;
                }
            }
        }
    }
    Err(last_err)
}

#[tauri::command]
async fn get_trending_movies(tmdb_state: tauri::State<'_, TmdbState>, http_state: tauri::State<'_, HttpState>) -> Result<Value, String> {
    let key = tmdb_key!(tmdb_state);
    let url = format!(
        "https://api.themoviedb.org/3/trending/movie/week?api_key={}",
        key
    );
    tmdb_get(&http_state, &url).await
}

#[tauri::command]
async fn get_trending_tv_series(tmdb_state: tauri::State<'_, TmdbState>, http_state: tauri::State<'_, HttpState>) -> Result<Value, String> {
    let key = tmdb_key!(tmdb_state);
    let url = format!(
        "https://api.themoviedb.org/3/trending/tv/week?api_key={}",
        key
    );
    tmdb_get(&http_state, &url).await
}

#[tauri::command]
async fn get_movie_details(movie_id: u64, tmdb_state: tauri::State<'_, TmdbState>, http_state: tauri::State<'_, HttpState>) -> Result<Value, String> {
    let key = tmdb_key!(tmdb_state);
    let url = format!(
        "https://api.themoviedb.org/3/movie/{}?api_key={}&append_to_response=credits,videos,release_dates",
        movie_id, key
    );
    tmdb_get(&http_state, &url).await
}

#[tauri::command]
async fn get_tv_details(tv_id: u64, tmdb_state: tauri::State<'_, TmdbState>, http_state: tauri::State<'_, HttpState>) -> Result<Value, String> {
    let key = tmdb_key!(tmdb_state);
    let url = format!(
        "https://api.themoviedb.org/3/tv/{}?api_key={}&append_to_response=credits,videos,content_ratings,external_ids",
        tv_id, key
    );
    tmdb_get(&http_state, &url).await
}

#[tauri::command]
async fn get_tv_season_details(tv_id: u64, season_number: u32, tmdb_state: tauri::State<'_, TmdbState>, http_state: tauri::State<'_, HttpState>) -> Result<Value, String> {
    let key = tmdb_key!(tmdb_state);
    let url = format!(
        "https://api.themoviedb.org/3/tv/{}/season/{}?api_key={}",
        tv_id, season_number, key
    );
    tmdb_get(&http_state, &url).await
}

// ─── TMDB Discover Command ────────────────────────────────────────────────────

#[tauri::command]
async fn discover_media(
    media_type: String,
    genre_id: Option<u64>,
    year: Option<u32>,
    page: Option<u32>,
    rating: Option<f32>,
    language: Option<String>,
    watch_providers: Option<String>,
    watch_region: Option<String>,
    watch_monetization_types: Option<String>,
    tmdb_state: tauri::State<'_, TmdbState>,
    http_state: tauri::State<'_, HttpState>,
) -> Result<Value, String> {
    let key = tmdb_key!(tmdb_state);
    let page = page.unwrap_or(1);
    let mut url = format!(
        "https://api.themoviedb.org/3/discover/{}?api_key={}&sort_by=popularity.desc&page={}",
        media_type, key, page
    );
    if let Some(g) = genre_id {
        url.push_str(&format!("&with_genres={}", g));
    }
    if let Some(y) = year {
        if media_type == "movie" {
            url.push_str(&format!("&primary_release_year={}", y));
        } else {
            url.push_str(&format!("&first_air_date_year={}", y));
        }
    }
    if let Some(r) = rating {
        url.push_str(&format!("&vote_average.gte={}&vote_count.gte=50", r));
    }
    if let Some(l) = language {
        url.push_str(&format!("&with_original_language={}", l));
    }
    if let Some(p) = &watch_providers {
        url.push_str(&format!("&with_watch_providers={}", p));
    }
    if let Some(r) = &watch_region {
        url.push_str(&format!("&watch_region={}", r));
    }
    if let Some(m) = &watch_monetization_types {
        url.push_str(&format!("&with_watch_monetization_types={}", m));
    }
    tmdb_get(&http_state, &url).await
}

// ─── TMDB Genre List ──────────────────────────────────────────────────────────

#[tauri::command]
async fn get_genres(media_type: String, tmdb_state: tauri::State<'_, TmdbState>, http_state: tauri::State<'_, HttpState>) -> Result<Value, String> {
    let key = tmdb_key!(tmdb_state);
    let url = format!(
        "https://api.themoviedb.org/3/genre/{}/list?api_key={}",
        media_type, key
    );
    tmdb_get(&http_state, &url).await
}

// ─── TMDB Search Command ──────────────────────────────────────────────────────

#[tauri::command]
async fn search_tmdb(query: String, tmdb_state: tauri::State<'_, TmdbState>, http_state: tauri::State<'_, HttpState>) -> Result<Value, String> {
    let key = tmdb_key!(tmdb_state);
    let url = reqwest::Url::parse_with_params(
        "https://api.themoviedb.org/3/search/multi",
        &[("api_key", &key), ("query", &query)],
    )
    .map_err(|e| e.to_string())?;
    let mut json: Value = tmdb_get(&http_state, url.as_str()).await?;

    // Filter out "person" results, keep only movie and tv
    if let Some(results) = json.get_mut("results").and_then(|r| r.as_array_mut()) {
        results.retain(|item| {
            item.get("media_type")
                .and_then(|t| t.as_str())
                .map(|t| t == "movie" || t == "tv")
                .unwrap_or(false)
        });
    }

    Ok(json)
}

// ─── Knaben Torrent Command ───────────────────────────────────────────────────

fn extract_episode_pattern(query: &str) -> Option<String> {
    let lower = query.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    // s##e## pattern first
    for i in 0..chars.len().saturating_sub(5) {
        if chars[i] == 's'
            && chars[i + 1].is_ascii_digit()
            && chars[i + 2].is_ascii_digit()
            && chars[i + 3] == 'e'
            && chars[i + 4].is_ascii_digit()
            && chars[i + 5].is_ascii_digit()
        {
            return Some(chars[i..i + 6].iter().collect());
        }
    }
    // s## pattern (season-only)
    for i in 0..chars.len().saturating_sub(2) {
        if chars[i] == 's'
            && chars[i + 1].is_ascii_digit()
            && chars[i + 2].is_ascii_digit()
            && (i + 3 >= chars.len() || !chars[i + 3].is_ascii_digit())
        {
            return Some(chars[i..i + 3].iter().collect());
        }
    }
    None
}

fn filter_by_episode_pattern(hits: &mut Vec<Value>, pattern: &str) {
    let pat_lower = pattern.to_lowercase();
    hits.retain(|hit| {
        hit.get("title")
            .and_then(|t| t.as_str())
            .map(|t| t.to_lowercase().contains(&pat_lower))
            .unwrap_or(false)
    });
}

fn is_cam_or_telesync(title: &str) -> bool {
    let lower = title.to_lowercase();
    let keywords = [
        "camrip", "telesync", "hdts", "workprint",
        "dvdscr", "dvd-screener", "telecine", "hdtc",
    ];
    if keywords.iter().any(|&kw| lower.contains(kw)) {
        return true;
    }
    lower.contains(".cam.") || lower.contains(" cam ")
        || lower.contains("-cam-") || lower.contains("_cam_")
        || lower.starts_with("cam.") || lower.ends_with(".cam")
}

#[tauri::command]
async fn search_torrents(query: String, media_type: Option<String>, source: Option<String>, tv_id: Option<u64>, hide_unsafe: Option<bool>, hide_xxx: Option<bool>, tmdb_state: tauri::State<'_, TmdbState>, http_state: tauri::State<'_, HttpState>) -> Result<Value, String> {
    let api_key = tmdb_key!(tmdb_state);
    let episode_pattern = extract_episode_pattern(&query);
    let hide_unsafe = hide_unsafe.unwrap_or(true);
    let hide_xxx = hide_xxx.unwrap_or(true);

    match source.as_deref().unwrap_or("knaben") {
        "apibay" => {
            let mut res = search_apibay(&http_state.client, &query).await?;
            if let Some(ref pat) = episode_pattern {
                if let Some(hits) = res.get_mut("hits").and_then(|h| h.as_array_mut()) {
                    filter_by_episode_pattern(hits, pat);
                }
            }
            Ok(res)
        }
        "yts" => search_yts(&http_state.client, &query).await,
        "eztv" => {
            let mut res = if let Some(tv) = tv_id {
                search_eztv_by_id(&http_state.client, tv, &api_key).await?
            } else {
                search_eztv(&http_state.client, &query, &api_key).await?
            };
            if let Some(ref pat) = episode_pattern {
                if let Some(hits) = res.get_mut("hits").and_then(|h| h.as_array_mut()) {
                    filter_by_episode_pattern(hits, pat);
                }
            }
            Ok(res)
        }
        _ => {
            // Primary source: Knaben aggregator. Empty hits (after filters) or a
            // failure fall through to the apibay → eztv chain below.
            match search_knaben(&http_state.client, &query, &media_type, hide_unsafe, hide_xxx).await {
                Ok(mut json) => {
                    if let Some(hits) = json.get_mut("hits").and_then(|h| h.as_array_mut()) {
                        hits.retain(|hit| {
                            hit.get("title")
                                .and_then(|t| t.as_str())
                                .map(|t| !is_cam_or_telesync(t))
                                .unwrap_or(true)
                        });
                        if let Some(ref pat) = episode_pattern {
                            filter_by_episode_pattern(hits, pat);
                        }
                        if !hits.is_empty() {
                            return Ok(json);
                        }
                    }
                }
                Err(_) => {}
            }

            // Fallback chain: apibay → eztv (TV series only). The same rule applies
            // at every step — an empty (but reachable) source moves on to the next
            // one; only when the last applicable source fails do we surface a
            // friendly error instead of a raw request error.
            let can_search_eztv = media_type.as_deref() == Some("tv");

            match search_apibay(&http_state.client, &query).await {
                Ok(mut apibay_res) => {
                    if let Some(ref pat) = episode_pattern {
                        if let Some(hits) = apibay_res.get_mut("hits").and_then(|h| h.as_array_mut()) {
                            filter_by_episode_pattern(hits, pat);
                        }
                    }
                    let empty = apibay_res["hits"]
                        .as_array()
                        .map(|h| h.is_empty())
                        .unwrap_or(true);
                    if !empty || !can_search_eztv {
                        return Ok(apibay_res);
                    }
                }
                Err(e) => {
                    if !can_search_eztv {
                        return Err(friendly_torrents_error(&e));
                    }
                }
            }

            let eztv_result = if let Some(tv) = tv_id {
                search_eztv_by_id(&http_state.client, tv, &api_key).await
            } else {
                search_eztv(&http_state.client, &query, &api_key).await
            };

            match eztv_result {
                Ok(mut res) => {
                    if let Some(ref pat) = episode_pattern {
                        if let Some(hits) = res.get_mut("hits").and_then(|h| h.as_array_mut()) {
                            filter_by_episode_pattern(hits, pat);
                        }
                    }
                    Ok(res)
                }
                Err(e) => Err(friendly_torrents_error(&e)),
            }
        }
    }
}

/// Convert a raw source failure into a user-facing message. The prefix stays
/// friendly; the underlying cause is kept so debugging doesn't lose information.
fn friendly_torrents_error(cause: &str) -> String {
    format!("unable to reach torrent sources: {cause}")
}

async fn search_knaben(
    client: &Client,
    query: &str,
    media_type: &Option<String>,
    hide_unsafe: bool,
    hide_xxx: bool,
) -> Result<Value, String> {
    let mut url = reqwest::Url::parse(KNABEN_API_URL)
        .map_err(|e| format!("knaben URL error: {}", e))?;
    {
        let trackers = KNABEN_TRACKERS.join(",");
        let mut params = url.query_pairs_mut();
        params.append_pair("q", query);
        params.append_pair("sf", "title");
        params.append_pair("o", "seeders");
        params.append_pair("d", "desc");
        params.append_pair("s", KNABEN_PAGE_SIZE);
        params.append_pair("f", "0");
        params.append_pair("t", &trackers);
        match media_type.as_deref() {
            Some("movie") => {
                params.append_pair("c", "3000000");
            }
            Some("tv") => {
                params.append_pair("c", "2000000");
            }
            _ => {}
        }
        // v2 hides unsafe and XXX results by default: these value-less flags opt
        // back in when the corresponding setting is turned off.
        if !hide_unsafe {
            params.append_key_only("unsafe");
        }
        if !hide_xxx {
            params.append_key_only("xxx");
        }
    }

    let mut last_err = String::new();
    for attempt in 0..3u32 {
        match client.get(url.clone()).send().await {
            Ok(res) => {
                let status = res.status();
                // Knaben rate-limits aggressively (~1 req/2s in peak periods).
                if status == reqwest::StatusCode::TOO_MANY_REQUESTS && attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    continue;
                }
                if !status.is_success() {
                    let body = res.text().await.unwrap_or_default();
                    return Err(format!(
                        "knaben error {}: {}",
                        status.as_u16(),
                        body.chars().take(200).collect::<String>()
                    ));
                }
                return res.json().await.map_err(|e| format!("knaben parse: {}", e));
            }
            Err(e) => {
                last_err = format!("knaben error: {}", e);
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        500 * u64::from(attempt + 1),
                    ))
                    .await;
                }
            }
        }
    }
    Err(last_err)
}

fn unix_to_iso(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S").to_string())
        .unwrap_or_default()
}

async fn search_apibay(client: &Client, query: &str) -> Result<Value, String> {
    let url = reqwest::Url::parse_with_params("https://apibay.org/q.php", &[("q", query)])
        .map_err(|e| format!("apibay URL error: {}", e))?;

    let res = client
        .get(url)
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        .send()
        .await
        .map_err(|e| format!("apibay error: {}", e))?;

    let status = res.status();
    let text = res.text().await.map_err(|e| format!("apibay read error: {}", e))?;

    let items: Vec<Value> = serde_json::from_str(&text).map_err(|_| {
        if !status.is_success() {
            format!("apibay returned HTTP {}: {}", status.as_u16(), text.chars().take(150).collect::<String>())
        } else if let Ok(obj) = serde_json::from_str::<Value>(&text) {
            if let Some(err) = obj.get("error").and_then(|e| e.as_str()) {
                format!("apibay error: {}", err)
            } else {
                format!("apibay: unexpected response (HTTP {})", status.as_u16())
            }
        } else {
            format!("apibay parse: expected JSON array, got: {}", text.chars().take(150).collect::<String>())
        }
    })?;

    let mut hits: Vec<Value> = items
        .into_iter()
        .map(|item| {
            let id = item["id"].as_str().unwrap_or("0").to_string();
            let name = item["name"].as_str().unwrap_or("").to_string();
            let info_hash = item["info_hash"].as_str().unwrap_or("").to_string();
            let seeders = item["seeders"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let leechers = item["leechers"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let size = item["size"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let added = item["added"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let category = item["category"].as_str().unwrap_or("0").to_string();

            // Sanitize name: remove control characters, truncate to 200 chars
            let sanitized_name: String = name
                .chars()
                .filter(|c| !c.is_control() && !c.is_ascii_control())
                .collect::<String>()
                .chars()
                .take(200)
                .collect();

            let magnet_url = if !info_hash.is_empty() {
                format!("magnet:?xt=urn:btih:{}&dn={}", info_hash, urlencoding::encode(&sanitized_name))
            } else {
                String::new()
            };

            json!({
                "id": id,
                "title": name,
                "tracker": "The Pirate Bay",
                "trackerId": "thepiratebay",
                "magnetUrl": magnet_url,
                "hash": info_hash,
                "bytes": size,
                "seeders": seeders,
                "peers": leechers,
                "category": category,
                "date": unix_to_iso(added),
                "lastSeen": unix_to_iso(added),
                "virusDetection": 0,
                "details": format!("https://apibay.org/t.php?id={}", id),
            })
        })
        .collect();

    hits.retain(|item| {
        item["title"].as_str().map(|t| !is_cam_or_telesync(t)).unwrap_or(true)
    });

    Ok(json!({
        "total": { "value": hits.len(), "relation": "eq" },
        "max_score": null,
        "hits": hits
    }))
}

async fn search_yts(client: &Client, query: &str) -> Result<Value, String> {
    let url = reqwest::Url::parse_with_params(
        "https://movies-api.accel.li/api/v2/list_movies.json",
        &[("query_term", query), ("limit", "50")],
    )
    .map_err(|e| format!("yts URL error: {}", e))?;

    let res = client.get(url).send().await.map_err(|e| format!("yts error: {}", e))?;
    let json: Value = res.json().await.map_err(|e| format!("yts parse: {}", e))?;

    if json["status"] != "ok" {
        return Err(json["status_message"]
            .as_str()
            .unwrap_or("YTS API error")
            .to_string());
    }

    let movies = json["data"]["movies"].as_array().cloned().unwrap_or_default();

    let mut hits: Vec<Value> = movies
        .iter()
        .flat_map(|movie| {
            let title = movie["title_english"]
                .as_str()
                .or_else(|| movie["title"].as_str())
                .unwrap_or("")
                .to_string();
            let year = movie["year"].as_u64().unwrap_or(0);
            let movie_id = movie["id"].as_u64().unwrap_or(0);
            let torrents = movie["torrents"].as_array().cloned().unwrap_or_default();

            torrents.into_iter().map(move |t| {
                let hash = t["hash"].as_str().unwrap_or("").to_string();
                let quality = t["quality"].as_str().unwrap_or("").to_string();
                let seeds = t["seeds"].as_i64().unwrap_or(0);
                let peers = t["peers"].as_i64().unwrap_or(0);
                let size_bytes = t["size_bytes"].as_i64().unwrap_or(0);
                let date_uploaded = t["date_uploaded_unix"].as_i64().unwrap_or(0);

                let magnet_url = if !hash.is_empty() {
                    let dn = format!("{} {}", title, quality);
                    let encoded_name = urlencoding::encode(&dn);
                    format!("magnet:?xt=urn:btih:{}&dn={}", hash, encoded_name)
                } else {
                    String::new()
                };

                json!({
                    "id": format!("yts-{}", hash),
                    "title": format!("{} ({}) [{}]", title, year, quality),
                    "tracker": "YTS",
                    "trackerId": "yts",
                    "magnetUrl": magnet_url,
                    "hash": hash,
                    "bytes": size_bytes,
                    "seeders": seeds,
                    "peers": peers,
                    "category": "movie",
                    "date": unix_to_iso(date_uploaded),
                    "lastSeen": unix_to_iso(date_uploaded),
                    "virusDetection": 0,
                    "details": format!("https://yts.bz/movie/{}", movie_id),
                })
            })
        })
        .collect();

    hits.retain(|item| {
        item["title"].as_str().map(|t| !is_cam_or_telesync(t)).unwrap_or(true)
    });

    Ok(json!({
        "total": { "value": hits.len(), "relation": "eq" },
        "max_score": null,
        "hits": hits
    }))
}

async fn get_imdb_id_from_tv_id(client: &Client, tv_id: u64, api_key: &str) -> Result<String, String> {
    let url = format!(
        "https://api.themoviedb.org/3/tv/{}?api_key={}&append_to_response=external_ids",
        tv_id, api_key
    );
    let res = client.get(&url).send().await.map_err(|e| format!("tmdb error: {}", e))?;
    let details: Value = res.json().await.map_err(|e| format!("tmdb parse: {}", e))?;
    let imdb_id = details["external_ids"]["imdb_id"]
        .as_str()
        .unwrap_or("")
        .trim_start_matches("tt")
        .to_string();
    if imdb_id.is_empty() {
        Err("No IMDB ID found for this TV series".to_string())
    } else {
        Ok(imdb_id)
    }
}

async fn call_eztv_api(client: &Client, imdb_id: &str, page: u32) -> Result<Value, String> {
    let eztv_url = reqwest::Url::parse_with_params(
        "https://eztvx.to/api/get-torrents",
        &[("imdb_id", imdb_id), ("limit", "100"), ("page", &page.to_string())],
    )
    .map_err(|e| format!("eztv URL error: {}", e))?;

    let eztv_res = client
        .get(eztv_url)
        .send()
        .await
        .map_err(|e| format!("eztv error: {}", e))?;
    let eztv_json: Value = eztv_res
        .json()
        .await
        .map_err(|e| format!("eztv parse: {}", e))?;

    let torrents = eztv_json["torrents"].as_array().cloned().unwrap_or_default();

    let hits: Vec<Value> = torrents
        .iter()
        .map(|t| {
            let hash = t["hash"].as_str().unwrap_or("").to_string();
            let title = t["title"].as_str().unwrap_or("").to_string();
            let seeds = t["seeds"].as_i64().unwrap_or(0);
            let peers = t["peers"].as_i64().unwrap_or(0);
            let size_bytes = t["size_bytes"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let date_released = t["date_released_unix"].as_i64().unwrap_or(0);

            json!({
                "id": format!("eztv-{}", hash),
                "title": title,
                "tracker": "EZTV",
                "trackerId": "eztv",
                "magnetUrl": t["magnet_url"].as_str().unwrap_or(""),
                "hash": hash,
                "bytes": size_bytes,
                "seeders": seeds,
                "peers": peers,
                "category": "tv",
                "date": unix_to_iso(date_released),
                "lastSeen": unix_to_iso(date_released),
                "virusDetection": 0,
                "details": format!("https://eztvx.to/torrents/{}", t["id"]),
            })
        })
        .collect();

    Ok(serde_json::Value::Array(hits))
}

async fn search_eztv_by_id(client: &Client, tv_id: u64, api_key: &str) -> Result<Value, String> {
    let imdb_id = get_imdb_id_from_tv_id(client, tv_id, api_key).await?;

    // Collect hits across all pages (API returns <100 items on the last page)
    let mut all_hits: Vec<Value> = Vec::new();
    let mut page = 1u32;
    loop {
        let raw = call_eztv_api(client, &imdb_id, page).await?;
        if let Some(arr) = raw.as_array() {
            all_hits.extend(arr.iter().cloned());
            if arr.len() < 100 {
                break; // last page
            }
        } else {
            break;
        }
        page += 1;
    }

    all_hits.retain(|item| {
        item["title"].as_str().map(|t| !is_cam_or_telesync(t)).unwrap_or(true)
    });

    let count = all_hits.len();

    Ok(json!({
        "total": { "value": count, "relation": "eq" },
        "max_score": null,
        "hits": all_hits
    }))
}

async fn search_eztv(client: &Client, query: &str, api_key: &str) -> Result<Value, String> {
    // 1. Search TMDB for TV show matching the query
    let tmdb_url = reqwest::Url::parse_with_params(
        "https://api.themoviedb.org/3/search/multi",
        &[("api_key", api_key), ("query", query)],
    )
    .map_err(|e| format!("tmdb URL error: {}", e))?;

    let res = client
        .get(tmdb_url)
        .send()
        .await
        .map_err(|e| format!("tmdb error: {}", e))?;
    let tmdb_json: Value = res.json().await.map_err(|e| format!("tmdb parse: {}", e))?;

    let tv_result = tmdb_json["results"]
        .as_array()
        .and_then(|r| r.iter().find(|item| item["media_type"] == "tv"))
        .ok_or_else(|| "No TV series found for this query".to_string())?;

    let tv_id = tv_result["id"]
        .as_u64()
        .ok_or_else(|| "Invalid TV ID".to_string())?;

    search_eztv_by_id(client, tv_id, api_key).await
}

/// Create and bind the librqbit session and its internal HTTP API. On success
/// the session (and its bound port) are stored in `session_slot`, making them
/// visible to every torrent command. Returns the bound port.
async fn init_session(
    default_path: std::path::PathBuf,
    persistence_dir: std::path::PathBuf,
    streaming_base: String,
    session_slot: &std::sync::Arc<
        std::sync::Mutex<Option<(std::sync::Arc<librqbit::Session>, u16)>>,
    >,
    username: String,
    password: String,
    api_credentials: String,
) -> Result<u16, String> {
    let opts = librqbit::SessionOptions {
        persistence: Some(librqbit::SessionPersistenceConfig::Json {
            folder: Some(persistence_dir),
        }),
        ..Default::default()
    };

    let session = librqbit::Session::new_with_opts(default_path, opts)
        .await
        .map_err(|e| e.to_string())?;

    let api = librqbit::api::Api::new(session.clone(), None, None);
    let http_api_opts = librqbit::http_api::HttpApiOptions {
        read_only: false,
        basic_auth: Some((username, password)),
    };
    let http_api = librqbit::http_api::HttpApi::new(api, Some(http_api_opts));

    // Try to bind to a port starting from 3030, with fallback up to 3049
    let mut port = 3030u16;
    loop {
        match tokio::net::TcpListener::bind(format!("127.0.0.1:{}", port)).await {
            Ok(listener) => {
                tokio::spawn(async move {
                    if let Err(e) = http_api.make_http_api_and_run(listener, None).await {
                        log::error!("HTTP API error: {}", e);
                    }
                });
                break;
            }
            Err(_) if port < 3049 => {
                log::warn!("Port {} is in use, trying next...", port);
                port += 1;
            }
            Err(e) => {
                return Err(format!("all ports 3030–3049 are in use: {}", e));
            }
        }
    }

    // Drop restored torrents that can no longer work: their output folder is
    // gone, or it is `<base>/Streaming`, which is wiped on every startup (the
    // restore above already recreated it, so an exists() check alone is not
    // enough). Runs immediately — `new_with_opts` only returns once every
    // persisted torrent has been restored, so the API already lists them all.
    let cleanup_session = session.clone();
    let cleanup_client = Client::new();
    let cleanup_port = port;
    let cleanup_credentials = api_credentials;
    let cleanup_base = streaming_base;
    tauri::async_runtime::spawn(async move {
        if let Ok(resp) = cleanup_client
            .get(format!("http://127.0.0.1:{}/torrents", cleanup_port))
            .header("Authorization", &cleanup_credentials)
            .send()
            .await
        {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                if let Some(torrents) = json.get("torrents").and_then(|t| t.as_array()) {
                    for t in torrents {
                        let id = t.get("id").and_then(|v| v.as_u64());
                        let output = t.get("output_folder").and_then(|v| v.as_str());
                        if let (Some(id), Some(output)) = (id, output) {
                            if !std::path::Path::new(output).exists()
                                || torrent::is_under_streaming(&cleanup_base, output)
                            {
                                log::info!(
                                    "Removing restored torrent {} (output folder: {})",
                                    id,
                                    output
                                );
                                let _ = cleanup_session
                                    .delete(
                                        librqbit::api::TorrentIdOrHash::Id(id as usize),
                                        false,
                                    )
                                    .await;
                            }
                        }
                    }
                }
            }
        }
    });

    *session_slot
        .lock()
        .map_err(|e| e.to_string())? = Some((session, port));

    Ok(port)
}

pub mod completed;
pub mod crash_reporter;
pub mod torrent;
pub mod vlc;

// ─── App Entry Point ─────────────────────────────────────────────────────────

/// Raise the soft file-descriptor limit to the maximum allowed by the OS.
/// librqbit keeps a handle open for every file of every managed torrent, so the
/// default macOS soft limit (256) can be exhausted and start failing unrelated
/// system calls (store reads, sockets, accept()).
#[cfg(unix)]
fn raise_fd_limit() {
    unsafe {
        let mut rl = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) == 0 {
            // Cap at 1M; macOS hard limit (~10240) will clamp this automatically.
            let max = rl.rlim_max.min(1_048_576).max(rl.rlim_cur);
            if max > rl.rlim_cur {
                rl.rlim_cur = max;
                let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &rl);
            }
        }
    }
}

#[cfg(not(unix))]
fn raise_fd_limit() {}

/// Read a file from the app data dir. `Ok(None)` means the file does not exist;
/// `Err` is a real I/O error that must propagate (never silently swallowed).
#[tauri::command]
fn read_app_data_file(app: tauri::AppHandle, name: String) -> Result<Option<String>, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    match std::fs::read_to_string(dir.join(&name)) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Write a file in the app data dir atomically (temp file + rename), so a crash
/// mid-write can never leave a truncated/0-byte file behind.
#[tauri::command]
fn write_app_data_file_atomic(
    app: tauri::AppHandle,
    name: String,
    content: String,
) -> Result<(), String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
let path = dir.join(&name);
        let tmp = dir.join(format!(".{}.tmp", name));
        if let Err(e) = std::fs::write(&tmp, content.as_bytes()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        crate::rename_overwrite(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
}

/// Rename `src` onto `dst`, replacing an existing `dst`. On Windows
/// `std::fs::rename` fails with `AlreadyExists` when the destination exists
/// (unlike Unix); fall back to removing it first so the write stays atomic.
pub fn rename_overwrite(src: &std::path::Path, dst: &std::path::Path) -> Result<(), String> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::remove_file(dst).map_err(|e| e.to_string())?;
            std::fs::rename(src, dst).map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    }
}

#[tauri::command]
fn open_in_file_manager(path: String) -> Result<(), String> {
    let p = std::path::Path::new(&path);
    if !p.exists() {
        return Err(format!("Path does not exist: {}", path));
    }
    if !p.is_dir() {
        return Err(format!("Path is not a directory: {}", path));
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Failed to open directory: {}", e))?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Failed to open directory: {}", e))?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Failed to open directory: {}", e))?;
    }
    Ok(())
}

#[tauri::command]
async fn delete_library_file(app: tauri::AppHandle) -> Result<(), String> {
    let path = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data dir: {}", e))?
        .join("library.json");

    if path.exists() {
        std::fs::remove_file(&path)
            .map_err(|e| format!("Failed to delete library file: {}", e))?;
    }

    let bak = path.with_file_name("library.backup.json");
    if bak.exists() {
        let _ = std::fs::remove_file(&bak);
    }

    Ok(())
}

/// Resolve the folder that holds downloads (and `<base>/Streaming`), matching
/// what `set_download_path` does at runtime. The frontend pushes the persisted
/// `downloadPath` right after launch, but the startup purge runs before that, so
/// the value is read straight from `settings.json`. Falls back to `default` when
/// the setting is absent, unreadable or empty.
fn configured_download_path(
    app_data_dir: Option<&std::path::Path>,
    default: &std::path::Path,
) -> String {
    let custom = app_data_dir
        .and_then(|dir| std::fs::read_to_string(dir.join("settings.json")).ok())
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|json| {
            let path = json.get("settings")?.get("downloadPath")?.as_str()?.trim();
            (!path.is_empty()).then(|| path.to_string())
        });
    custom.unwrap_or_else(|| default.to_string_lossy().to_string())
}

/// Id of the custom Quit menu item. Must match the `app-quit-requested`
/// listener in `src/App.tsx`.
#[cfg(target_os = "macos")]
const QUIT_MENU_ID: &str = "app-quit";

/// Build the macOS app menu, mirroring Tauri's default (`Menu::default`) but
/// with a custom Quit item. The default one maps to AppKit's `terminate:`,
/// which tears the process down through `RunEvent::Exit` — bypassing both the
/// "downloads in progress" confirmation and the streaming folder cleanup. The
/// custom item emits `app-quit-requested` instead, so Cmd+Q reuses the exact
/// same close flow as the window button.
///
/// macOS-only: Tauri only installs a default menu there, so other platforms keep
/// their previous behaviour (quit via the window close button, same flow).
#[cfg(target_os = "macos")]
fn install_app_menu(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
    use tauri::Emitter;

    let pkg_info = app.package_info();
    let quit = MenuItem::with_id(
        app,
        QUIT_MENU_ID,
        format!("Quit {}", pkg_info.name),
        true,
        Some("CmdOrCtrl+Q"),
    )?;

    // macOS routes Cmd+C/V/X through these items: dropping the menu would break
    // text editing inside the webview.
    let edit_menu = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;

    // Reuse Tauri's id so `init_for_nsapp` registers this as the NSApp windows
    // menu (window list at the bottom, standard Window behaviour).
    let window_menu = Submenu::with_id_and_items(
        app,
        tauri::menu::WINDOW_SUBMENU_ID,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, None)?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;

    let about_metadata = tauri::menu::AboutMetadata {
        name: Some(pkg_info.name.clone()),
        version: Some(pkg_info.version.to_string()),
        ..Default::default()
    };
    let app_menu = Submenu::with_items(
        app,
        pkg_info.name.clone(),
        true,
        &[
            &PredefinedMenuItem::about(app, None, Some(about_metadata))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::services(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::show_all(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;
    let menu = Menu::with_items(app, &[&app_menu, &edit_menu, &window_menu])?;

    app.set_menu(menu)?;
    app.on_menu_event(|app, event| {
        if event.id().as_ref() == QUIT_MENU_ID {
            log::info!("Quit menu item selected — asking the frontend to confirm");
            let _ = app.emit("app-quit-requested", ());
        }
    });

    Ok(())
}

pub fn run() {
    raise_fd_limit();

    tauri::Builder::default()
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .manage(TmdbState {
            api_key: Mutex::new(DEFAULT_TMDB_API_KEY.to_string()),
        })
        .manage(HttpState {
            client: Client::new(),
        })
        .invoke_handler(tauri::generate_handler![
            set_tmdb_api_key,
            get_trending_movies,
            get_trending_tv_series,
            get_movie_details,
            get_tv_details,
            get_tv_season_details,
            discover_media,
            get_genres,
            search_tmdb,
            search_torrents,
            open_in_file_manager,
            delete_library_file,
            read_app_data_file,
            write_app_data_file_atomic,
            torrent::add_torrent,
            torrent::get_torrent_metadata,
            torrent::pause_torrent,
            torrent::resume_torrent,
            torrent::remove_torrent,
            torrent::get_active_torrents,
            torrent::get_torrent_details,
            vlc::auto_detect_vlc,
            vlc::open_in_vlc,
            torrent::update_clear_streaming_setting,
            torrent::update_ratelimits,
            torrent::set_download_path,
        ])
        .setup(|app| {
            #[cfg(desktop)]
            app.handle().plugin(tauri_plugin_updater::Builder::new().build())?;

            // On Linux, register the deep link scheme at runtime via xdg-settings.
            // On macOS/Windows it is handled automatically by the app bundle.
            #[cfg(target_os = "linux")]
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                app.deep_link().register_all()?;
            }

            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .filter(|metadata| {
                            !metadata.target().starts_with("librqbit")
                                && !metadata.target().starts_with("tracing::span")
                        })
                        .build(),
                )?;
            }

            // Initialize crash reporter (file logging, panic hook, crash marker)
            if let Ok(app_data) = app.path().app_data_dir() {
                crash_reporter::setup(app_data.clone());
            } else {
                log::warn!("Could not determine app data dir — crash reporter disabled");
            }

            // Replace the default menu so Quit is routed through the frontend
            // (confirmation + streaming cleanup) instead of AppKit's terminate:.
            #[cfg(target_os = "macos")]
            if let Err(e) = install_app_menu(app.handle()) {
                log::error!("Could not install the app menu: {}", e);
            }

            // Initialize librqbit session
            let handle = app.handle().clone();

            // Set up persistence directory for torrent cache
            let persistence_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."))
                .join("torrents");
            let _ = std::fs::create_dir_all(&persistence_dir);

            // Store for completed downloads kept visible after session removal
            let completed_path = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."))
                .join("completed_downloads.json");

            tauri::async_runtime::block_on(async move {
                use directories::UserDirs;
                let default_path = if let Some(user_dirs) = UserDirs::new() {
                    user_dirs
                        .download_dir()
                        .unwrap_or(user_dirs.home_dir())
                        .join("Buccaneer")
                } else {
                    std::env::var("HOME")
                        .map(|h| std::path::PathBuf::from(h).join("Downloads/Buccaneer"))
                        .unwrap_or_else(|_| std::path::PathBuf::from("/tmp/Buccaneer"))
                };

                // Ensure dir exists
                let _ = std::fs::create_dir_all(&default_path);

                // Streaming lives under the configured download folder, not
                // necessarily under the app default: resolve it before touching
                // anything streamed.
                let app_data_dir = handle.path().app_data_dir().ok();
                let base_path_str =
                    configured_download_path(app_data_dir.as_deref(), &default_path);

                // Drop streamed torrents from librqbit's persisted session BEFORE the
                // session exists. Restoring them reopens their output folder, which
                // recreates `<base>/Streaming` and restarts the download — a folder
                // wipe alone cannot undo an unclean exit.
                let purged = torrent::purge_streamed_from_persistence(&persistence_dir, &base_path_str);
                if purged > 0 {
                    log::info!("Purged {} streamed torrent(s) from session persistence", purged);
                }

                // Streamed files are disposable by definition, so their history
                // entries are too: the files are gone at every startup and the
                // leftovers only show up as phantom downloads.
                let mut completed_store = completed::CompletedStore::new(completed_path);
                match completed_store
                    .retain(|e| !torrent::is_under_streaming(&base_path_str, &e.output_folder))
                {
                    Ok(0) => {}
                    Ok(n) => log::info!("Dropped {} streamed entry(ies) from completed history", n),
                    Err(e) => log::error!("Failed to prune streamed completed history: {}", e),
                }

                // Check if we should clear streaming folder on startup (handles app crashes / hard kills like Ctrl+C)
                let streaming_dir = std::path::Path::new(&base_path_str).join("Streaming");
                if streaming_dir.exists() {
                    log::info!("Found existing Streaming directory at startup. Cleaning it up...");
                    let _ = std::fs::remove_dir_all(&streaming_dir);
                }

                // The torrent engine state is managed up front so every torrent
                // command is always available. The session itself is initialized
                // (and re-initialized on transient failure) in the background by
                // init_session.
                let username = "buccaneer".to_string();
                let password = uuid::Uuid::new_v4().to_string();
                let api_userpass = format!("{}:{}", username, password);
                let api_credentials = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(&api_userpass));

                let session_slot: std::sync::Arc<
                    std::sync::Mutex<Option<(std::sync::Arc<librqbit::Session>, u16)>>,
                > = std::sync::Arc::new(std::sync::Mutex::new(None));

                handle.manage(torrent::TorrentState {
                    session: session_slot.clone(),
                    http_client: Client::new(),
                    streamed_torrents: std::sync::Arc::new(std::sync::Mutex::new(
                        std::collections::HashSet::new(),
                    )),
                    base_path: std::sync::Arc::new(std::sync::Mutex::new(
                        base_path_str.clone()
                    )),
                    clear_streaming_on_exit: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
                    api_credentials: api_credentials.clone(),
                    api_userpass,
                    torrent_times: std::sync::Arc::new(std::sync::Mutex::new(
                        std::collections::HashMap::new(),
                    )),
                    completed: std::sync::Arc::new(std::sync::Mutex::new(
                        completed_store,
                    )),
                    exiting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                });

                // Initialize the session with persistence; retry in the
                // background so transient failures (port conflicts, persistence
                // hiccups, FD exhaustion) self-heal instead of leaving every
                // torrent command broken until a restart.
                //
                // The session's default output folder must be the *configured*
                // download path: librqbit skips removing a torrent's output
                // folder only when it equals the session default. With the
                // app's built-in default it would remove a custom download
                // root (and the shared root itself) once it became empty.
                let retry_default = std::path::PathBuf::from(&base_path_str);
                let retry_persistence = persistence_dir.clone();
                let retry_streaming_base = base_path_str.clone();
                let retry_username = username.clone();
                let retry_password = password.clone();
                let retry_credentials = api_credentials.clone();
                tauri::async_runtime::spawn(async move {
                    let mut attempt = 0u32;
                    loop {
                        attempt += 1;
                        match init_session(
                            retry_default.clone(),
                            retry_persistence.clone(),
                            retry_streaming_base.clone(),
                            &session_slot,
                            retry_username.clone(),
                            retry_password.clone(),
                            retry_credentials.clone(),
                        )
                        .await
                        {
                            Ok(port) => {
                                log::info!("librqbit session ready on port {}", port);
                                break;
                            }
                            Err(e) => {
                                log::error!(
                                    "librqbit session init failed (attempt {}): {} — retrying in 5s",
                                    attempt,
                                    e
                                );
                                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                            }
                        }
                    }
                });
            });

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| match event {
            tauri::RunEvent::ExitRequested { api, .. } => {
                let state = app.try_state::<torrent::TorrentState>();
                let Some(state) = state else {
                    log::info!("TorrentState not initialized, exiting directly.");
                    return;
                };

                // Clean shutdown — remove the crash marker
                crash_reporter::clear_marker();

                // `handle.exit(0)` below re-emits ExitRequested: let that second
                // pass through so the process actually terminates.
                if state
                    .exiting
                    .swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    log::info!("Exit cleanup already in progress, allowing exit.");
                    return;
                }

                let stream_ids = if let Ok(streams) = state.streamed_torrents.lock() {
                    streams.iter().copied().collect::<Vec<_>>()
                } else {
                    vec![]
                };
                let clear_files = state.clear_streaming_on_exit.load(std::sync::atomic::Ordering::Relaxed);
                let base_path = state.base_path.lock().map(|b| b.clone()).unwrap_or_default();
                let streaming_dir = std::path::Path::new(&base_path).join("Streaming");

                log::info!("Starting exit cleanup. Stream IDs: {:?}, Clear files: {}", stream_ids, clear_files);

                // Even with nothing tracked this run, a restored streamed torrent may
                // still sit in the session (unclean exit). Leaving it there is what
                // makes the download reappear on the next launch, so the folder
                // itself counts as work to do. A missing folder needs no async pass:
                // `RunEvent::Exit` still purges session persistence synchronously.
                let needs_cleanup = !stream_ids.is_empty() || streaming_dir.exists();
                if !needs_cleanup {
                    log::info!("Cleanup finished.");
                    // Nothing to clean up — allow exit to proceed normally
                    return;
                }

                api.prevent_exit();
                let session_and_port = state.session().ok();
                let http_client = state.http_client.clone();
                let credentials = state.api_credentials.clone();
                let handle = (*app).clone();
                tauri::async_runtime::spawn(async move {
                    let (session, api_port) = match session_and_port {
                        Some((session, port)) => (Some(session), Some(port)),
                        None => (None, None),
                    };

                    // Include streamed torrents restored from persistence: they are
                    // not in `streamed_torrents` (in-memory only), so without this
                    // scan they would survive and resume on the next launch.
                    let mut ids = stream_ids;
                    if let Some(port) = api_port {
                        ids.extend(
                            torrent::streaming_torrent_ids(&http_client, &credentials, port, &base_path)
                                .await,
                        );
                    }
                    ids.sort_unstable();
                    ids.dedup();

                    // Release file descriptors by dropping the streamed torrents
                    // from the session, but NEVER with per-torrent file deletion:
                    // a re-streamed torrent can resolve to an id whose output
                    // folder is the base downloads directory, which would wipe
                    // regular downloads. Streamed files are removed below as a
                    // whole, strictly confined to the Streaming subfolder.
                    if let Some(session) = session {
                        for id in ids {
                            let _ = session
                                .delete(librqbit::api::TorrentIdOrHash::Id(id), false)
                                .await;
                        }
                    }
                    if clear_files {
                        log::info!("Deleting streaming directory: {:?}", streaming_dir);
                        let _ = std::fs::remove_dir_all(&streaming_dir);
                    }
                    log::info!("Streaming torrent cleanup done.");
                    let _ = handle.exit(0);
                });
            }
            // Termination paths that never emit ExitRequested (macOS AppKit
            // `terminate:`, logout, shutdown) still get a last-chance synchronous
            // cleanup. Everything here is idempotent, so it is also harmless when
            // the graceful path above already ran.
            tauri::RunEvent::Exit => {
                crash_reporter::clear_marker();

                let Some(state) = app.try_state::<torrent::TorrentState>() else {
                    return;
                };
                if !state
                    .clear_streaming_on_exit
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    return;
                }
                let base_path = state.base_path.lock().map(|b| b.clone()).unwrap_or_default();

                if let Ok(app_data) = app.path().app_data_dir() {
                    let purged = torrent::purge_streamed_from_persistence(
                        &app_data.join("torrents"),
                        &base_path,
                    );
                    if purged > 0 {
                        log::info!(
                            "Exit cleanup: purged {} streamed torrent(s) from session persistence",
                            purged
                        );
                    }
                }

                let streaming_dir = std::path::Path::new(&base_path).join("Streaming");
                if streaming_dir.exists() {
                    log::info!("Exit cleanup: deleting streaming directory {:?}", streaming_dir);
                    let _ = std::fs::remove_dir_all(&streaming_dir);
                }
            }
            _ => {}
        });
}
