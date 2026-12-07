import { invoke } from '@tauri-apps/api/core';
import type { KnabenResponse } from '../types/knaben';
import { loadSettings } from './settings';

// ─── Knaben Torrent Search ────────────────────────────────────────────────────
// All network traffic routes through the Tauri Rust backend, which calls the
// Knaben v2 API. Tracker filtering (see ALLOWED_TRACKERS) is applied server-side
// via the `t=` parameter, and the `unsafe` / `xxx` flags follow the user's
// "Hide unsafe" / "Hide adult content" settings.

export async function searchTorrents(
  query: string,
  mediaType?: 'movie' | 'tv' | null,
  source?: string,
  tvId?: number | null,
): Promise<KnabenResponse> {
  // Settings are loaded from disk once and cached; this resolves immediately
  // after app startup and falls back to defaults if the file is unreadable.
  const settings = await loadSettings();
  return await invoke('search_torrents', {
    query,
    mediaType: mediaType ?? null,
    source: source ?? 'knaben',
    tvId: tvId ?? null,
    hideUnsafe: settings.hideUnsafe,
    hideXxx: settings.hideXxx,
  });
}

// ─── Utility ──────────────────────────────────────────────────────────────────

export function formatBytes(bytes: number): string {
  if (bytes === 0) return '—';
  const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB', 'EB'];
  const i = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  return `${(bytes / Math.pow(1024, i)).toFixed(1)} ${units[i]}`;
}
