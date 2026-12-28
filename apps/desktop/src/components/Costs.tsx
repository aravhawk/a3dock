import type { UiState } from "../types";
import { money } from "../machine";

export function Costs({ costs, account, estimated, limit }: { limit?: number | null; estimated: boolean; costs: UiState["costs"]; account: UiState["account"] }) {
  return (
    <footer className="costs" aria-label="Costs">
      <div className="stat">
        <span className="stat-label">{estimated ? "Est. today" : "Today"}</span>
        <span className="stat-value">{costs.current ? money(costs.today) : "Pending"}</span>
      </div>
      <div className="stat">
        <span className="stat-label">{estimated ? "Est. month" : "This month"}</span>
        <span className="stat-value">{costs.current ? money(costs.month) : "Pending"}</span>
      </div>
      {account ? (
        <div className="stat" title="Your provider wallet balance">
          <span className="stat-label">Wallet</span>
          <span className={`stat-value${account.balance < 1 ? " is-low" : ""}`}>{money(account.balance)}</span>
        </div>
      ) : (
        <div className="stat" title="Your monthly budget minus recorded spend">
          <span className="stat-label">Budget left</span>
          <span className="stat-value">{limit == null ? "No cap" : costs.current ? money(Math.max(0, limit - costs.month)) : "Pending"}</span>
        </div>
      )}
    </footer>
  );
}
