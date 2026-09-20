import { useState } from "react";
import { useCommand } from "../state/useCommand";
import type { AccountId, AccountMode, AccountSnapshot, RiskLimits } from "../types";
import { fmtNum, shortId } from "../format";
import { Panel } from "./Panel";

const DEFAULT_LIMITS: RiskLimits = {
  max_order_size: "1000",
  max_per_market_exposure: "5000",
  max_per_event_exposure: "15000",
  max_unhedged_notional: "10000",
  max_unhedged_seconds: 30,
  max_concurrent_arb_trades: 5,
  max_open_orders: 20,
  daily_loss_limit: "2000",
};

export function AccountPanel({
  accounts,
  liveModeUnlocked,
  onRefresh,
}: {
  accounts: AccountSnapshot[];
  liveModeUnlocked: boolean;
  onRefresh: () => void;
}) {
  return (
    <Panel title="Accounts" area="acct" action={<span className="dim">{accounts.length} accounts</span>}>
      <CreateAccountForm onRefresh={onRefresh} />
      <AllocationControls accounts={accounts} onRefresh={onRefresh} />
      {accounts.length === 0 ? (
        <div className="empty">No accounts yet</div>
      ) : (
        accounts
          .slice()
          .sort((a, b) => a.account.label.localeCompare(b.account.label))
          .map((acct) => (
            <AccountCard key={acct.account.id} acct={acct} liveModeUnlocked={liveModeUnlocked} onRefresh={onRefresh} />
          ))
      )}
    </Panel>
  );
}

function CreateAccountForm({ onRefresh }: { onRefresh: () => void }) {
  const [label, setLabel] = useState("");
  const [mode, setMode] = useState<AccountMode>("PAPER");
  const [capital, setCapital] = useState("10000");
  const create = useCommand(onRefresh);

  return (
    <form
      className="inline"
      onSubmit={(e) => {
        e.preventDefault();
        if (!label) return;
        create.run({ type: "AccountCreate", label, mode, capital_allocation: capital }).then((res) => {
          if (res?.accepted) setLabel("");
        });
      }}
    >
      <input placeholder="label" value={label} onChange={(e) => setLabel(e.target.value)} />
      <select value={mode} onChange={(e) => setMode(e.target.value as AccountMode)}>
        <option value="PAPER">PAPER</option>
        <option value="LIVE">LIVE</option>
      </select>
      <input placeholder="capital" value={capital} onChange={(e) => setCapital(e.target.value)} />
      <button type="submit" className="primary" disabled={create.pending || !label}>
        + New Account
      </button>
      {create.lastReason && <span className="badge badge-red">{create.lastReason}</span>}
    </form>
  );
}

function AllocationControls({
  accounts,
  onRefresh,
}: {
  accounts: AccountSnapshot[];
  onRefresh: () => void;
}) {
  const [totalCapital, setTotalCapital] = useState("100000");
  const [manual, setManual] = useState<Record<AccountId, string>>({});
  const auto = useCommand(onRefresh);
  const manualCmd = useCommand(onRefresh);

  return (
    <form className="inline" onSubmit={(e) => e.preventDefault()}>
      <span className="k">total capital</span>
      <input value={totalCapital} onChange={(e) => setTotalCapital(e.target.value)} style={{ width: 90 }} />
      <button
        disabled={auto.pending}
        onClick={() => auto.run({ type: "AllocateCapitalAutomatic", total_capital: totalCapital })}
      >
        Allocate Automatically
      </button>
      <button
        disabled={manualCmd.pending || accounts.length === 0}
        onClick={() => {
          const allocations: Record<AccountId, string> = {};
          for (const acct of accounts) {
            allocations[acct.account.id] = manual[acct.account.id] ?? acct.account.capital_allocation;
          }
          manualCmd.run({ type: "AllocateCapitalManual", total_capital: totalCapital, allocations });
        }}
      >
        Apply Manual Allocation
      </button>
      {(auto.lastReason || manualCmd.lastReason) && (
        <span className="badge badge-red">{auto.lastReason ?? manualCmd.lastReason}</span>
      )}
      {accounts.map((acct) => (
        <span key={acct.account.id} className="row" style={{ gap: 3 }}>
          <span className="dim" style={{ fontSize: 10 }}>
            {acct.account.label}
          </span>
          <input
            style={{ width: 70 }}
            placeholder={acct.account.capital_allocation}
            value={manual[acct.account.id] ?? ""}
            onChange={(e) => setManual({ ...manual, [acct.account.id]: e.target.value })}
          />
        </span>
      ))}
    </form>
  );
}

function AccountCard({
  acct,
  liveModeUnlocked,
  onRefresh,
}: {
  acct: AccountSnapshot;
  liveModeUnlocked: boolean;
  onRefresh: () => void;
}) {
  const [showLimits, setShowLimits] = useState(false);
  const [limits, setLimits] = useState<RiskLimits>(DEFAULT_LIMITS);
  const [showCredentials, setShowCredentials] = useState(false);
  const [apiKey, setApiKey] = useState("");
  const [apiSecret, setApiSecret] = useState("");
  const [apiPassphrase, setApiPassphrase] = useState("");
  const toggle = useCommand(onRefresh);
  const modeCmd = useCommand(onRefresh);
  const limitsCmd = useCommand(onRefresh);
  const resetCmd = useCommand(onRefresh);
  const credsCmd = useCommand(onRefresh);

  const a = acct.account;

  return (
    <div className="account-card">
      <div className="account-card-header">
        <span className="row">
          <strong>{a.label}</strong>
          <span className="dim mono">{shortId(a.id)}</span>
          <span className={`badge ${a.mode === "LIVE" ? "badge-amber" : "badge-gray"}`}>{a.mode}</span>
          <span className={`badge ${a.enabled ? "badge-green" : "badge-gray"}`}>
            {a.enabled ? "ENABLED" : "DISABLED"}
          </span>
          {acct.kill_switch_global_tripped && <span className="badge badge-red">KILL SWITCH</span>}
          {acct.credentials_masked && (
            <span className="badge badge-gray" title="API key configured">
              KEY {acct.credentials_masked.api_key_masked}
            </span>
          )}
        </span>
        <span className="row">
          <button
            disabled={toggle.pending}
            onClick={() => toggle.run({ type: a.enabled ? "AccountDisable" : "AccountEnable", account_id: a.id })}
          >
            {a.enabled ? "Disable" : "Enable"}
          </button>
          <button
            disabled={modeCmd.pending || (a.mode === "PAPER" && !liveModeUnlocked)}
            title={a.mode === "PAPER" && !liveModeUnlocked ? "bridge not started with --confirm-live" : undefined}
            onClick={() =>
              modeCmd.run({ type: "AccountSetMode", account_id: a.id, mode: a.mode === "PAPER" ? "LIVE" : "PAPER" })
            }
          >
            → {a.mode === "PAPER" ? "LIVE" : "PAPER"}
          </button>
          <button
            className="danger"
            disabled={resetCmd.pending}
            onClick={() => resetCmd.run({ type: "AccountKillSwitchReset", account_id: a.id, reason: "operator reset via dashboard" })}
          >
            Reset Kill Switch
          </button>
          <button onClick={() => setShowLimits((s) => !s)}>{showLimits ? "Hide Limits" : "Set Limits"}</button>
          <button onClick={() => setShowCredentials((s) => !s)}>
            {showCredentials ? "Hide Credentials" : acct.credentials_masked ? "Update Credentials" : "Set Credentials"}
          </button>
        </span>
      </div>

      <div className="field-grid">
        <span className="k">Cash</span>
        <span>{fmtNum(acct.cash_balance)}</span>
        <span className="k">Equity</span>
        <span>{fmtNum(acct.equity)}</span>
        <span className="k">Capital Alloc.</span>
        <span>{fmtNum(a.capital_allocation)}</span>
        <span className="k">Daily P&amp;L</span>
        <span className={Number(acct.daily_net_pnl) >= 0 ? "pos" : "neg"}>{fmtNum(acct.daily_net_pnl)}</span>
        <span className="k">Concurrent Trades</span>
        <span>{acct.concurrent_trades}</span>
        <span className="k">Open Orders</span>
        <span>{acct.open_orders}</span>
        <span className="k">Unhedged Notional</span>
        <span>{fmtNum(acct.total_unhedged_notional)}</span>
        <span className="k">Positions</span>
        <span>{Object.keys(acct.positions).length}</span>
      </div>

      {(toggle.lastReason || modeCmd.lastReason || resetCmd.lastReason) && (
        <span className="badge badge-red">{toggle.lastReason ?? modeCmd.lastReason ?? resetCmd.lastReason}</span>
      )}

      {showLimits && (
        <form
          className="stack"
          style={{ marginTop: 8 }}
          onSubmit={(e) => {
            e.preventDefault();
            limitsCmd.run({ type: "AccountSetLimits", account_id: a.id, limits });
          }}
        >
          <div className="field-grid">
            {(Object.keys(DEFAULT_LIMITS) as Array<keyof RiskLimits>).map((key) => (
              <LimitField
                key={key}
                label={key}
                value={String(limits[key])}
                onChange={(v) => setLimits({ ...limits, [key]: typeof limits[key] === "number" ? Number(v) : v })}
              />
            ))}
          </div>
          <div className="row">
            <button type="submit" className="primary" disabled={limitsCmd.pending}>
              Apply Limits
            </button>
            {limitsCmd.lastReason && <span className="badge badge-red">{limitsCmd.lastReason}</span>}
          </div>
        </form>
      )}

      {showCredentials && (
        <form
          className="stack"
          style={{ marginTop: 8 }}
          onSubmit={(e) => {
            e.preventDefault();
            if (!apiKey || !apiSecret || !apiPassphrase) return;
            credsCmd
              .run({
                type: "AccountSetCredentials",
                account_id: a.id,
                api_key: apiKey,
                api_secret: apiSecret,
                api_passphrase: apiPassphrase,
              })
              .then((res) => {
                if (res?.accepted) {
                  setApiKey("");
                  setApiSecret("");
                  setApiPassphrase("");
                  setShowCredentials(false);
                }
              });
          }}
        >
          <div className="field-grid">
            <span className="k">API Key</span>
            <input type="password" autoComplete="off" value={apiKey} onChange={(e) => setApiKey(e.target.value)} />
            <span className="k">API Secret</span>
            <input
              type="password"
              autoComplete="off"
              value={apiSecret}
              onChange={(e) => setApiSecret(e.target.value)}
            />
            <span className="k">API Passphrase</span>
            <input
              type="password"
              autoComplete="off"
              value={apiPassphrase}
              onChange={(e) => setApiPassphrase(e.target.value)}
            />
          </div>
          <div className="row">
            <button
              type="submit"
              className="primary"
              disabled={credsCmd.pending || !apiKey || !apiSecret || !apiPassphrase}
            >
              Save Credentials
            </button>
            <span className="dim" style={{ fontSize: 11 }}>
              Encrypted at rest; never shown again after saving.
            </span>
            {credsCmd.lastReason && <span className="badge badge-red">{credsCmd.lastReason}</span>}
          </div>
        </form>
      )}
    </div>
  );
}

function LimitField({ label, value, onChange }: { label: string; value: string; onChange: (v: string) => void }) {
  return (
    <>
      <span className="k">{label}</span>
      <input value={value} onChange={(e) => onChange(e.target.value)} />
    </>
  );
}
