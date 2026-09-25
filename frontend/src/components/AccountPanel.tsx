import { useState } from "react";
import { useCommand } from "../state/useCommand";
import { tokenLabel, type TokenLabels } from "../state/labels";
import type { AccountId, AccountMode, AccountSnapshot, RiskLimits } from "../types";
import { fmtDateTime, fmtDec, fmtNum, fmtSigned, shortId } from "../format";
import { Panel } from "./Panel";

const DECIMAL = /^\d+(\.\d{1,6})?$/;
const INTEGER = /^\d+$/;

const LIMIT_FIELDS: Array<{ key: keyof RiskLimits; kind: "decimal" | "int" }> = [
  { key: "max_order_size", kind: "decimal" },
  { key: "max_per_market_exposure", kind: "decimal" },
  { key: "max_per_event_exposure", kind: "decimal" },
  { key: "max_unhedged_notional", kind: "decimal" },
  { key: "max_unhedged_seconds", kind: "int" },
  { key: "max_concurrent_arb_trades", kind: "int" },
  { key: "max_open_orders", kind: "int" },
  { key: "daily_loss_limit", kind: "decimal" },
];

export function AccountPanel({
  accounts,
  liveModeUnlocked,
  credentialStorageAvailable,
  labels,
  onRefresh,
}: {
  accounts: AccountSnapshot[];
  liveModeUnlocked: boolean;
  credentialStorageAvailable: boolean;
  labels: TokenLabels;
  onRefresh: () => void;
}) {
  return (
    <Panel title="Accounts" area="acct" action={<span className="dim">{accounts.length} accounts</span>}>
      <CreateAccountForm liveModeUnlocked={liveModeUnlocked} onRefresh={onRefresh} />
      <AllocationControls accounts={accounts} onRefresh={onRefresh} />
      {accounts.length === 0 ? (
        <div className="empty">No accounts yet - trades are only routed to an enabled PAPER account.</div>
      ) : (
        accounts.map((acct) => (
          <AccountCard
            key={acct.account.id}
            acct={acct}
            liveModeUnlocked={liveModeUnlocked}
            credentialStorageAvailable={credentialStorageAvailable}
            labels={labels}
            onRefresh={onRefresh}
          />
        ))
      )}
    </Panel>
  );
}

function CreateAccountForm({ liveModeUnlocked, onRefresh }: { liveModeUnlocked: boolean; onRefresh: () => void }) {
  const [label, setLabel] = useState("");
  const [mode, setMode] = useState<AccountMode>("PAPER");
  const [capital, setCapital] = useState("10000");
  const create = useCommand(onRefresh);
  const capitalOk = DECIMAL.test(capital.trim());
  const labelOk = label.trim().length > 0 && label.trim().length <= 64;

  return (
    <form
      className="inline"
      onSubmit={(e) => {
        e.preventDefault();
        if (!labelOk || !capitalOk) return;
        void create
          .run({ type: "AccountCreate", label: label.trim(), mode, capital_allocation: capital.trim() })
          .then((res) => {
            if (res?.accepted) setLabel("");
          });
      }}
    >
      <input placeholder="label" value={label} maxLength={64} onChange={(e) => setLabel(e.target.value)} />
      <select value={mode} onChange={(e) => setMode(e.target.value as AccountMode)}>
        <option value="PAPER">PAPER</option>
        <option value="LIVE" disabled={!liveModeUnlocked}>
          LIVE{liveModeUnlocked ? "" : " (locked)"}
        </option>
      </select>
      <input
        placeholder="capital (USDC)"
        className={capitalOk ? undefined : "invalid"}
        value={capital}
        onChange={(e) => setCapital(e.target.value)}
        title="Starting paper capital (USDC)"
      />
      <button type="submit" className="primary" disabled={create.pending || !labelOk || !capitalOk}>
        + New Account
      </button>
      {create.lastReason && <span className="badge badge-red">{create.lastReason}</span>}
    </form>
  );
}

function AllocationControls({ accounts, onRefresh }: { accounts: AccountSnapshot[]; onRefresh: () => void }) {
  const [totalCapital, setTotalCapital] = useState("100000");
  const [manual, setManual] = useState<Record<AccountId, string>>({});
  const auto = useCommand(onRefresh);
  const manualCmd = useCommand(onRefresh);
  const totalOk = DECIMAL.test(totalCapital.trim());
  const manualOk = Object.values(manual).every((v) => v.trim() === "" || DECIMAL.test(v.trim()));

  return (
    <form className="inline" onSubmit={(e) => e.preventDefault()}>
      <span className="k">total capital</span>
      <input
        className={totalOk ? undefined : "invalid"}
        value={totalCapital}
        onChange={(e) => setTotalCapital(e.target.value)}
        style={{ width: 90 }}
      />
      <button
        disabled={auto.pending || !totalOk || accounts.length === 0}
        title="Split the total across enabled accounts by remaining risk headroom"
        onClick={() => auto.run({ type: "AllocateCapitalAutomatic", total_capital: totalCapital.trim() })}
      >
        Allocate Automatically
      </button>
      <button
        disabled={manualCmd.pending || accounts.length === 0 || !totalOk || !manualOk}
        onClick={() => {
          const allocations: Record<AccountId, string> = {};
          for (const acct of accounts) {
            const v = manual[acct.account.id]?.trim();
            allocations[acct.account.id] = v ? v : acct.account.capital_allocation;
          }
          void manualCmd
            .run({ type: "AllocateCapitalManual", total_capital: totalCapital.trim(), allocations })
            .then((res) => res?.accepted && setManual({}));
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
            placeholder={fmtDec(acct.account.capital_allocation)}
            value={manual[acct.account.id] ?? ""}
            onChange={(e) => setManual({ ...manual, [acct.account.id]: e.target.value })}
          />
        </span>
      ))}
      <span className="dim" style={{ fontSize: 10 }}>
        Re-allocating moves paper cash by the difference; it can't take back capital already in positions.
      </span>
    </form>
  );
}

function AccountCard({
  acct,
  liveModeUnlocked,
  credentialStorageAvailable,
  labels,
  onRefresh,
}: {
  acct: AccountSnapshot;
  liveModeUnlocked: boolean;
  credentialStorageAvailable: boolean;
  labels: TokenLabels;
  onRefresh: () => void;
}) {
  const [limits, setLimits] = useState<Record<string, string> | null>(null);
  const [showPositions, setShowPositions] = useState(false);
  const [showCredentials, setShowCredentials] = useState(false);
  const [apiKey, setApiKey] = useState("");
  const [apiSecret, setApiSecret] = useState("");
  const [apiPassphrase, setApiPassphrase] = useState("");
  const [resetReason, setResetReason] = useState("");
  const toggle = useCommand(onRefresh);
  const modeCmd = useCommand(onRefresh);
  const limitsCmd = useCommand(onRefresh);
  const resetCmd = useCommand(onRefresh);
  const credsCmd = useCommand(onRefresh);

  const a = acct.account;
  const ledger = acct.balance_source === "PAPER_LEDGER";
  const positions = Object.entries(acct.positions);
  const pnlVsCapital = ledger ? Number(acct.equity) - Number(a.capital_allocation) : null;
  const invalidLimits = limits
    ? LIMIT_FIELDS.filter((f) => !(f.kind === "int" ? INTEGER : DECIMAL).test((limits[f.key] ?? "").trim())).map((f) => f.key)
    : [];
  const lastReason = toggle.lastReason ?? modeCmd.lastReason ?? resetCmd.lastReason;

  const openLimits = () =>
    setLimits(limits ? null : Object.fromEntries(Object.entries(acct.risk_limits).map(([k, v]) => [k, String(v)])));

  return (
    <div className={`account-card ${acct.kill_switch_global_tripped ? "card-bad" : ""}`}>
      <div className="account-card-header">
        <span className="row">
          <strong>{a.label}</strong>
          <span className="dim mono" title={a.id}>
            {shortId(a.id)}
          </span>
          <span className={`badge ${a.mode === "LIVE" ? "badge-amber" : "badge-gray"}`}>{a.mode}</span>
          <span className={`badge ${a.enabled ? "badge-green" : "badge-gray"}`}>{a.enabled ? "ENABLED" : "DISABLED"}</span>
          {acct.kill_switch_global_tripped && <span className="badge badge-red">KILL SWITCH</span>}
          {acct.credentials_masked && (
            <span className="badge badge-gray" title="API key configured (encrypted at rest)">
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
            onClick={() => {
              const target: AccountMode = a.mode === "PAPER" ? "LIVE" : "PAPER";
              if (
                target === "LIVE" &&
                !window.confirm(`Switch ${a.label} to LIVE? No real order gateway exists yet, but this changes the account's mode.`)
              ) {
                return;
              }
              void modeCmd.run({ type: "AccountSetMode", account_id: a.id, mode: target });
            }}
          >
            → {a.mode === "PAPER" ? "LIVE" : "PAPER"}
          </button>
          <button onClick={openLimits}>{limits ? "Hide Limits" : "Limits"}</button>
          <button onClick={() => setShowCredentials((s) => !s)}>
            {showCredentials ? "Hide Credentials" : acct.credentials_masked ? "Update Credentials" : "Set Credentials"}
          </button>
        </span>
      </div>

      {acct.kill_switch_global_tripped && (
        <div className="kill-info">
          <div>
            <b>Tripped</b> {fmtDateTime(acct.kill_switch?.tripped_at)}: {acct.kill_switch?.trigger ?? "unknown trigger"}
          </div>
          <form
            className="row"
            onSubmit={(e) => {
              e.preventDefault();
              if (!resetReason.trim()) return;
              void resetCmd
                .run({ type: "AccountKillSwitchReset", account_id: a.id, reason: resetReason.trim() })
                .then((res) => res?.accepted && setResetReason(""));
            }}
          >
            <input placeholder="reset reason (required)" value={resetReason} onChange={(e) => setResetReason(e.target.value)} />
            <button type="submit" className="danger" disabled={resetCmd.pending || !resetReason.trim()}>
              Reset Kill Switch
            </button>
          </form>
        </div>
      )}

      {ledger ? (
        <div className="field-grid">
          <span className="k" title="Capital allocated minus spent, plus proceeds, net of fees">
            Cash
          </span>
          <span>{fmtNum(acct.cash_balance)}</span>
          <span className="k" title="Locked settlement value of completed sets; residual exposure booked at 0">
            Position value (booked)
          </span>
          <span>{fmtNum(acct.position_value)}</span>
          <span className="k">Equity</span>
          <span>{fmtNum(acct.equity)}</span>
          <span className="k">Capital allocated</span>
          <span>{fmtNum(a.capital_allocation)}</span>
          <span className="k" title="Equity minus capital allocated - always equals total realized P&L">
            P&amp;L vs capital
          </span>
          <span className={pnlVsCapital !== null && pnlVsCapital < 0 ? "neg" : "pos"}>{fmtSigned(pnlVsCapital, 4)}</span>
          <span className="k">Realized today / total</span>
          <span>
            <span className={Number(acct.realized_pnl_today) < 0 ? "neg" : "pos"}>{fmtSigned(acct.realized_pnl_today, 4)}</span>
            {" / "}
            <span className={Number(acct.realized_pnl_total) < 0 ? "neg" : "pos"}>{fmtSigned(acct.realized_pnl_total, 4)}</span>
          </span>
          <span className="k">Fees paid</span>
          <span>{fmtNum(acct.fees_paid, 4)}</span>
          <span className="k" title="The risk module's own daily P&L - what the daily loss limit checks">
            Risk daily P&amp;L / limit
          </span>
          <span>
            <span className={Number(acct.daily_net_pnl) < 0 ? "neg" : "pos"}>{fmtSigned(acct.daily_net_pnl, 4)}</span>
            <span className="dim"> / -{fmtNum(acct.risk_limits.daily_loss_limit)}</span>
          </span>
          <span className="k">Open trades / orders</span>
          <span>
            {acct.concurrent_trades} / {acct.open_orders}
          </span>
          <span className="k">Positions</span>
          <span>
            {positions.length === 0 ? (
              "none"
            ) : (
              <button onClick={() => setShowPositions((s) => !s)}>
                {positions.length} {showPositions ? "▲" : "▼"}
              </button>
            )}
          </span>
        </div>
      ) : (
        <div className="note">
          No balance source: LIVE accounts have no exchange balance sync yet, so no cash, equity or position figures are
          shown for this account. Capital allocated: {fmtNum(a.capital_allocation)}.
        </div>
      )}

      {showPositions && positions.length > 0 && (
        <table className="inner">
          <tbody>
            {positions
              .sort(([x], [y]) => tokenLabel(labels, x).localeCompare(tokenLabel(labels, y)))
              .map(([token, size]) => (
                <tr key={token}>
                  <td title={token}>{tokenLabel(labels, token)}</td>
                  <td className={Number(size) < 0 ? "neg" : undefined}>{fmtDec(size)} sh</td>
                </tr>
              ))}
          </tbody>
        </table>
      )}

      {lastReason && <span className="badge badge-red">{lastReason}</span>}

      {limits && (
        <form
          className="stack"
          style={{ marginTop: 8 }}
          onSubmit={(e) => {
            e.preventDefault();
            if (invalidLimits.length) return;
            const next = Object.fromEntries(
              LIMIT_FIELDS.map((f) => [f.key, f.kind === "int" ? Number(limits[f.key]) : limits[f.key].trim()]),
            ) as unknown as RiskLimits;
            void limitsCmd.run({ type: "AccountSetLimits", account_id: a.id, limits: next }).then((res) => {
              if (res?.accepted) setLimits(null);
            });
          }}
        >
          <div className="field-grid">
            {LIMIT_FIELDS.map((f) => (
              <label key={f.key} className="threshold-field">
                <span className="k">{f.key}</span>
                <input
                  className={invalidLimits.includes(f.key) ? "invalid" : undefined}
                  value={limits[f.key] ?? ""}
                  onChange={(e) => setLimits({ ...limits, [f.key]: e.target.value })}
                />
              </label>
            ))}
          </div>
          <div className="row">
            <button type="submit" className="primary" disabled={limitsCmd.pending || invalidLimits.length > 0}>
              Apply Limits
            </button>
            <span className="dim" style={{ fontSize: 10 }}>
              Pre-filled with this account's current limits; each must stay within the platform ceiling.
            </span>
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
            if (!apiKey.trim() || !apiSecret.trim() || !apiPassphrase.trim()) return;
            void credsCmd
              .run({
                type: "AccountSetCredentials",
                account_id: a.id,
                api_key: apiKey.trim(),
                api_secret: apiSecret.trim(),
                api_passphrase: apiPassphrase.trim(),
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
          {!credentialStorageAvailable && (
            <div className="note">
              Credential storage is disabled on this bridge (it needs both a database and a strong
              SPREADFORGE_SECRETS_MASTER_KEY) - saving will be refused.
            </div>
          )}
          <div className="field-grid">
            <span className="k">API Key</span>
            <input type="password" autoComplete="off" value={apiKey} onChange={(e) => setApiKey(e.target.value)} />
            <span className="k">API Secret</span>
            <input type="password" autoComplete="off" value={apiSecret} onChange={(e) => setApiSecret(e.target.value)} />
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
              disabled={credsCmd.pending || !apiKey.trim() || !apiSecret.trim() || !apiPassphrase.trim()}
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
