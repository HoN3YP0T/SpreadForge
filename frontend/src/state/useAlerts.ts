import { useMemo } from "react";
import { computeAlerts, type Alert } from "./alerts";
import type { DashboardState } from "./reducer";
import type { StreamConnection } from "./useEventStream";

// `nowMs` comes from the app's shared 1s UI clock, so the time-based
// conditions (stream silence, stale files) stay current between events -
// a local clock tick, never a network poll.
export function useAlerts(state: DashboardState, conn: StreamConnection, nowMs: number): Alert[] {
  return useMemo(() => computeAlerts(state, conn, nowMs), [state, conn, nowMs]);
}
