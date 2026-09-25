import { useEffect, useState } from "react";

// One shared UI clock (ages, staleness, the status-bar clock) - a local
// tick that never touches the network.
export function useNow(intervalMs = 1000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(id);
  }, [intervalMs]);
  return now;
}
