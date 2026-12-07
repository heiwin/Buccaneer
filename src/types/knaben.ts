// ─── Knaben API Type Definitions ─────────────────────────────────────────────

// Tracker ids accepted by the Knaben v2 API (`t=` parameter). Sukebei (adult
// anime) and RuTracker are intentionally excluded from searches.
export type AllowedTracker =
  | '1337x'
  | 'eztv'
  | 'nyaasi'
  | 'thepiratebay'
  | 'tokyotosho'
  | 'yts';

export const ALLOWED_TRACKERS: AllowedTracker[] = [
  '1337x',
  'eztv',
  'nyaasi',
  'thepiratebay',
  'tokyotosho',
  'yts',
];

export interface TorrentResult {
  id: string;
  title: string;
  tracker: string;
  trackerId: string;
  magnetUrl: string | null;
  link?: string | null;
  hash: string | null;
  bytes: number;
  seeders: number;
  peers: number;
  category: string;
  date: string;
  lastSeen: string;
  virusDetection: number;
  details: string;
  onlyFiles?: number[];
  // ── v2-only fields (optional so cached/legacy payloads stay valid) ──
  categoryId?: number[];
  description?: string | null;
  grabs?: number;
  liveSeeders?: number;
  livePeers?: number;
  score?: number | null;
  cachedOrigin?: string;
}

export interface KnabenResponse {
  total: {
    value: number;
    relation: string;
  };
  max_score: number | null;
  hits: TorrentResult[];
}


