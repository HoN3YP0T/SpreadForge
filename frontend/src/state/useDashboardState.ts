import { useCallback, useEffect, useReducer, useState } from "react";
import { getState } from "../api/client";
import { dashboardReducer, initialDashboardState } from "./reducer";
import { useEventStream } from "./useEventStream";

// The one place the frontend combines dashboard-api's two live-state halves:
// GET /api/state, fetched once (and again after any command that mutates
// account/allocation/threshold state, since those have no bus event of
// their own yet) for a full snapshot, and GET /ws/events for every update
// after. Never polls either endpoint on a timer.
export function useDashboardState() {
  const [state, dispatch] = useReducer(dashboardReducer, initialDashboardState);
  const [snapshotError, setSnapshotError] = useState<string | null>(null);

  const refreshSnapshot = useCallback(async () => {
    try {
      const snapshot = await getState();
      dispatch({ kind: "snapshot", snapshot });
      setSnapshotError(null);
    } catch (err) {
      setSnapshotError((err as Error).message);
    }
  }, []);

  useEffect(() => {
    void refreshSnapshot();
  }, [refreshSnapshot]);

  const connected = useEventStream(
    useCallback((event) => dispatch({ kind: "event", event }), []),
  );

  return { state, connected, snapshotError, refreshSnapshot };
}
