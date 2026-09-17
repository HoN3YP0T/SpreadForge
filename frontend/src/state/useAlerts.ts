import { useEffect, useMemo, useState } from "react";
import { computeAlerts, type Alert } from "./alerts";
import type { DashboardState } from "./reducer";

// Recomputes every second so the one time-based condition (book feed
// staleness) stays current between bus events - a local UI clock tick, not
// a network poll.
export function useAlerts(state: DashboardState): Alert[] {
  const [tick, setTick] = useState(() => Date.now());

  useEffect(() => {
    const id = setInterval(() => setTick(Date.now()), 1000);
    return () => clearInterval(id);
  }, []);

  return useMemo(() => computeAlerts(state, tick), [state, tick]);
}
