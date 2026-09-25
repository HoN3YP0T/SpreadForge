import { useCallback, useEffect, useState } from "react";
import { postCommand } from "../api/client";
import type { DashboardCommand } from "../types";

export interface CommandStatus {
  pending: boolean;
  lastReason: string | null;
}

// A rejection reason stays visible this long, then clears - it describes
// the moment the command was sent, and state may have changed since.
const REASON_TTL_MS = 15_000;

// Every button in the dashboard that mutates state runs through this - it
// forwards the command to dashboard-api verbatim and surfaces the bridge's
// accepted/reason exactly as returned, never assuming success. `onApplied`
// runs only when accepted, typically to trigger a snapshot refresh since
// most mutation commands have no corresponding bus event yet.

export function useCommand(onApplied?: () => void) {
  const [status, setStatus] = useState<CommandStatus>({ pending: false, lastReason: null });

  useEffect(() => {
    if (!status.lastReason) return;
    const t = setTimeout(() => setStatus((s) => ({ ...s, lastReason: null })), REASON_TTL_MS);
    return () => clearTimeout(t);
  }, [status.lastReason]);

  const run = useCallback(
    async (command: DashboardCommand) => {
      setStatus({ pending: true, lastReason: null });
      try {
        const result = await postCommand(command);
        setStatus({ pending: false, lastReason: result.accepted ? null : result.reason });
        if (result.accepted) {
          onApplied?.();
        }
        return result;
      } catch (err) {
        setStatus({ pending: false, lastReason: (err as Error).message });
        return null;
      }
    },
    [onApplied],
  );

  return { run, ...status };
}
