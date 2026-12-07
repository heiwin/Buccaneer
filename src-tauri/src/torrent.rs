use librqbit::{AddTorrent, AddTorrentOptions, Session};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauri::State;

use crate::completed::{CompletedEntry, CompletedStore};

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

pub struct TorrentTimes {
    pub added_at: i64,
    pub completed_at: Option<i64>,
    /// How many polls ended with an empty file-list fetch for this finished
    /// torrent. Used to bound the retry-before-recording behaviour so a
    /// permanently failing fetch cannot keep the torrent in the session forever.
    pub empty_file_fetches: u32,
}

#[derive(Serialize)]
pub struct SpeedStats {
    pub mbps: f64,
}

#[derive(Serialize)]
pub struct PeerStats {
    pub live: usize,
    pub connecting: usize,
    pub queued: usize,
    pub seen: usize,
    pub dead: usize,
}

#[derive(Serialize)]
pub struct LiveSnapshot {
    pub peer_stats: PeerStats,
}

#[derive(Serialize)]
pub struct LiveStats {
    pub download_speed: SpeedStats,
    pub upload_speed: SpeedStats,
    pub snapshot: LiveSnapshot,
}

#[derive(Serialize)]
pub struct TorrentStats {
    pub state: String,
    pub progress_bytes: u64,
    pub total_bytes: u64,
    pub finished: bool,
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live: Option<LiveStats>,
}

impl From<&librqbit::TorrentStats> for TorrentStats {
    fn from(s: &librqbit::TorrentStats) -> Self {
        Self {
            state: s.state.to_string(),
            progress_bytes: s.progress_bytes,
            total_bytes: s.total_bytes,
            finished: s.finished,
            error: s.error.clone(),
            live: s.live.as_ref().map(|live| LiveStats {
                download_speed: SpeedStats { mbps: live.download_speed.mbps },
                upload_speed: SpeedStats { mbps: live.upload_speed.mbps },
                snapshot: LiveSnapshot {
                    peer_stats: PeerStats {
                        live: live.snapshot.peer_stats.live,
                        connecting: live.snapshot.peer_stats.connecting,
                        queued: live.snapshot.peer_stats.queued,
                        seen: live.snapshot.peer_stats.seen,
                        dead: live.snapshot.peer_stats.dead,
                    },
                },
            }),
        }
    }
}

fn is_blocked_ip(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            // Private: 10/8, 172.16/12, 192.168/16
            if o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168) {
                return true;
            }
            // Loopback 127/8
            if o[0] == 127 {
                return true;
            }
            // Unspecified 0/8 and broadcast
            if o[0] == 0 || (o[0] == 255 && o[1] == 255 && o[2] == 255 && o[3] == 255) {
                return true;
            }
            // Link-local 169.254/16
            if o[0] == 169 && o[1] == 254 {
                return true;
            }
            // CGNAT 100.64/10
            if o[0] == 100 && (64..=127).contains(&o[1]) {
                return true;
            }
            // Documentation/benchmark/test ranges
            if (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2))
                || (o[0] == 198 && ((18..=19).contains(&o[1]) || (o[1] == 51 && o[2] == 100)))
                || (o[0] == 203 && o[1] == 0 && o[2] == 113)
            {
                return true;
            }
            // Reserved 240/4
            if o[0] >= 240 {
                return true;
            }
            false
        }
        std::net::IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return true;
            }
            // fe80::/10 link-local and fc00::/7 unique-local
            let seg = v6.segments();
            if (seg[0] & 0xffc0) == 0xfe80 || (seg[0] & 0xfe00) == 0xfc00 {
                return true;
            }
            // IPv4-mapped addresses (e.g. ::ffff:127.0.0.1)
            if let Some(ip4) = v6.to_ipv4_mapped() {
                return is_blocked_ip(&std::net::IpAddr::V4(ip4));
            }
            false
        }
    }
}

async fn validate_magnet_or_url(input: &str) -> Result<(), String> {
    if input.starts_with("magnet:") {
        if !input.contains("xt=urn:btih:") {
            return Err("Invalid magnet URL: missing xt=urn:btih: parameter".to_string());
        }
        // Extract the info_hash value after xt=urn:btih:
        if let Some(hash_start) = input.find("xt=urn:btih:") {
            let hash_part = &input[hash_start + 12..];
            let hash = hash_part.split('&').next().unwrap_or("");
            if hash.len() != 40 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err("Invalid magnet URL: info_hash must be a 40-character hex string".to_string());
            }
        }
    } else if input.starts_with("http://") || input.starts_with("https://") {
        let url = reqwest::Url::parse(input).map_err(|_| "Invalid HTTP URL".to_string())?;
        let host = url
            .host_str()
            .ok_or_else(|| "Invalid HTTP URL: missing host".to_string())?
            .to_string();

        // Reject local hostnames outright
        if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
            return Err("HTTP URL host must not be local".to_string());
        }

        let blocked = if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            is_blocked_ip(&ip)
        } else {
            // Resolve hostname and reject if any address is loopback/private
            let resolved = tokio::net::lookup_host((host.as_str(), 80))
                .await
                .map_err(|_| "Could not resolve URL host".to_string())?;
            resolved.into_iter().any(|addr| is_blocked_ip(&addr.ip()))
        };

        if blocked {
            return Err("HTTP URL must point to a public address".to_string());
        }
    } else {
        return Err("Invalid torrent source: must be a magnet link or HTTP URL".to_string());
    }
    Ok(())
}

pub struct TorrentState {
    /// `None` until the librqbit session initializes. The state is managed up
    /// front so a transient init failure degrades to a clear command error
    /// instead of Tauri's "state not managed" panic, and can recover in place
    /// via the background retry in lib.rs.
    pub session: Arc<Mutex<Option<(Arc<Session>, u16)>>>,
    pub http_client: reqwest::Client,
    pub streamed_torrents: Arc<Mutex<HashSet<usize>>>,
    pub base_path: Arc<Mutex<String>>,
    pub clear_streaming_on_exit: Arc<AtomicBool>,
    pub api_credentials: String,
    pub api_userpass: String,
    pub torrent_times: Arc<Mutex<HashMap<usize, TorrentTimes>>>,
    pub completed: Arc<Mutex<CompletedStore>>,
    /// Set once the exit cleanup has been kicked off. `handle.exit(0)` re-emits
    /// `ExitRequested`, so without this flag the handler would prevent its own
    /// exit and the app would never terminate.
    pub exiting: Arc<AtomicBool>,
}

impl TorrentState {
    /// Shared accessor for the initialized session and its bound API port.
    /// Returns a clear error while the engine is (re)initializing.
    pub fn session(&self) -> Result<(Arc<Session>, u16), String> {
        self.session
            .lock()
            .map_err(|e| e.to_string())?
            .clone()
            .ok_or_else(|| "Torrent engine not initialized".to_string())
    }
}

#[tauri::command]
pub async fn set_download_path(
    state: State<'_, TorrentState>,
    path: String,
) -> Result<(), String> {
    let resolved = if path.trim().is_empty() {
        // Fall back to system Downloads folder
        use directories::UserDirs;
        let default = if let Some(user_dirs) = UserDirs::new() {
            user_dirs
                .download_dir()
                .unwrap_or(user_dirs.home_dir())
                .join("Buccaneer")
                .to_string_lossy()
                .to_string()
        } else {
            std::env::var("HOME")
                .map(|h| std::path::PathBuf::from(h).join("Downloads/Buccaneer"))
                .unwrap_or_else(|_| std::path::PathBuf::from("/tmp/Buccaneer"))
                .to_string_lossy()
                .to_string()
        };
        default
    } else {
        path
    };
    std::fs::create_dir_all(&resolved).map_err(|e| e.to_string())?;
    *state.base_path.lock().map_err(|e| e.to_string())? = resolved;
    Ok(())
}

#[tauri::command]
pub async fn update_clear_streaming_setting(
    state: State<'_, TorrentState>,
    value: bool,
) -> Result<(), String> {
    state
        .clear_streaming_on_exit
        .store(value, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
pub async fn update_ratelimits(
    state: State<'_, TorrentState>,
    download_kbps: f64,
    upload_kbps: f64,
) -> Result<(), String> {
    let download_bps = if download_kbps > 0.0 {
        Some((download_kbps * 1024.0) as u32)
    } else {
        None
    };

    let upload_bps = if upload_kbps > 0.0 {
        Some((upload_kbps * 1024.0) as u32)
    } else {
        None
    };

    let (_, api_port) = state.session()?;

    let body = serde_json::json!({
        "download_bps": download_bps,
        "upload_bps": upload_bps
    });

    let _res = state.http_client
        .post(format!("http://127.0.0.1:{}/torrents/limits", api_port))
        .header("Content-Type", "application/json")
        .header("Authorization", &state.api_credentials)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;

    Ok(())
}

#[tauri::command]
pub async fn add_torrent(
    state: State<'_, TorrentState>,
    magnet_or_url: String,
    stream: bool,
    only_files: Option<Vec<usize>>,
) -> Result<String, String> {
    validate_magnet_or_url(&magnet_or_url).await?;

    if let Some(ref files) = only_files {
        if files.is_empty() {
            return Err("File selection cannot be empty".to_string());
        }
        if files.iter().any(|&i| i > 10000) {
            return Err("Invalid file index: out of range".to_string());
        }
    }

    let add_torrent = AddTorrent::from_url(&magnet_or_url);
    
    let base = state.base_path.lock().map_err(|e| e.to_string())?.clone();
    let output_folder = if stream {
        Some(std::path::Path::new(&base).join("Streaming").to_string_lossy().to_string())
    } else {
        Some(base.clone())
    };

    let options = AddTorrentOptions {
        overwrite: true,
        output_folder,
        only_files,
        ..Default::default()
    };

    let (session, api_port) = state.session()?;

    let response = session
        .add_torrent(add_torrent, Some(options))
        .await
        .map_err(|e| e.to_string())?;

    let (id, fresh_add) = match response {
        librqbit::AddTorrentResponse::Added(id, _) => (id, true),
        librqbit::AddTorrentResponse::AlreadyManaged(id, _) => (id, false),
        librqbit::AddTorrentResponse::ListOnly(_) => {
            return Err("ListOnly not supported".to_string())
        }
    };

    if stream {
        // A torrent only participates in the exit-time streaming cleanup when
        // its files actually live in the Streaming subfolder. A fresh add uses
        // exactly `base/Streaming`, but an AlreadyManaged response can hand
        // back a torrent that was originally added as a regular download into
        // the base folder — tracking it here would make the exit handler
        // delete those regular downloads.
        let is_streaming_output = if fresh_add {
            true
        } else {
            torrent_is_streaming(&state.http_client, &state.api_credentials, api_port, id, &base)
                .await
        };
        if is_streaming_output {
            if let Ok(mut streams) = state.streamed_torrents.lock() {
                streams.insert(id);
            }
        }
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    if let Ok(mut times) = state.torrent_times.lock() {
        times.entry(id).or_insert(TorrentTimes {
            added_at: now,
            completed_at: None,
            empty_file_fetches: 0,
        });
    }

    Ok(id.to_string())
}

#[tauri::command]
pub async fn pause_torrent(state: State<'_, TorrentState>, id: String) -> Result<(), String> {
    let parsed_id: usize = id.parse().map_err(|_| "Invalid ID".to_string())?;
    let (session, _) = state.session()?;
    if let Some(handle) = session.get(librqbit::api::TorrentIdOrHash::Id(parsed_id)) {
        session
            .pause(&handle)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn resume_torrent(state: State<'_, TorrentState>, id: String) -> Result<(), String> {
    let parsed_id: usize = id.parse().map_err(|_| "Invalid ID".to_string())?;
    let (session, _) = state.session()?;
    if let Some(handle) = session.get(librqbit::api::TorrentIdOrHash::Id(parsed_id)) {
        session
            .unpause(&handle)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn remove_torrent(
    state: State<'_, TorrentState>,
    id: String,
    delete_files: bool,
) -> Result<(), String> {
    if let Some(hash) = id.strip_prefix("c:") {
        let entry = {
            let mut store = state.completed.lock().map_err(|e| e.to_string())?;
            store.remove(hash).map_err(|e| e.to_string())?
        };
        if let Some(entry) = entry {
            if delete_files {
                // Historical entries written by older builds can list files
                // that actually belong to other downloads (the whole shared
                // folder used to be recorded). Never delete a path that another
                // download still owns, whether it is in the history or live.
                let mut protected: HashSet<String> = HashSet::new();
                if let Ok(store) = state.completed.lock() {
                    for other in store.entries() {
                        if other.info_hash.eq_ignore_ascii_case(&entry.info_hash)
                            || other.output_folder != entry.output_folder
                        {
                            continue;
                        }
                        protected.extend(other.files.iter().cloned());
                    }
                }
                if let Ok((_, api_port)) = state.session() {
                    protected.extend(live_torrent_files(&state, api_port).await);
                }

                let to_delete = CompletedEntry {
                    files: entry
                        .files
                        .iter()
                        .filter(|f| !protected.contains(*f))
                        .cloned()
                        .collect(),
                    ..entry.clone()
                };
                delete_entry_files(&to_delete);
            }
        }
        return Ok(());
    }

    let parsed_id: usize = id.parse().map_err(|_| "Invalid ID".to_string())?;
    if let Ok(mut times) = state.torrent_times.lock() {
        times.remove(&parsed_id);
    }
    let (session, _) = state.session()?;
    session
        .delete(librqbit::api::TorrentIdOrHash::Id(parsed_id), delete_files)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// True when `output_folder` is at or below `<base>/Streaming`. Used to decide
/// whether a torrent belongs to the streaming cleanup without trusting add-time
/// flags alone (AlreadyManaged can hand back a regular download's id).
pub(crate) fn is_under_streaming(base: &str, output_folder: &str) -> bool {
    let base_path = std::path::Path::new(base);
    let streaming_path = base_path.join("Streaming");
    let output_path = std::path::Path::new(output_folder);
    output_path.starts_with(&streaming_path)
}

/// Query the torrent's recorded output folder via the internal HTTP API and
/// report whether it lives under the Streaming subfolder.
async fn torrent_is_streaming(
    client: &reqwest::Client,
    credentials: &str,
    api_port: u16,
    id: usize,
    base: &str,
) -> bool {
    let url = format!("http://127.0.0.1:{}/torrents/{}", api_port, id);
    let Ok(resp) = client
        .get(&url)
        .header("Authorization", credentials)
        .send()
        .await
    else {
        return false;
    };
    let Ok(json) = resp.json::<serde_json::Value>().await else {
        return false;
    };
    let Some(output) = json.get("output_folder").and_then(|o| o.as_str()) else {
        return false;
    };
    is_under_streaming(base, output)
}

/// Ids of every managed torrent whose output folder lives under `<base>/Streaming`.
/// Unlike `streamed_torrents` (in-memory only) this also finds torrents restored
/// from librqbit's persistence, which must not survive a folder wipe.
pub async fn streaming_torrent_ids(
    client: &reqwest::Client,
    credentials: &str,
    api_port: u16,
    base: &str,
) -> Vec<usize> {
    let url = format!("http://127.0.0.1:{}/torrents", api_port);
    let Ok(resp) = client
        .get(&url)
        .header("Authorization", credentials)
        .send()
        .await
    else {
        return Vec::new();
    };
    let Ok(json) = resp.json::<serde_json::Value>().await else {
        return Vec::new();
    };
    json.get("torrents")
        .and_then(|t| t.as_array())
        .map(|torrents| {
            torrents
                .iter()
                .filter_map(|t| {
                    let id = t.get("id").and_then(|v| v.as_u64())? as usize;
                    let output = t.get("output_folder").and_then(|o| o.as_str())?;
                    is_under_streaming(base, output).then_some(id)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Remove every streamed torrent from librqbit's `session.json` (plus its
/// `.torrent`/`.bitv` sidecars) and return how many entries were dropped.
///
/// This MUST run before the session is created: librqbit restores persisted
/// torrents inside `Session::new_with_opts`, reopening their output folders —
/// which recreates `<base>/Streaming` and restarts the download. Wiping the
/// folder first is therefore not enough after an unclean exit.
///
/// A `session.json` that fails to parse is left untouched (returns 0) so a
/// corrupt file is never destroyed by the cleanup.
pub fn purge_streamed_from_persistence(persistence_dir: &std::path::Path, base: &str) -> usize {
    let db_path = persistence_dir.join("session.json");
    let Ok(raw) = std::fs::read_to_string(&db_path) else {
        return 0;
    };
    let mut db: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(db) => db,
        Err(e) => {
            log::warn!("Cannot parse {:?}: {} — skipping streamed purge", db_path, e);
            return 0;
        }
    };

    let Some(torrents) = db.get_mut("torrents").and_then(|t| t.as_object_mut()) else {
        return 0;
    };

    let streamed_ids: Vec<String> = torrents
        .iter()
        .filter(|(_, t)| {
            t.get("output_folder")
                .and_then(|o| o.as_str())
                .is_some_and(|output| is_under_streaming(base, output))
        })
        .map(|(id, _)| id.clone())
        .collect();
    if streamed_ids.is_empty() {
        return 0;
    }

    let mut sidecars: Vec<String> = Vec::new();
    for id in &streamed_ids {
        if let Some(entry) = torrents.remove(id) {
            if let Some(hash) = entry.get("info_hash").and_then(|h| h.as_str()) {
                sidecars.push(hash.to_string());
            }
        }
    }

    let Ok(bytes) = serde_json::to_vec(&db) else {
        return 0;
    };
    let tmp = db_path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, &bytes) {
        let _ = std::fs::remove_file(&tmp);
        log::error!("Cannot write {:?}: {}", tmp, e);
        return 0;
    }
    if let Err(e) = crate::rename_overwrite(&tmp, &db_path) {
        let _ = std::fs::remove_file(&tmp);
        log::error!("Cannot replace {:?}: {}", db_path, e);
        return 0;
    }

    for hash in sidecars {
        for ext in ["torrent", "bitv"] {
            let _ = std::fs::remove_file(persistence_dir.join(format!("{}.{}", hash, ext)));
        }
    }

    streamed_ids.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "buccaneer-test-{}-{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(hash: &str, output: &str) -> serde_json::Value {
        serde_json::json!({
            "info_hash": hash,
            "output_folder": output,
            "trackers": [],
            "only_files": null,
            "is_paused": false,
        })
    }

    #[test]
    fn is_under_streaming_matches_only_the_streaming_subtree() {
        assert!(is_under_streaming("/base", "/base/Streaming"));
        assert!(is_under_streaming("/base", "/base/Streaming/Movie/file.mkv"));
        assert!(!is_under_streaming("/base", "/base"));
        assert!(!is_under_streaming("/base", "/base/StreamingExtra"));
        assert!(!is_under_streaming("/base", "/other/Streaming"));
    }

    #[test]
    fn purge_drops_streamed_entries_and_their_sidecars() {
        let dir = temp_dir("purge");
        let db = serde_json::json!({
            "torrents": {
                "0": entry("aaa", "/base/Streaming"),
                "1": entry("bbb", "/base"),
            }
        });
        std::fs::write(dir.join("session.json"), serde_json::to_vec(&db).unwrap()).unwrap();
        for name in ["aaa.torrent", "aaa.bitv", "bbb.torrent", "bbb.bitv"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }

        assert_eq!(purge_streamed_from_persistence(&dir, "/base"), 1);

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("session.json")).unwrap())
                .unwrap();
        let torrents = after.get("torrents").and_then(|t| t.as_object()).unwrap();
        assert_eq!(torrents.len(), 1);
        assert_eq!(torrents["1"]["output_folder"], "/base");
        assert!(!dir.join("aaa.torrent").exists());
        assert!(!dir.join("aaa.bitv").exists());
        assert!(dir.join("bbb.torrent").exists());
        assert!(dir.join("bbb.bitv").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn purge_never_destroys_an_unparsable_session_file() {
        let dir = temp_dir("corrupt");
        std::fs::write(dir.join("session.json"), b"{not json").unwrap();

        assert_eq!(purge_streamed_from_persistence(&dir, "/base"), 0);
        assert_eq!(
            std::fs::read_to_string(dir.join("session.json")).unwrap(),
            "{not json"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn purge_is_a_noop_without_a_session_file() {
        let dir = temp_dir("missing");
        assert_eq!(purge_streamed_from_persistence(&dir, "/base"), 0);
        assert!(!dir.join("session.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn completed_entry(output: &std::path::Path, files: &[&str]) -> CompletedEntry {
        CompletedEntry {
            info_hash: "hash".to_string(),
            name: "torrent".to_string(),
            total_bytes: 0,
            output_folder: output.to_string_lossy().to_string(),
            files: files.iter().map(|f| f.to_string()).collect(),
            finished_at: 0,
        }
    }

    fn write_file(path: &std::path::Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    #[test]
    fn scan_only_walks_declared_top_level_entries() {
        let dir = temp_dir("scan-scope");
        write_file(&dir.join("A/a.mkv"));
        write_file(&dir.join("B/b.mkv"));
        write_file(&dir.join("cover.jpg"));

        let known = vec!["A/a.mkv".to_string(), "cover.jpg".to_string()];
        let scanned = scan_known_files(dir.to_str().unwrap(), &known);

        assert_eq!(
            scanned,
            vec!["A/a.mkv".to_string(), "cover.jpg".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_keeps_nested_files_of_a_folder_torrent() {
        let dir = temp_dir("scan-folder");
        write_file(&dir.join("Show/e01.mkv"));
        write_file(&dir.join("Show/sub/it.srt"));
        write_file(&dir.join("Other/o.mkv"));

        let known = vec!["Show/e01.mkv".to_string(), "Show/sub/it.srt".to_string()];
        let mut scanned = scan_known_files(dir.to_str().unwrap(), &known);
        scanned.sort();

        assert_eq!(
            scanned,
            vec![
                "Show/e01.mkv".to_string(),
                "Show/sub/it.srt".to_string()
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_never_adopts_files_without_a_snapshot() {
        let dir = temp_dir("scan-empty");
        write_file(&dir.join("B/b.mkv"));

        assert!(scan_known_files(dir.to_str().unwrap(), &[]).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_does_not_adopt_other_downloads_when_files_were_removed() {
        let dir = temp_dir("scan-regression");
        write_file(&dir.join("B/b.mkv"));

        // Torrent A only declared A/a.mkv, which the user deleted from Finder.
        let known = vec!["A/a.mkv".to_string()];
        assert!(scan_known_files(dir.to_str().unwrap(), &known).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_removes_only_recorded_files() {
        let dir = temp_dir("delete-scope");
        write_file(&dir.join("A/a.mkv"));
        write_file(&dir.join("B/b.mkv"));

        let entry = completed_entry(&dir, &["A/a.mkv"]);
        delete_entry_files(&entry);

        assert!(!dir.join("A/a.mkv").exists());
        assert!(!dir.join("A").exists());
        assert!(dir.join("B/b.mkv").exists());
        assert!(dir.exists(), "the shared download root must survive");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_keeps_extra_files_inside_a_folder_torrent() {
        let dir = temp_dir("delete-folder");
        write_file(&dir.join("Show/e01.mkv"));
        write_file(&dir.join("Show/sub/it.srt"));
        write_file(&dir.join("Show/notes.txt"));

        let entry = completed_entry(&dir, &["Show/e01.mkv", "Show/sub/it.srt"]);
        delete_entry_files(&entry);

        assert!(!dir.join("Show/e01.mkv").exists());
        assert!(!dir.join("Show/sub/it.srt").exists());
        assert!(!dir.join("Show/sub").exists());
        assert!(dir.join("Show/notes.txt").exists());
        assert!(dir.join("Show").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_rejects_paths_outside_the_output_folder() {
        let root = temp_dir("delete-traversal");
        let base = root.join("base");
        std::fs::create_dir_all(&base).unwrap();
        let outside = root.join("outside.txt");
        write_file(&outside);
        write_file(&base.join("A/a.mkv"));

        let entry = completed_entry(&base, &["../outside.txt", "/etc/hosts"]);
        delete_entry_files(&entry);

        assert!(outside.exists(), "must not escape the output folder");
        assert!(base.join("A/a.mkv").exists());
        assert!(base.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn delete_does_not_follow_symlinked_directories() {
        use std::os::unix::fs::symlink;

        let root = temp_dir("delete-symlink");
        let base = root.join("base");
        let outside = root.join("outside");
        std::fs::create_dir_all(&base).unwrap();
        write_file(&outside.join("victim.txt"));
        symlink(&outside, base.join("link")).unwrap();

        let entry = completed_entry(&base, &["link/victim.txt"]);
        delete_entry_files(&entry);

        assert!(outside.join("victim.txt").exists());
        assert!(base.join("link").exists(), "the symlink is not a torrent file");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitized_relative_path_rejects_escapes() {
        assert_eq!(
            sanitized_relative_path("A/a.mkv"),
            Some(std::path::PathBuf::from("A/a.mkv"))
        );
        assert!(sanitized_relative_path("").is_none());
        assert!(sanitized_relative_path("../outside").is_none());
        assert!(sanitized_relative_path("A/../../outside").is_none());
        assert!(sanitized_relative_path("/absolute/path").is_none());
    }
}

fn delete_entry_files(entry: &CompletedEntry) {
    let base = std::path::Path::new(&entry.output_folder);
    let Ok(base_canonical) = std::fs::canonicalize(base) else {
        return;
    };

    let mut parents = std::collections::HashSet::new();
    for rel in &entry.files {
        // Never trust the recorded path: the store is a plain JSON file.
        let Some(clean) = sanitized_relative_path(rel) else {
            log::warn!(
                "Refusing to delete suspicious path {:?} recorded for {:?}",
                rel,
                entry.name
            );
            continue;
        };
        // Resolve the parent and make sure it really is inside the base: a
        // symlinked directory inside the output folder must not let the delete
        // escape it. The file itself may be a symlink — `remove_file` removes
        // the link, never its target.
        let Some(name) = clean.file_name() else {
            continue;
        };
        let Some(parent) = base_canonical.join(&clean).parent().map(|p| p.to_path_buf()) else {
            continue;
        };
        let Ok(parent_canonical) = parent.canonicalize() else {
            continue;
        };
        if !parent_canonical.starts_with(&base_canonical) {
            log::warn!(
                "Refusing to delete {:?}: it resolves outside {:?}",
                rel,
                entry.output_folder
            );
            continue;
        }
        let p = parent_canonical.join(name);
        let _ = std::fs::remove_file(&p);
        parents.insert(parent_canonical);
    }

    // Only prune empty directories strictly inside the output folder; the
    // folder itself may be the shared download root and must never go away.
    let mut dirs: Vec<_> = parents
        .into_iter()
        .filter(|d| d != &base_canonical && d.starts_with(&base_canonical))
        .collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let empty = std::fs::read_dir(&d)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if empty {
            let _ = std::fs::remove_dir(&d);
        }
    }
}

#[tauri::command]
pub async fn get_active_torrents(
    state: State<'_, TorrentState>,
) -> Result<serde_json::Value, String> {
    let (session, api_port) = state.session()?;
    let url = format!("http://127.0.0.1:{}/torrents", api_port);
    let res = state.http_client
        .get(&url)
        .header("Authorization", &state.api_credentials)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let mut json: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;

    if let Some(torrents) = json.get_mut("torrents").and_then(|t| t.as_array_mut()) {
        let streams = if let Ok(s) = state.streamed_torrents.lock() {
            s.clone()
        } else {
            std::collections::HashSet::new()
        };
        
        // We need to fetch stats internally since the HTTP /torrents endpoint omits them
        let stats_map = session.with_torrents(|internal_torrents| {
            let mut map = HashMap::new();
            for (id, handle) in internal_torrents {
                let stats = TorrentStats::from(&handle.stats());
                map.insert(id, serde_json::to_value(stats).unwrap_or_default());
            }
            map
        });
        
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;

        // Track completion times, detect finished downloads and prepare them
        // for removal from the session (which closes their file descriptors).
        struct CompletionInfo {
            id: usize,
            info_hash: String,
            name: String,
            output: String,
            total: u64,
            finished_at: i64,
        }

        let mut completions: Vec<CompletionInfo> = Vec::new();
        if let Ok(mut times) = state.torrent_times.lock() {
            for t in torrents.iter_mut() {
                if let Some(id) = t.get("id").and_then(|id| id.as_u64()) {
                    let id_usize = id as usize;
                    let is_stream = streams.contains(&id_usize);
                    let info_hash = t
                        .get("info_hash")
                        .and_then(|h| h.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = t
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("Unknown")
                        .to_string();
                    let output = t
                        .get("output_folder")
                        .and_then(|o| o.as_str())
                        .unwrap_or("")
                        .to_string();
                    if let Some(obj) = t.as_object_mut() {
                        obj.insert("is_stream".to_string(), serde_json::Value::Bool(is_stream));

                        if let Some(stats_val) = stats_map.get(&id_usize) {
                            obj.insert("stats".to_string(), stats_val.clone());

                            let finished = stats_val
                                .get("finished")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            if finished {
                                let entry = times.entry(id_usize).or_insert(TorrentTimes {
                                    added_at: now,
                                    completed_at: None,
                                    empty_file_fetches: 0,
                                });
                                if entry.completed_at.is_none() {
                                    entry.completed_at = Some(now);
                                }

                                if !is_stream {
                                    let total = stats_val
                                        .get("total_bytes")
                                        .and_then(|v| v.as_u64())
                                        .unwrap_or(0);
                                    completions.push(CompletionInfo {
                                        id: id_usize,
                                        info_hash,
                                        name,
                                        output,
                                        total,
                                        finished_at: now,
                                    });
                                }
                            }
                        }

                        // Add timing to response
                        if let Some(entry) = times.get(&id_usize) {
                            obj.insert("added_at".to_string(), serde_json::Value::Number(serde_json::Number::from(entry.added_at)));
                            if let Some(completed) = entry.completed_at {
                                obj.insert("completed_at".to_string(), serde_json::Value::Number(serde_json::Number::from(completed)));
                            }
                        }
                    }
                }
            }
        }

        // Record finished downloads in the completed-history store and remove
        // them from the session so their file handles are closed.
        //
        // The recorded file list is exactly what "Delete Files" will later act
        // on, so an empty snapshot must be a last resort: it is retried within
        // the poll and, if it keeps failing, the recording is postponed to the
        // next poll a bounded number of times.
        const MAX_EMPTY_FILE_FETCHES: u32 = 5;
        if !completions.is_empty() {
            let to_record: Vec<CompletionInfo> = {
                let store = state.completed.lock().map_err(|e| e.to_string())?;
                completions
                    .into_iter()
                    .filter(|c| !c.info_hash.is_empty() && !store.contains(&c.info_hash))
                    .collect()
            };

            let mut dropped: HashSet<usize> = HashSet::new();

            for c in to_record {
                let mut files = Vec::new();
                for attempt in 0..3u32 {
                    files = fetch_torrent_files(
                        &state.http_client,
                        &state.api_credentials,
                        api_port,
                        c.id,
                    )
                    .await;
                    if !files.is_empty() {
                        break;
                    }
                    if attempt < 2 {
                        tokio::time::sleep(std::time::Duration::from_millis(
                            200 * u64::from(attempt + 1),
                        ))
                        .await;
                    }
                }

                if files.is_empty() {
                    // Keep the torrent live so the next poll retries the fetch.
                    // After a few failures record it anyway: without a snapshot
                    // "Delete Files" is a no-op, which is far safer than
                    // guessing at paths on disk.
                    let attempts = if let Ok(mut times) = state.torrent_times.lock() {
                        let entry = times.entry(c.id).or_insert(TorrentTimes {
                            added_at: c.finished_at,
                            completed_at: Some(c.finished_at),
                            empty_file_fetches: 0,
                        });
                        entry.empty_file_fetches += 1;
                        entry.empty_file_fetches
                    } else {
                        MAX_EMPTY_FILE_FETCHES
                    };
                    if attempts < MAX_EMPTY_FILE_FETCHES {
                        continue;
                    }
                    log::warn!(
                        "Recording {:?} without a file list after {} failed fetches",
                        c.name,
                        attempts
                    );
                }

                {
                    let mut store = state.completed.lock().map_err(|e| e.to_string())?;
                    let _ = store.add(CompletedEntry {
                        info_hash: c.info_hash.to_lowercase(),
                        name: c.name,
                        total_bytes: c.total,
                        output_folder: c.output,
                        files,
                        finished_at: c.finished_at,
                    });
                }
                // Closing the torrent releases its file descriptors.
                let _ = session
                    .delete(librqbit::api::TorrentIdOrHash::Id(c.id), false)
                    .await;
                dropped.insert(c.id);
            }

            // The removed torrents are now represented by the history entries
            // below; drop them from the live list to avoid a transient duplicate.
            if !dropped.is_empty() {
                torrents.retain(|t| {
                    let id = t.get("id").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    !dropped.contains(&id)
                });
            }
        }

        // Merge the completed-downloads history into the response so finished
        // downloads remain visible after being removed from the session.
        {
            let live_hashes: HashSet<String> = torrents
                .iter()
                .filter_map(|t| t.get("info_hash").and_then(|h| h.as_str()))
                .map(|h| h.to_lowercase())
                .collect();

            // Snapshot the history under a short lock, then release it before
            // any disk I/O (re-scanning) so a slow folder never blocks the poll.
            let history: Vec<CompletedEntry> = {
                let store = state.completed.lock().map_err(|e| e.to_string())?;
                store.entries().to_vec()
            };

            for entry in history {
                if live_hashes.contains(&entry.info_hash.to_lowercase()) {
                    // Still live in the session: an earlier session.delete likely
                    // failed, leaving the file descriptors open. Drop the history
                    // entry so the next poll re-records it and retries the delete.
                    let _ = state
                        .completed
                        .lock()
                        .map_err(|e| e.to_string())?
                        .remove(&entry.info_hash);
                    continue;
                }
                let mut files = entry.files.clone();
                let needs_rescan = files.is_empty()
                    || !any_file_exists(&entry.output_folder, &files);
                if needs_rescan {
                    // The completion-time snapshot can go stale if files were
                    // moved or removed behind our back. Rebuild it from disk,
                    // but ONLY inside the top-level entries the torrent already
                    // declared: the output folder is shared by every download,
                    // so a blind scan would adopt unrelated files and make
                    // "Delete Files" destroy them.
                    let scanned = scan_known_files(&entry.output_folder, &files);
                    if !scanned.is_empty() {
                        files = scanned.clone();
                        let _ = state
                            .completed
                            .lock()
                            .map_err(|e| e.to_string())?
                            .set_files(&entry.info_hash, scanned);
                    }
                }
                torrents.push(serde_json::json!({
                    "id": format!("c:{}", entry.info_hash),
                    "name": entry.name,
                    "info_hash": entry.info_hash,
                    "output_folder": entry.output_folder,
                    "is_stream": false,
                    "is_completed_history": true,
                    "completed_at": entry.finished_at,
                    "files": files,
                    "stats": {
                        "state": "completed",
                        "finished": true,
                        "total_bytes": entry.total_bytes,
                        "progress_bytes": entry.total_bytes,
                    },
                }));
            }
        }
    }

    Ok(json)
}

/// Resolve a path recorded by a torrent (relative to its output folder),
/// rejecting anything that could escape that folder: absolute paths, `..`
/// components, prefixes and empty entries.
fn sanitized_relative_path(rel: &str) -> Option<std::path::PathBuf> {
    let mut clean = std::path::PathBuf::new();
    for component in std::path::Path::new(rel).components() {
        match component {
            std::path::Component::Normal(part) => clean.push(part),
            _ => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

/// Rebuild the file list of a completed torrent from disk, restricted to the
/// top-level entries it already declared (`known`). When `known` is empty no
/// scan happens at all: the output folder is shared by every download, so
/// there is no safe way to tell which files belong to this torrent.
///
/// Symlinks are never followed — a symlinked directory pointing at an ancestor
/// would otherwise cause the traversal to loop forever and could pull in files
/// that belong to another download.
fn scan_known_files(output_folder: &str, known: &[String]) -> Vec<String> {
    let base = std::path::Path::new(output_folder);
    let Ok(base_canonical) = std::fs::canonicalize(base) else {
        return Vec::new();
    };

    // Unique top-level entries of the torrent: "Show/sub/it.srt" -> "Show".
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    for rel in known {
        let Some(clean) = sanitized_relative_path(rel) else {
            continue;
        };
        let Some(first) = clean.components().next() else {
            continue;
        };
        let root = std::path::PathBuf::from(first.as_os_str());
        if !roots.contains(&root) {
            roots.push(root);
        }
    }

    let mut files = Vec::new();
    for root in roots {
        let path = base_canonical.join(&root);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_file() {
            files.push(root.to_string_lossy().to_string());
            continue;
        }
        if !meta.is_dir() {
            // Symlink or special file: leave it alone.
            continue;
        }

        let mut visited = std::collections::HashSet::new();
        let mut stack = vec![path];
        while let Some(dir) = stack.pop() {
            if !visited.insert(dir.clone()) {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if file_type.is_symlink() {
                    continue;
                }
                if file_type.is_dir() {
                    stack.push(path);
                } else if file_type.is_file() {
                    if let Ok(rel) = path.strip_prefix(&base_canonical) {
                        files.push(rel.to_string_lossy().to_string());
                    }
                }
            }
        }
    }
    files
}

/// True when at least one of the recorded file paths still exists on disk.
/// Used to detect stale/incorrect snapshots that deserve a disk re-scan.
fn any_file_exists(output_folder: &str, files: &[String]) -> bool {
    let base = std::path::Path::new(output_folder);
    files.iter().any(|rel| {
        sanitized_relative_path(rel)
            .map(|clean| base.join(clean).is_file())
            .unwrap_or(false)
    })
}

/// File paths (relative to their output folder) of every torrent still live in
/// the session. Used to avoid deleting files that belong to another download
/// when a completed-history entry has a stale or polluted file list.
async fn live_torrent_files(state: &State<'_, TorrentState>, port: u16) -> HashSet<String> {
    let url = format!("http://127.0.0.1:{}/torrents", port);
    let Ok(res) = state
        .http_client
        .get(&url)
        .header("Authorization", &state.api_credentials)
        .send()
        .await
    else {
        return HashSet::new();
    };
    let Ok(json) = res.json::<serde_json::Value>().await else {
        return HashSet::new();
    };

    let ids: Vec<usize> = json
        .get("torrents")
        .and_then(|t| t.as_array())
        .map(|torrents| {
            torrents
                .iter()
                .filter_map(|t| t.get("id").and_then(|v| v.as_u64()).map(|v| v as usize))
                .collect()
        })
        .unwrap_or_default();

    let mut files = HashSet::new();
    for id in ids {
        files.extend(
            fetch_torrent_files(&state.http_client, &state.api_credentials, port, id).await,
        );
    }
    files
}

async fn fetch_torrent_files(
    client: &reqwest::Client,
    credentials: &str,
    port: u16,
    id: usize,
) -> Vec<String> {
    let url = format!("http://127.0.0.1:{}/torrents/{}", port, id);
    if let Ok(resp) = client
        .get(&url)
        .header("Authorization", credentials)
        .send()
        .await
    {
        if let Ok(json) = resp.json::<serde_json::Value>().await {
            if let Some(files) = json.get("files").and_then(|f| f.as_array()) {
                return files
                    .iter()
                    .filter_map(|f| f.get("name").and_then(|n| n.as_str()).map(String::from))
                    .collect();
            }
        }
    }
    Vec::new()
}

#[tauri::command]
pub async fn get_torrent_details(
    state: State<'_, TorrentState>,
    id: String,
) -> Result<serde_json::Value, String> {
    // Validate id is numeric to prevent path traversal
    id.parse::<usize>().map_err(|_| "Invalid torrent ID: must be numeric".to_string())?;
    let (_, api_port) = state.session()?;
    let url = format!("http://127.0.0.1:{}/torrents/{}", api_port, id);
    let res = state.http_client
        .get(&url)
        .header("Authorization", &state.api_credentials)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let json: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;
    Ok(json)
}

#[derive(Serialize, Deserialize, Clone)]
pub struct FileNode {
    pub index: usize,
    pub name: String,
    pub size: u64,
}

#[tauri::command]
pub async fn get_torrent_metadata(
    state: State<'_, TorrentState>,
    magnet_or_url: String,
) -> Result<Vec<FileNode>, String> {
    validate_magnet_or_url(&magnet_or_url).await?;
    let add_torrent = AddTorrent::from_url(&magnet_or_url);
    let options = AddTorrentOptions {
        list_only: true,
        ..Default::default()
    };

    let (session, _) = state.session()?;

    let response = session
        .add_torrent(add_torrent, Some(options))
        .await
        .map_err(|e| e.to_string())?;

    match response {
        librqbit::AddTorrentResponse::ListOnly(res) => {
            let mut files = Vec::new();
            if let Ok(details) = res.info.iter_file_details() {
                for (idx, fd) in details.enumerate() {
                    let name = fd.filename.to_string().unwrap_or_else(|_| "Unknown".to_string());
                    files.push(FileNode {
                        index: idx,
                        name,
                        size: fd.len,
                    });
                }
            }
            Ok(files)
        }
        _ => Err("Expected ListOnly response. Torrent might already be managed.".to_string()),
    }
}


