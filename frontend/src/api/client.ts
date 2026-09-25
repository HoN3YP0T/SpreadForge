// The only place the frontend talks to dashboard-api. Every state-changing
// action goes through postCommand -> dashboard-api's POST /api/command ->
// dashboard-bridge's POST /command (the one validated/atomic/audited path).
// Nothing here ever fabricates an "accepted" result or bypasses that call.

import { API_BASE_URL } from "./config";
import type {
  AnalyticsSummary,
  BookTop,
  CommandResponse,
  DailyPnl,
  DashboardCommand,
  HealthResponse,
  RecentTrade,
  RelationshipCatalog,
  StateSnapshot,
  SystemStatus,
} from "../types";

export class ApiError extends Error {
  readonly status: number | null;

  constructor(message: string, status: number | null) {
    super(message);
    this.status = status;
  }
}

const REQUEST_TIMEOUT_MS = 15_000;

// FastAPI errors carry {"detail": "..."} (or a validation list); surface the
// human-readable part instead of a raw JSON blob.
function describeError(body: string): string {
  try {
    const parsed = JSON.parse(body) as { detail?: unknown };
    if (typeof parsed.detail === "string") return parsed.detail;
    if (Array.isArray(parsed.detail)) {
      return parsed.detail
        .map((d: { loc?: unknown[]; msg?: string }) => `${(d.loc ?? []).slice(1).join(".")}: ${d.msg ?? ""}`)
        .join("; ");
    }
  } catch {
    // not JSON
  }
  return body.slice(0, 300);
}

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS);
  let resp: Response;
  try {
    resp = await fetch(`${API_BASE_URL}${path}`, {
      headers: { "Content-Type": "application/json" },
      signal: controller.signal,
      ...init,
    });
  } catch (err) {
    const aborted = (err as Error).name === "AbortError";
    throw new ApiError(
      aborted ? `${path} timed out after ${REQUEST_TIMEOUT_MS / 1000}s` : `dashboard-api unreachable (${path})`,
      null,
    );
  } finally {
    clearTimeout(timer);
  }
  if (!resp.ok) {
    const body = await resp.text().catch(() => "");
    throw new ApiError(`${resp.status}: ${describeError(body) || resp.statusText}`, resp.status);
  }
  return (await resp.json()) as T;
}

export function getHealth(): Promise<HealthResponse> {
  return request<HealthResponse>("/health");
}

export function getState(): Promise<StateSnapshot> {
  return request<StateSnapshot>("/api/state");
}

export function getStatus(): Promise<SystemStatus> {
  return request<SystemStatus>("/api/status");
}

export function getBooks(): Promise<BookTop[]> {
  return request<BookTop[]>("/api/books");
}

// 404 when the bridge runs without an orchestrator - resolved as null.
export async function getRelationships(): Promise<RelationshipCatalog | null> {
  try {
    return await request<RelationshipCatalog>("/api/relationships");
  } catch (err) {
    if (err instanceof ApiError && err.status === 404) return null;
    throw err;
  }
}

export function getAnalyticsSummary(days = 30): Promise<AnalyticsSummary> {
  return request<AnalyticsSummary>(`/api/analytics/summary?days=${days}`);
}

export function getDailyPnl(days = 30): Promise<DailyPnl[]> {
  return request<DailyPnl[]>(`/api/analytics/daily-pnl?days=${days}`);
}

export function getRecentTrades(limit = 50): Promise<RecentTrade[]> {
  return request<RecentTrade[]>(`/api/analytics/trades?limit=${limit}`);
}

// actor identifies who/what issued the command for the bridge's audit log -
// a real deployment would source this from an auth session; for now it's a
// fixed operator label the UI sends on every command.
export const ACTOR = "dashboard-ui";

export function postCommand(command: DashboardCommand): Promise<CommandResponse> {
  return request<CommandResponse>("/api/command", {
    method: "POST",
    body: JSON.stringify({ actor: ACTOR, command }),
  });
}
