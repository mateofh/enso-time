import { useEffect, useState } from "react";
import { Building2 } from "lucide-react";
import { bridge } from "../lib/bridge";
import { formatDuration } from "../lib/i18n";
import type { CompanyProfileV1, Locale, SettingsV1, TimelineBlockV1, WorkAlignmentReportV1, WorkAlignmentStatus, WorkAlignmentVerdictV1 } from "../lib/types";
import { emptyWorkAlignment, parseList } from "../lib/workAlignment";
import { workAlignmentCopy, type ProfileListField } from "../lib/workAlignmentCopy";

const LIST_FIELDS: ProfileListField[] = ["functions", "clients", "projects", "workApps", "workDomains", "otherApps", "otherDomains"];
const STATUS_ORDER: WorkAlignmentStatus[] = ["company", "other", "undetermined"];
const STATUS_COLORS: Record<WorkAlignmentStatus, string> = { company: "var(--blue)", other: "var(--orange)", undetermined: "var(--muted)" };

type ListTexts = Record<ProfileListField, string>;
const toTexts = (profile: CompanyProfileV1): ListTexts =>
  Object.fromEntries(LIST_FIELDS.map((field) => [field, profile[field].join("\n")])) as ListTexts;

interface CompanyProfileSettingsProps {
  draft: SettingsV1;
  saved: SettingsV1;
  onChange: (value: SettingsV1) => void;
}

/** Settings section: what the company does, the person's role and responsibilities. */
export function CompanyProfileSettings({ draft, saved, onChange }: CompanyProfileSettingsProps) {
  const t = workAlignmentCopy(draft.locale);
  const profile = draft.companyProfile;
  // Lists are edited as free text so blank lines and trailing commas survive typing.
  const [texts, setTexts] = useState<ListTexts>(() => toTexts(saved.companyProfile));
  const savedKey = JSON.stringify(saved.companyProfile);
  useEffect(() => setTexts(toTexts(saved.companyProfile)), [savedKey]);

  const setProfile = (next: Partial<CompanyProfileV1>) => onChange({ ...draft, companyProfile: { ...profile, ...next } });
  const setList = (field: ProfileListField, value: string) => {
    setTexts((current) => ({ ...current, [field]: value }));
    setProfile({ [field]: parseList(value) });
  };

  return (
    <section className="settings-group" aria-labelledby="company-profile-title">
      <div className="settings-intro"><Building2 size={19} aria-hidden="true" /><div><h2 id="company-profile-title">{t.settingsTitle}</h2><p>{t.settingsHint}</p></div></div>
      <div className="settings-fields">
        <label className="toggle-row"><span><strong>{t.enable}</strong><small>{t.enableHint}</small></span><input type="checkbox" role="switch" checked={profile.enabled} onChange={(event) => setProfile({ enabled: event.target.checked })} /></label>
        <label>{t.description}<textarea rows={2} maxLength={2000} placeholder={t.descriptionPlaceholder} value={profile.companyDescription} onChange={(event) => setProfile({ companyDescription: event.target.value })} /></label>
        <label>{t.role}<input maxLength={200} value={draft.role} onChange={(event) => onChange({ ...draft, role: event.target.value })} /></label>
        <p className="field-group-help">{t.listHint}</p>
        <div className="two-columns">
          {LIST_FIELDS.map((field) => (
            <label key={field}>{t.fields[field]}<textarea rows={3} value={texts[field]} onChange={(event) => setList(field, event.target.value)} /></label>
          ))}
        </div>
      </div>
    </section>
  );
}

type AlignmentState = { report: WorkAlignmentReportV1; failed: boolean };

/** Loads company/other/undetermined verdicts for the blocks on screen. */
export function useWorkAlignment(blocks: TimelineBlockV1[], profile: CompanyProfileV1): AlignmentState {
  const [state, setState] = useState<AlignmentState>({ report: emptyWorkAlignment, failed: false });
  const profileKey = JSON.stringify(profile);
  useEffect(() => {
    if (!profile.enabled || blocks.length === 0) { setState({ report: emptyWorkAlignment, failed: false }); return; }
    let cancelled = false;
    // Same range App uses to load Today's timeline, so block ids line up.
    const from = new Date(); from.setHours(0, 0, 0, 0);
    const to = new Date(); to.setHours(23, 59, 59, 999);
    bridge.getWorkAlignment(from.toISOString(), to.toISOString())
      .then((report) => { if (!cancelled) setState({ report, failed: false }); })
      .catch((error: unknown) => {
        console.error("Ensō Time work alignment:", error);
        if (!cancelled) setState({ report: emptyWorkAlignment, failed: true });
      });
    return () => { cancelled = true; };
  }, [blocks, profileKey]);
  return state;
}

interface WorkAlignmentSummaryProps {
  state: AlignmentState;
  locale: Locale;
  unexpectedError: string;
}

export function WorkAlignmentSummary({ state, locale, unexpectedError }: WorkAlignmentSummaryProps) {
  const t = workAlignmentCopy(locale);
  if (state.failed) return <p className="inline-empty" role="status">{unexpectedError}</p>;
  const { report } = state;
  if (!report.enabled) return null;
  const seconds: Record<WorkAlignmentStatus, number> = { company: report.companySeconds, other: report.otherSeconds, undetermined: report.undeterminedSeconds };
  const total = report.companySeconds + report.otherSeconds + report.undeterminedSeconds;
  return (
    <section className="work-alignment" aria-labelledby="work-alignment-title">
      <p className="section-note">{t.summaryHint}</p>
      <h2 id="work-alignment-title">{t.summaryTitle}</h2>
      <div className="distribution-list">
        {STATUS_ORDER.map((status) => (
          <div className="distribution-item" key={status}>
            <div><span><i style={{ background: STATUS_COLORS[status] }} aria-hidden="true" />{t.status[status]}</span><b>{formatDuration(seconds[status], locale)}</b></div>
            <span className="bar"><i style={{ width: `${total ? (seconds[status] / total) * 100 : 0}%`, background: STATUS_COLORS[status] }} /></span>
          </div>
        ))}
      </div>
      {report.outsideScheduleSeconds > 0 && <p className="work-alignment-note">{t.outsideSchedule(formatDuration(report.outsideScheduleSeconds, locale))}</p>}
      {total > 0 && report.undeterminedSeconds / total > 0.5 && <p className="work-alignment-note">{t.emptyProfile}</p>}
    </section>
  );
}

export function WorkAlignmentBadge({ verdict, locale }: { verdict?: WorkAlignmentVerdictV1; locale: Locale }) {
  if (!verdict) return null;
  const t = workAlignmentCopy(locale);
  const status = t.status[verdict.status];
  const reason = t.reason(verdict.reason, verdict.matched);
  return (
    <span className="work-alignment-badge" title={reason} aria-label={t.badgeLabel(status, reason)}>
      <i style={{ background: STATUS_COLORS[verdict.status] }} aria-hidden="true" />{status}
    </span>
  );
}
