import { useCallback, useMemo, useState } from "react";
import { useDashboardState } from "./state/useDashboardState";
import { useAlerts } from "./state/useAlerts";
import { StatusBar } from "./components/StatusBar";
import { AlertsBar } from "./components/AlertsBar";
import { CorePerformancePanel } from "./components/CorePerformancePanel";
import { OpportunityScannerPanel } from "./components/OpportunityScannerPanel";
import { LiveExecutionPanel } from "./components/LiveExecutionPanel";
import { OrderBookPanel } from "./components/OrderBookPanel";
import { AccountPanel } from "./components/AccountPanel";

export default function App() {
  const { state, connected, snapshotError, refreshSnapshot } = useDashboardState();
  const alerts = useAlerts(state);
  const [analyticsRefreshKey, setAnalyticsRefreshKey] = useState(0);

  // Bumped whenever an accepted command changes state (see handleRefresh) -
  // re-fetches historical analytics in response to a real action rather
  // than on a timer.
  const bumpAnalytics = useCallback(() => setAnalyticsRefreshKey((k) => k + 1), []);

  const accounts = useMemo(() => Object.values(state.accounts), [state.accounts]);
  const globalKillSwitchTripped = useMemo(
    () => accounts.some((a) => a.kill_switch_global_tripped),
    [accounts],
  );

  const handleRefresh = useCallback(() => {
    void refreshSnapshot();
    bumpAnalytics();
  }, [refreshSnapshot, bumpAnalytics]);

  return (
    <div className="app">
      <StatusBar
        connected={connected}
        snapshot={state.snapshot}
        globalKillSwitchTripped={globalKillSwitchTripped}
        onRefresh={handleRefresh}
      />
      {snapshotError && <div className="error-banner">/api/state: {snapshotError}</div>}
      <AlertsBar alerts={alerts} />

      <div className="panel-grid">
        <CorePerformancePanel thresholds={state.snapshot?.strategy_thresholds} refreshKey={analyticsRefreshKey} />
        <OpportunityScannerPanel opportunities={state.opportunities} />
        <LiveExecutionPanel executions={state.executions} />
        <OrderBookPanel books={state.books} />
        <AccountPanel
          accounts={accounts}
          liveModeUnlocked={state.snapshot?.live_mode_unlocked ?? false}
          onRefresh={handleRefresh}
        />
      </div>
    </div>
  );
}
