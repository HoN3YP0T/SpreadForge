// Dashboard API base URLs. Defaults match dashboard-api's own defaults
// (127.0.0.1:8000) - override via .env.local for a non-default port, never
// pointed anywhere but localhost per the project's network-exposure
// constraint.
export const API_BASE_URL: string =
  (import.meta.env.VITE_DASHBOARD_API_URL as string | undefined) ?? "http://127.0.0.1:8000";

export const WS_URL: string =
  (import.meta.env.VITE_DASHBOARD_WS_URL as string | undefined) ?? "ws://127.0.0.1:8000/ws/events";
