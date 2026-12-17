import { useEffect, useState } from "react";
import { ListChecks } from "lucide-react";
import { bridge } from "../lib/bridge";
import { emptyActionsReport } from "../lib/actions";
import { actionCopy, actionLabel } from "../lib/actionCopy";
import type { ActionsReportV1, DetectedActionV1, Locale, SettingsV1, TimelineBlockV1 } from "../lib/types";

/** Chips shown per block before the rest collapse into "+n". */
const VISIBLE_PER_BLOCK = 3;
/** Rows shown per app in the summary. */
const VISIBLE_PER_APP = 4;

/** Same "today" range App uses for the timeline, so block ids line up. */
function todayRange() {
  const from = new Date(); from.setHours(0, 0, 0, 0);
  const to = new Date(); to.setHours(23, 59, 59, 999);
  return { from: from.toISOString(), to: to.toISOString() };
}

export function useBlockActions(blocks: TimelineBlockV1[], settings: SettingsV1): ActionsReportV1 {
  const enabled = settings.actionAnalysis?.enabled ?? false;
  const [report, setReport] = useState<ActionsReportV1>(emptyActionsReport);
  useEffect(() => {
    if (!enabled) { setReport(emptyActionsReport()); return; }
    let cancelled = false;
    const { from, to } = todayRange();
    bridge.getBlockActions(from, to)
      .then((next) => { if (!cancelled) setReport(next); })
      .catch((caught) => console.error("Actions unavailable", caught));
    return () => { cancelled = true; };
  }, [blocks, enabled]);
  return report;
}

function describe(locale: Locale, action: DetectedActionV1): string {
  const copy = actionCopy(locale);
  const kind = action.kind === "decision" ? copy.decision : copy.action;
  const possible = action.confidence === "possible" ? ` (${copy.possible})` : "";
  return `${kind}${possible}: ${actionLabel(locale, action.ruleId)}. ${copy.because(action.evidence, copy.sources[action.source])}`;
}

export function BlockActionChips({ actions, locale }: { actions: DetectedActionV1[] | undefined; locale: Locale }) {
  if (!actions?.length) return null;
  const copy = actionCopy(locale);
  const visible = actions.slice(0, VISIBLE_PER_BLOCK);
  const hidden = actions.slice(VISIBLE_PER_BLOCK);
  return <ul className="action-chips">
    {visible.map((action) => <li key={action.ruleId} className={`action-chip is-${action.kind}${action.confidence === "possible" ? " is-possible" : ""}`} title={describe(locale, action)} aria-label={describe(locale, action)}>
      {actionLabel(locale, action.ruleId)}{action.confidence === "possible" && <small>{copy.possible}</small>}
    </li>)}
    {hidden.length > 0 && <li className="action-chip is-more" title={hidden.map((action) => describe(locale, action)).join("\n")}>{copy.more(hidden.length)}</li>}
  </ul>;
}

export function ActionsSummary({ report, locale }: { report: ActionsReportV1; locale: Locale }) {
  if (!report.enabled) return null;
  const copy = actionCopy(locale);
  return <section className="actions-summary" aria-labelledby="actions-summary-title">
    <h2 id="actions-summary-title">{copy.summaryTitle}</h2>
    {report.apps.length === 0 ? <p className="inline-empty">{copy.empty}</p> : <>
      <p className="section-note">{copy.summaryHint(report.actionCount, report.decisionCount, report.possibleCount)}</p>
      <dl>
        {report.apps.map((app) => <div key={app.app}>
          <dt>{app.app}</dt>
          {app.actions.slice(0, VISIBLE_PER_APP).map((action) => <dd key={action.ruleId} className={`is-${action.kind}${action.observedBlocks === 0 ? " is-possible" : ""}`}>
            <span>{actionLabel(locale, action.ruleId)}{action.observedBlocks === 0 && <small> · {copy.possible}</small>}</span><small>{copy.blocks(action.blocks)}</small>
          </dd>)}
        </div>)}
      </dl>
    </>}
  </section>;
}

export function ActionAnalysisSettings({ draft, onChange }: { draft: SettingsV1; onChange: (settings: SettingsV1) => void }) {
  const copy = actionCopy(draft.locale);
  const current = draft.actionAnalysis ?? { enabled: false, location: "local" as const };
  const update = (change: Partial<SettingsV1["actionAnalysis"]>) => onChange({ ...draft, actionAnalysis: { ...current, ...change } });
  return <section className="settings-group">
    <div className="settings-intro"><ListChecks size={19} aria-hidden="true" /><div><h2>{copy.settingsTitle}</h2><p>{copy.settingsIntro}</p></div></div>
    <div className="settings-fields">
      <label className="toggle-row"><span><strong>{copy.enable}</strong><small>{copy.enableHint}</small></span><input type="checkbox" role="switch" checked={current.enabled} onChange={(event) => update({ enabled: event.target.checked })} /></label>
      <label>{copy.location}<select value={current.location} disabled={!current.enabled} onChange={(event) => update({ location: event.target.value as "local" | "cloud" })}>
        <option value="local">{copy.locations.local}</option>
        <option value="cloud" disabled>{copy.locations.cloud}</option>
      </select></label>
      <p className="field-group-help">{copy.possibleNote}</p>
    </div>
  </section>;
}
