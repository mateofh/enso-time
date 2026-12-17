import type {
  CheckInV1,
  CompanyProfileV1,
  TimelineBlockV1,
  WorkAlignmentReason,
  WorkAlignmentReportV1,
  WorkAlignmentStatus,
  WorkAlignmentVerdictV1,
  WorkSchedule,
} from "./types";

// Mirrors `src-tauri/src/work_alignment.rs`, which is authoritative in the desktop app.
// This copy only serves the browser preview and its end-to-end tests.

const MIN_TERM_CHARS = 4;
const GENERAL_PURPOSE_APPS = ["google chrome", "chrome", "chromium", "microsoft edge", "msedge", "brave browser", "brave", "arc", "opera", "vivaldi", "safari", "firefox", "orion"];
const LOCK_SCREEN_APPS = ["loginwindow", "screensaverengine", "lockapp", "logonui"];

export const emptyCompanyProfile: CompanyProfileV1 = {
  enabled: false,
  companyDescription: "",
  functions: [],
  clients: [],
  projects: [],
  workApps: [],
  workDomains: [],
  otherApps: [],
  otherDomains: [],
};

export const emptyWorkAlignment: WorkAlignmentReportV1 = {
  enabled: false,
  companySeconds: 0,
  otherSeconds: 0,
  undeterminedSeconds: 0,
  outsideScheduleSeconds: 0,
  verdicts: [],
};

interface Decision {
  status: WorkAlignmentStatus;
  reason: WorkAlignmentReason;
  matched?: string;
}

const compact = (value: string) => value.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
const appIdentity = (app: string) => app.toLowerCase().trim().replace(/\s+/g, " ").replace(/\.exe$/, "");

function termIn(text: string, terms: string[]): string | undefined {
  const value = compact(text);
  if (!value) return undefined;
  return terms.find((term) => {
    const needle = compact(term);
    return [...needle].length >= MIN_TERM_CHARS && value.includes(needle);
  });
}

function functionForLabel(label: string, functions: string[]): string | undefined {
  const value = compact(label);
  if ([...value].length < MIN_TERM_CHARS) return undefined;
  return functions.find((item) => {
    const fn = compact(item);
    return [...fn].length >= MIN_TERM_CHARS && (fn.includes(value) || value.includes(fn));
  });
}

function domainMatches(domain: string, rule: string): boolean {
  const value = domain.replace(/\.$/, "").toLowerCase();
  const target = rule.trim().replace(/^\*\./, "").replace(/\.$/, "").toLowerCase();
  return target.length > 0 && (value === target || value.endsWith(`.${target}`));
}

const domainIn = (domain: string, rules: string[]) => rules.find((rule) => domainMatches(domain, rule));
const appIn = (app: string, apps: string[]) => apps.find((candidate) => appIdentity(candidate) === appIdentity(app));
/** Away time counts only when an answered check-in explains it; breaks never count. */
function isAway(block: TimelineBlockV1, answered: Set<string>): boolean {
  const explained = block.checkInId !== undefined && answered.has(block.checkInId);
  return block.category === "break" || (!explained && (block.afk || LOCK_SCREEN_APPS.includes(appIdentity(block.app))));
}

function decide(block: TimelineBlockV1, profile: CompanyProfileV1, checkInProject?: string): Decision {
  const namedWork = [...profile.clients, ...profile.projects];
  for (const project of [block.contextProject, checkInProject]) {
    const term = project ? termIn(project, namedWork) : undefined;
    if (term) return { status: "company", reason: "project", matched: term };
  }
  if (block.contextDomain) {
    const other = domainIn(block.contextDomain, profile.otherDomains);
    if (other) return { status: "other", reason: "other-domain", matched: other };
    const work = domainIn(block.contextDomain, profile.workDomains);
    if (work) return { status: "company", reason: "work-domain", matched: work };
  }
  for (const text of [block.activityLabel, block.title]) {
    const term = text ? termIn(text, namedWork) : undefined;
    if (term) return { status: "company", reason: "named-work", matched: term };
  }
  const fn = block.activityLabel ? functionForLabel(block.activityLabel, profile.functions) : undefined;
  if (fn) return { status: "company", reason: "function", matched: fn };
  const otherApp = appIn(block.app, profile.otherApps);
  if (otherApp) return { status: "other", reason: "other-app", matched: otherApp };
  if (block.category === "personal") return { status: "other", reason: "personal-category" };
  if (!GENERAL_PURPOSE_APPS.includes(appIdentity(block.app))) {
    const workApp = appIn(block.app, profile.workApps);
    if (workApp) return { status: "company", reason: "work-app", matched: workApp };
  }
  return { status: "undetermined", reason: "no-signal" };
}

/** Whether a moment falls inside the schedule, in the device's own time zone. */
export function insideSchedule(schedule: WorkSchedule, moment: Date): boolean {
  if (!schedule.days.includes(moment.getDay())) return false;
  const minutes = moment.getHours() * 60 + moment.getMinutes();
  const toMinutes = (clock: string) => { const [hours = 0, minutes = 0] = clock.split(":").map(Number); return hours * 60 + minutes; };
  return minutes >= toMinutes(schedule.start) && minutes < toMinutes(schedule.end);
}

export function alignBlocks(
  blocks: TimelineBlockV1[],
  checkIns: CheckInV1[],
  profile: CompanyProfileV1,
  inside: (moment: Date) => boolean,
): WorkAlignmentReportV1 {
  if (!profile.enabled) return emptyWorkAlignment;
  const answered = checkIns.filter((item) => item.status === "answered");
  const answeredIds = new Set(answered.map((item) => item.id));
  const projects = new Map(answered.filter((item) => item.project).map((item) => [item.id, item.project as string]));
  const report: WorkAlignmentReportV1 = { ...emptyWorkAlignment, enabled: true, verdicts: [] };
  for (const block of blocks.filter((item) => !isAway(item, answeredIds))) {
    const decision = decide(block, profile, block.checkInId ? projects.get(block.checkInId) : undefined);
    const seconds = Math.max(0, block.durationSeconds);
    if (decision.status === "company") report.companySeconds += seconds;
    else if (decision.status === "other") report.otherSeconds += seconds;
    else report.undeterminedSeconds += seconds;
    const start = new Date(block.start);
    const outsideSchedule = !Number.isNaN(start.getTime()) && !inside(start);
    if (outsideSchedule) report.outsideScheduleSeconds += seconds;
    const verdict: WorkAlignmentVerdictV1 = { blockId: block.id, status: decision.status, reason: decision.reason, matched: decision.matched ?? null, outsideSchedule };
    report.verdicts.push(verdict);
  }
  return report;
}

/** Splits a comma- or line-separated field into trimmed, non-empty, unique values. */
export function parseList(value: string): string[] {
  return [...new Set(value.split(/[\n,]/).map((item) => item.trim()).filter(Boolean))];
}
