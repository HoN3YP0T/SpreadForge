import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useDashboardState } from "./state/useDashboardState";
import { useAlerts } from "./state/useAlerts";
import { useNow } from "./state/useNow";
import { buildTokenLabels } from "./state/labels";
import { StatusBar } from "./components/StatusBar";
import { SystemStrip } from "./components/SystemStrip";
import { AlertsBar } from "./components/AlertsBar";
import { CorePerformancePanel } from "./components/CorePerformancePanel";
import { OpportunityScannerPanel } from "./components/OpportunityScannerPanel";
import { LiveExecutionPanel } from "./components/LiveExecutionPanel";
import { OrderBookPanel } from "./components/OrderBookPanel";
import { AccountPanel } from "./components/AccountPanel";

export default function App() {
  const { state, connection, snapshotError, refreshSnapshot } = useDashboardState();
  const nowMs = useNow();
  const alerts = useAlerts(state, connection, nowMs);
  const [historyKey, setHistoryKey] = useState(0);

  // Re-fetch persisted history/analytics when a trade reaches a terminal
  // state or a command is applied - event-driven, never on a timer.
  const lastTerminal = useRef<string | null>(null);
  useEffect(() => {
    const latest = state.executions.find((e) => e.type === "StateTransition");
    const key = latest ? `${latest.trade_id}:${latest.to}` : null;
    if (key && key !== lastTerminal.current) {
      lastTerminal.current = key;
      // Give the bridge's async writer a moment to commit the row.
      const t = setTimeout(() => setHistoryKey((k) => k + 1), 750);
      return () => clearTimeout(t);
    }
  }, [state.executions]);

  const handleRefresh = useCallback(() => {
    void refreshSnapshot();
    setHistoryKey((k) => k + 1);
  }, [refreshSnapshot]);

  const accounts = useMemo(
    () => (state.snapshot ? state.snapshot.accounts.map((a) => state.accounts[a.account.id] ?? a) : []),
    [state.snapshot, state.accounts],
  );
  const labels = useMemo(() => buildTokenLabels(state.relationships), [state.relationships]);
  const system = state.system;
  const feedHealthy = system?.orchestrator.configured && system.feed ? system.feed.healthy : null;

  return (
    <div className="app">
      <StatusBar connection={connection} system={system} nowMs={nowMs} onRefresh={handleRefresh} />
      {snapshotError && (
        <div className="error-banner">
          Cannot load state from the bridge: {snapshotError}
          {state.snapshot ? " - showing the last snapshot received." : ""}
        </div>
      )}
      <SystemStrip system={system} receivedAt={state.systemReceivedAt} nowMs={nowMs} />
      <AlertsBar alerts={alerts} />

      <div className="panel-grid">
        <CorePerformancePanel
          thresholds={state.snapshot?.strategy_thresholds}
          enforced={state.snapshot?.enforced_thresholds ?? []}
          persistenceEnabled={system?.persistence.enabled}
          refreshKey={historyKey}
        />
        <OpportunityScannerPanel opportunities={state.opportunities} catalog={state.relationships} accounts={state.accounts} />
        <LiveExecutionPanel executions={state.executions} accounts={state.accounts} labels={labels} historyKey={historyKey} />
        <OrderBookPanel books={state.books} labels={labels} feedHealthy={feedHealthy} nowMs={nowMs} />
        <AccountPanel
          accounts={accounts}
          liveModeUnlocked={system?.live_mode_unlocked ?? false}
          credentialStorageAvailable={system?.credential_storage_available ?? false}
          labels={labels}
          onRefresh={handleRefresh}
        />
      </div>
    </div>
  );
}
