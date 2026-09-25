import { useCallback, useEffect, useReducer, useRef, useState } from "react";
import { getBooks, getRelationships, getState } from "../api/client";
import type { StreamFrame } from "../types";
import { dashboardReducer, framesChangeAccountState, initialDashboardState } from "./reducer";
import { useEventStream } from "./useEventStream";

// Coalesces bursts of trade events into one snapshot re-fetch.
const ACCOUNT_REFRESH_DEBOUNCE_MS = 400;

// The one place the frontend combines dashboard-api's live-state halves:
// GET /api/state (fetched on load, on every stream (re)connect, after a
// stream-lag notice, after trade/kill-switch events, and after accepted
// commands) and GET /ws/events for everything in between. Account numbers
// always come from the bridge's snapshot - never recomputed client-side.
// Never polls on a timer.
export function useDashboardState() {
  const [state, dispatch] = useReducer(dashboardReducer, initialDashboardState);
  const [snapshotError, setSnapshotError] = useState<string | null>(null);
  const [snapshotLoading, setSnapshotLoading] = useState(false);
  const refreshTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const inFlight = useRef<Promise<void> | null>(null);

  const refreshSnapshot = useCallback(async () => {
    if (inFlight.current) return inFlight.current;
    setSnapshotLoading(true);
    const run = (async () => {
      try {
        const snapshot = await getState();
        dispatch({ kind: "snapshot", snapshot, receivedAt: Date.now() });
        setSnapshotError(null);
      } catch (err) {
        setSnapshotError((err as Error).message);
      } finally {
        setSnapshotLoading(false);
        inFlight.current = null;
      }
    })();
    inFlight.current = run;
    return run;
  }, []);

  const scheduleRefresh = useCallback(() => {
    if (refreshTimer.current) return;
    refreshTimer.current = setTimeout(() => {
      refreshTimer.current = null;
      void refreshSnapshot();
    }, ACCOUNT_REFRESH_DEBOUNCE_MS);
  }, [refreshSnapshot]);

  const loadReference = useCallback(async () => {
    try {
      dispatch({ kind: "relationships", catalog: await getRelationships() });
    } catch {
      // Labels are a convenience; token ids still display without them.
    }
    try {
      dispatch({ kind: "books", books: await getBooks() });
    } catch {
      // Live BookUpdate events still populate the book panel.
    }
  }, []);

  useEffect(() => {
    void refreshSnapshot();
    return () => {
      if (refreshTimer.current) clearTimeout(refreshTimer.current);
    };
  }, [refreshSnapshot]);

  const onFrames = useCallback(
    (frames: StreamFrame[], receivedAt: number) => {
      dispatch({ kind: "frames", frames, receivedAt });
      if (framesChangeAccountState(frames)) scheduleRefresh();
    },
    [scheduleRefresh],
  );

  const onOpen = useCallback(() => {
    // Anything that happened while disconnected was missed: re-sync.
    void refreshSnapshot();
    void loadReference();
  }, [refreshSnapshot, loadReference]);

  const connection = useEventStream(onFrames, onOpen);

  return { state, connection, snapshotError, snapshotLoading, refreshSnapshot };
}
