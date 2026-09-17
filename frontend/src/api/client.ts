// The only place the frontend talks to dashboard-api. Every state-changing
// action goes through postCommand -> dashboard-api's POST /api/command ->
// dashboard-bridge's POST /command (the one validated/atomic/audited path).
// Nothing here ever fabricates an "accepted" result or bypasses that call.

import { API_BASE_URL } from "./config";
import type {
  AnalyticsSummary,
  CommandResponse,
  DailyPnl,
  DashboardCommand,
  HealthResponse,
  RecentTrade,
  StateSnapshot,
} from "../types";

export class ApiError extends Error {}

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  let resp: Response;
  try {
    resp = await fetch(`${API_BASE_URL}${path}`, {
      headers: { "Content-Type": "application/json" },
      ...init,
    });
  } catch (err) {
    throw new ApiError(`network error calling ${path}: ${(err as Error).message}`);
  }
  if (!resp.ok) {
    const body = await resp.text().catch(() => "");
    throw new ApiError(`${path} returned ${resp.status}: ${body}`);
  }
  return (await resp.json()) as T;
}

export function getHealth(): Promise<HealthResponse> {
  return request<HealthResponse>("/health");
}

export function getState(): Promise<StateSnapshot> {
  return request<StateSnapshot>("/api/state");
}

export function getAnalyticsSummary(): Promise<AnalyticsSummary> {
  return request<AnalyticsSummary>("/api/analytics/summary");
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
