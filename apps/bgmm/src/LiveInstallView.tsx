import { type ReactNode } from "react";
import { InstallProgressDashboard } from "./InstallProgressDashboard";
import type { InstallProgressState } from "./downloadProgress";

/**
 * Layout: progress dashboard ABOVE the WeiDU / log console.
 * Does not replace logs — children (console) always stay visible below.
 */
export function LiveInstallView({
  live,
  abortRequested,
  abortDisabled,
  onAbort,
  weiduInteractive,
  weiduAnswer,
  onWeiduAnswerChange,
  onSendWeiduAnswer,
  progress,
  modLabel,
  children,
}: {
  live: boolean;
  abortRequested: boolean;
  abortDisabled: boolean;
  onAbort: () => void;
  weiduInteractive: boolean;
  weiduAnswer: string;
  onWeiduAnswerChange: (v: string) => void;
  onSendWeiduAnswer: () => void;
  progress: InstallProgressState;
  modLabel: (id: string) => string;
  children: ReactNode;
}) {
  const showDash = progress.items.length > 0;

  return (
    <div className="live-install">
      {showDash || live ? (
        <div className="live-install-top">
          <div>
            <h2>{live ? "Installing" : "Install progress"}</h2>
            <p className="hint live-install-sub">
              Per-mod status above · WeiDU log console below
            </p>
          </div>
          {live ? (
            <div className="live-install-actions">
              <span className="live-install-pill">Install in progress…</span>
              <button
                type="button"
                className="danger"
                disabled={abortDisabled}
                onClick={onAbort}
              >
                {abortRequested ? "Aborting…" : "Cancel install"}
              </button>
            </div>
          ) : null}
        </div>
      ) : null}

      {showDash ? (
        <InstallProgressDashboard state={progress} modLabel={modLabel} />
      ) : null}

      {weiduInteractive && live ? (
        <div className="weidu-answer-row">
          <label className="field weidu-answer-field">
            <span>Answer WeiDU prompt</span>
            <input
              value={weiduAnswer}
              placeholder="Type Y / N / component number / text, then Send"
              onChange={(e) => onWeiduAnswerChange(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  onSendWeiduAnswer();
                }
              }}
            />
          </label>
          <button type="button" className="primary" onClick={onSendWeiduAnswer}>
            Send
          </button>
        </div>
      ) : null}

      <div className="live-console-block">
        <div className="row live-log-tools">
          <h3 className="live-console-title">WeiDU / log console</h3>
        </div>
        {children}
      </div>
    </div>
  );
}

/** Calm change-plan list instead of a raw JSON dump. */
export function ChangePlanSummary({
  plan,
  modLabel,
}: {
  plan: {
    game_dir: string;
    game: string;
    blocked: boolean;
    notes: string[];
    steps: {
      kind: string;
      mod_id: string;
      components: number[];
      command: string;
      notes: string[];
    }[];
  };
  modLabel: (id: string) => string;
}) {
  const installs = plan.steps.filter((s) => s.kind === "install");
  const uninstalls = plan.steps.filter((s) => s.kind === "uninstall");
  return (
    <div className={`change-plan-summary${plan.blocked ? " blocked" : ""}`}>
      <h3>Installation summary</h3>
      <p className="hint">
        {plan.game === "BGEE" ? "BG:EE" : "BG2:EE"} copy · {plan.steps.length}{" "}
        step{plan.steps.length === 1 ? "" : "s"}
        {plan.blocked ? " · blocked until conflicts are resolved" : ""}
      </p>
      <div className="muted small change-plan-path">{plan.game_dir}</div>
      {uninstalls.length > 0 && (
        <div className="change-plan-block">
          <div className="change-plan-block-title">
            Will uninstall ({uninstalls.length})
          </div>
          <ul className="change-plan-list">
            {uninstalls.map((s) => (
              <li key={`u-${s.mod_id}-${s.components.join(",")}`}>
                <span className="change-plan-name">{modLabel(s.mod_id)}</span>
                {s.components.length > 0 ? (
                  <span className="muted small">
                    {" "}
                    · components {s.components.join(", ")}
                  </span>
                ) : null}
              </li>
            ))}
          </ul>
        </div>
      )}
      {installs.length > 0 && (
        <div className="change-plan-block">
          <div className="change-plan-block-title">
            Will install ({installs.length})
          </div>
          <ol className="change-plan-list ordered">
            {installs.map((s, i) => (
              <li key={`i-${s.mod_id}-${i}`}>
                <span className="change-plan-name">{modLabel(s.mod_id)}</span>
                {s.components.length > 0 ? (
                  <span className="muted small">
                    {" "}
                    · components {s.components.join(", ")}
                  </span>
                ) : null}
              </li>
            ))}
          </ol>
        </div>
      )}
      {plan.steps.length === 0 && (
        <p className="muted">No install or uninstall steps in this plan.</p>
      )}
      {plan.notes.length > 0 && (
        <ul className="change-plan-notes">
          {plan.notes.map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}
      <details className="change-plan-commands">
        <summary>Show WeiDU commands</summary>
        <pre className="code">
          {plan.steps.map((s) => s.command).filter(Boolean).join("\n") ||
            "(none)"}
        </pre>
      </details>
    </div>
  );
}
