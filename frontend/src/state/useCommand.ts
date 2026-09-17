import { useCallback, useState } from "react";
import { postCommand } from "../api/client";
import type { DashboardCommand } from "../types";

export interface CommandStatus {
  pending: boolean;
  lastReason: string | null;
}

// Every button in the dashboard that mutates state runs through this - it
// forwards the command to dashboard-api verbatim and surfaces the bridge's
// accepted/reason exactly as returned, never assuming success. `onApplied`
// runs only when accepted, typically to trigger a snapshot refresh since
// most mutation commands have no corresponding bus event yet.
export function useCommand(onApplied?: () => void) {
  const [status, setStatus] = useState<CommandStatus>({ pending: false, lastReason: null });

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
