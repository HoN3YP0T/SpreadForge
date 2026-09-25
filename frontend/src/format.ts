// Display formatting only. Values that are decimal strings on the wire are
// never converted for anything but display; a missing value renders as an
// em dash, never as a fabricated zero.

export const NA = "—";

export function fmtNum(value: string | number | null | undefined, digits = 2): string {
  if (value === null || value === undefined || value === "") return NA;
  const n = typeof value === "string" ? Number(value) : value;
  if (!Number.isFinite(n)) return NA;
  return n.toLocaleString(undefined, { minimumFractionDigits: digits, maximumFractionDigits: digits });
}

// Signed money with an explicit + for gains.
export function fmtSigned(value: string | number | null | undefined, digits = 2): string {
  if (value === null || value === undefined || value === "") return NA;
  const n = typeof value === "string" ? Number(value) : value;
  if (!Number.isFinite(n)) return NA;
  const s = fmtNum(Math.abs(n), digits);
  return n > 0 ? `+${s}` : n < 0 ? `-${s}` : s;
}

// A decimal string trimmed of trailing zeros, exactly as received (no
// float conversion) - for prices/sizes where the exact value matters.
export function fmtDec(value: string | null | undefined): string {
  if (value === null || value === undefined || value === "") return NA;
  if (!/^-?\d+(\.\d+)?$/.test(value)) return value;
  return value.includes(".") ? value.replace(/\.?0+$/, "") : value;
}

export function fmtPct(value: number | null | undefined, digits = 1): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return NA;
  return `${(value * 100).toFixed(digits)}%`;
}

export function fmtTime(iso: string | number | null | undefined): string {
  if (iso === null || iso === undefined || iso === "") return NA;
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return NA;
  return d.toLocaleTimeString(undefined, { hour12: false });
}

export function fmtDateTime(iso: string | number | null | undefined): string {
  if (iso === null || iso === undefined || iso === "") return NA;
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return NA;
  return d.toLocaleString(undefined, { hour12: false });
}

// "850ms", "12s", "4m", "3h", "2d"
export function fmtAge(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) return NA;
  if (ms < 0) return `-${fmtAge(-ms)}`;
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const s = ms / 1000;
  if (s < 60) return `${s.toFixed(s < 10 ? 1 : 0)}s`;
  const m = s / 60;
  if (m < 60) return `${Math.floor(m)}m`;
  const h = m / 60;
  if (h < 48) return `${Math.floor(h)}h`;
  return `${Math.floor(h / 24)}d`;
}

export function ageSince(iso: string | number | null | undefined, nowMs: number): number | null {
  if (iso === null || iso === undefined || iso === "") return null;
  const t = new Date(iso).getTime();
  return Number.isNaN(t) ? null : nowMs - t;
}

export function shortId(id: string | null | undefined, len = 8): string {
  if (!id) return NA;
  return id.length > len ? `${id.slice(0, len)}…` : id;
}

export function bpsToPct(bps: number): string {
  return `${(bps / 100).toFixed(bps % 100 === 0 ? 0 : 2)}%`;
}

// Compact size for dense tables: 12645.47 -> "12.6k". Display only.
export function fmtCompact(value: string | null | undefined): string {
  if (value === null || value === undefined || value === "") return NA;
  const n = Number(value);
  if (!Number.isFinite(n)) return NA;
  const abs = Math.abs(n);
  if (abs >= 1e6) return `${(n / 1e6).toFixed(1)}M`;
  if (abs >= 1e3) return `${(n / 1e3).toFixed(1)}k`;
  return abs >= 100 ? n.toFixed(0) : String(Number(n.toFixed(2)));
}
