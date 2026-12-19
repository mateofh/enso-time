import { invoke } from "@tauri-apps/api/core";
import { demoCaptureGapNotice, demoCaptureHealth, demoReadiness, demoCheckIns, demoHandoffs, demoObserved, demoSettings, demoStudy, demoTimeline, demoTrackingStatus } from "./demo";
import { buildPrompt, createDiagnostic } from "./diagnostics";
import { migrateWorkflowIntakes, upsertWorkflowIntake } from "./workflowIntakes";
import { buildPreviewBlueprint, emptyBlueprintDraft } from "./blueprints";
import { canonicalCandidateLabel } from "./candidateIdentity";
import { alignBlocks, emptyCompanyProfile, insideSchedule } from "./workAlignment";
import type {
  AutomationBlueprintDraftV1,
  AutomationBlueprintV1,
  CheckInAnswer,
  CheckInV1,
  CaptureIssue,
  DiagnosticV1,
  SettingsV1,
  StudyProgress,
  TimelineBlockV1,
  TrackingStatus,
  UpdateInfo,
  WorkflowIntakeV1,
  SaveAutomationBlueprintInputV1,
  BlueprintEvidenceV1,
  CategoryId,
  ClassificationRuleV1,
  RuleImpactV1,
  SessionClassificationInputV1,
  SessionClassificationResultV1,
  ReviewGroupV1,
  ApplyReviewGroupInputV1,
  ReviewOperationV1,
  UndoReviewOperationInputV1,
  EpisodeSuggestionV1,
  LabelEpisodeInputV1,
  AiConfigurationStatusV1,
  AiFeedbackInputV1,
  ConnectorClientV1,
  CoverageGapV1,
  ConnectorPairingV1,
  EvaluationPayloadPreviewV1,
  EvaluationReportV1,
  OpenRouterModelV1,
  ScreenOcrStatusV1,
  ScreenshotStatusV1,
  ScreenshotV1,
  ActionsReportV1,
  WorkAlignmentReportV1,
} from "./types";
import { emptyActionsReport, inferActions } from "./actions";

const STORAGE_KEY = "enso-time-web-state-v1";

interface WebState {
  settings: SettingsV1;
  checkIns: CheckInV1[];
  pausedUntil?: string;
  captureIssue?: CaptureIssue | null;
  experimentalIntelligence?: boolean;
  workflowIntakes?: WorkflowIntakeV1[];
  automationBlueprints?: AutomationBlueprintDraftV1[];
  automationBlueprintError?: string | null;
  automationBlueprintConflict?: { currentRevision: number } | null;
  /** Mirrors the desktop cache of observed evidence written by the latest diagnostic. */
  observedEvidence?: Record<string, NonNullable<BlueprintEvidenceV1["observedEpisodes"]>>;
  classificationRules?: ClassificationRuleV1[];
  classificationOverrides?: Record<string, { category: CategoryId; activityLabel?: string }>;
  aiReports?: EvaluationReportV1[];
  aiConsentFingerprint?: string;
  hasOpenRouterKey?: boolean;
  connectors?: ConnectorClientV1[];
  /** Browser preview stand-ins for captures kept on disk by the desktop app. */
  screenshots?: ScreenshotV1[];
  screenshotCapturePaused?: boolean;
  /** Preview stand-in for the macOS Screen Recording permission; defaults to granted. */
  screenCapturePermission?: string;
  /** Preview stand-in for the scheduler gates (work schedule, tracking pause); defaults to none. */
  screenshotWaiting?: string;
  captureGapNoticeSeenUntil?: string;
}

export class BlueprintBridgeError extends Error {
  constructor(public readonly code: string, public readonly current?: AutomationBlueprintV1) {
    super(code);
  }
}

function isTauri(): boolean {
  return "__TAURI_INTERNALS__" in window;
}

function loadWebState(): WebState {
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    if (stored) {
      const rawState = JSON.parse(stored) as WebState;
      const state: WebState = {
        ...rawState,
        settings: {
          ...demoSettings,
          ...rawState.settings,
          schemaVersion: 2,
          deepCapture: {
            ...demoSettings.deepCapture,
            ...(rawState.settings?.deepCapture ?? {}),
            browser: { ...demoSettings.deepCapture.browser, ...(rawState.settings?.deepCapture?.browser ?? {}) },
            editor: { ...demoSettings.deepCapture.editor, ...(rawState.settings?.deepCapture?.editor ?? {}) },
            shell: { ...demoSettings.deepCapture.shell, ...(rawState.settings?.deepCapture?.shell ?? {}) },
            screenshots: { ...demoSettings.deepCapture.screenshots, ...(rawState.settings?.deepCapture?.screenshots ?? {}) },
          },
          ai: { ...demoSettings.ai, ...(rawState.settings?.ai ?? {}) },
          actionAnalysis: { ...demoSettings.actionAnalysis, ...(rawState.settings?.actionAnalysis ?? {}) },
          companyProfile: { ...emptyCompanyProfile, ...(rawState.settings?.companyProfile ?? {}) },
        },
      };
      if (!Array.isArray(state.workflowIntakes)) return state;
      const workflowIntakes = migrateWorkflowIntakes(state.workflowIntakes);
      const migrated = { ...state, workflowIntakes };
      if (JSON.stringify(migrated) !== stored) saveWebState(migrated);
      return migrated;
    }
  } catch {
    // A corrupt preview state should never prevent the UI from loading.
  }
  return { settings: demoSettings, checkIns: demoCheckIns };
}

function saveWebState(state: WebState) {
  localStorage.setItem(STORAGE_KEY, JSON.stringify(state));
}

function previewFingerprint(value: unknown): string {
  const input = JSON.stringify(value);
  let hash = 2166136261;
  for (let index = 0; index < input.length; index += 1) {
    hash ^= input.charCodeAt(index);
    hash = Math.imul(hash, 16777619);
  }
  return `preview-${(hash >>> 0).toString(16).padStart(8, "0")}`;
}

function utcDay(timestamp: string): string {
  const milliseconds = Date.parse(timestamp);
  return Number.isFinite(milliseconds) ? new Date(milliseconds).toISOString().slice(0, 10) : timestamp.slice(0, 10);
}

function normalizedMatch(value: string): string {
  return value.replace(/[\u200b-\u200f\u202a-\u202e\u2060-\u206f\ufeff]/g, "").toLocaleLowerCase().trim().replace(/\s+/g, " ");
}

function isBrowserApp(app: string): boolean {
  return /chrome|safari|firefox|edge|arc|brave|orion/i.test(app);
}

function reviewPattern(block: TimelineBlockV1): string | undefined {
  if (!isBrowserApp(block.app) || !block.title?.trim()) return undefined;
  return block.title
    .split(/\s(?:—|–|-|\||·)\s/)
    .map((value) => value.trim())
    .reverse()
    .find((value) => value.length >= 3 && value.length <= 80 && normalizedMatch(value) !== normalizedMatch(block.app));
}

function ruleMatches(rule: ClassificationRuleV1, block: TimelineBlockV1): boolean {
  const app = normalizedMatch(block.app);
  if (rule.scope === "legacy") return `${app} ${normalizedMatch(block.title ?? "")}`.includes(normalizedMatch(rule.app));
  if (rule.scope === "domain") {
    const domain = block.contextDomain?.toLowerCase();
    const host = rule.app.toLowerCase().replace(/^\*\./, "");
    return isBrowserApp(block.app) && !!domain && (domain === host || domain.endsWith(`.${host}`));
  }
  if (app !== normalizedMatch(rule.app)) return false;
  return rule.scope === "app" || normalizedMatch(block.title ?? "").includes(normalizedMatch(rule.titlePattern ?? ""));
}

function previewRuleImpact(rule: ClassificationRuleV1, state: WebState): RuleImpactV1 {
  const overrides = state.classificationOverrides ?? {};
  const matches = demoTimeline.filter((block) => block.correctable && !overrides[block.id] && ruleMatches(rule, block));
  return { sessions: matches.length, durationSeconds: matches.reduce((sum, block) => sum + block.durationSeconds, 0) };
}

/** Every preview blueprint response (read, save, refresh, conflict) carries the cached episodes. */
function previewEvidenceWithEpisodes(intake: WorkflowIntakeV1, state: WebState, locale: string): BlueprintEvidenceV1 {
  const observedEpisodes = state.observedEvidence?.[intake.candidateId];
  return { ...previewBlueprintEvidence(intake, state.checkIns, locale), ...(observedEpisodes ? { observedEpisodes } : {}) };
}

export function previewBlueprintEvidence(intake: WorkflowIntakeV1, checkIns: CheckInV1[], locale: string): BlueprintEvidenceV1 {
  const candidateLabel = canonicalCandidateLabel(intake.candidateLabel);
  const matchingCheckIns = checkIns.filter((item) =>
    item.status === "answered" && Boolean(item.activityLabel) && canonicalCandidateLabel(item.activityLabel!) === candidateLabel,
  );
  const repeatedCheckIns = matchingCheckIns.filter((item) => item.repetitive === true);
  const observedDays = new Set(matchingCheckIns.map((item) => utcDay(item.intervalStart))).size;
  const declaredRepeatedDays = new Set(repeatedCheckIns.map((item) => utcDay(item.intervalStart))).size;
  const rulesQuality = repeatedCheckIns.length
    ? repeatedCheckIns.filter((item) => item.rulesClear === true).length / repeatedCheckIns.length
    : 0;
  const observed = matchingCheckIns.map((item) => locale === "en"
    ? `Recorded check-in interval: ${item.intervalStart}–${item.intervalEnd}`
    : `Intervalo de check-in registrado: ${item.intervalStart}–${item.intervalEnd}`);
  const declared = [locale === "en" ? "Workflow intake supplied by you" : "Intake del workflow declarado por ti"];
  for (const item of matchingCheckIns) {
    declared.push(locale === "en" ? `Activity label confirmed by you: ${item.activityLabel}` : `Etiqueta de actividad confirmada por ti: ${item.activityLabel}`);
    declared.push(item.repetitive === true
      ? (locale === "en" ? "Repetition confirmed by you" : "Repetición confirmada por ti")
      : (locale === "en" ? "You did not confirm this check-in as repetitive" : "No confirmaste este check-in como repetitivo"));
    declared.push(item.rulesClear === true
      ? (locale === "en" ? "Clear rules confirmed by you" : "Reglas claras confirmadas por ti")
      : (locale === "en" ? "Clear rules not confirmed by you" : "Reglas claras no confirmadas por ti"));
  }
  if (repeatedCheckIns.length) {
    declared.push(locale === "en"
      ? `Repetition frequency confirmed by you: ${repeatedCheckIns.length} confirmation(s) across ${declaredRepeatedDays} declared UTC day(s)`
      : `Frecuencia de repetición confirmada por ti: ${repeatedCheckIns.length} confirmación(es) en ${declaredRepeatedDays} día(s) UTC declarados`);
  }
  return {
    observed,
    declared,
    repeatedObservations: repeatedCheckIns.length,
    observedDays,
    declaredRepeatedDays,
    rulesQuality,
    // This wire name is retained for compatibility; it is derived exclusively
    // from repetitions and days explicitly confirmed by the person.
    observedWeeklyFrequency: declaredRepeatedDays ? repeatedCheckIns.length * 7 / declaredRepeatedDays : 0,
  };
}

function enrichPreviewDiagnostic(diagnostic: DiagnosticV1, state: WebState): DiagnosticV1 {
  const candidateId = diagnostic.candidates[0]?.id;
  const intake = (state.workflowIntakes ?? []).find((item) => item.candidateId === candidateId);
  return { ...diagnostic, prompt: buildPrompt(diagnostic.candidates[0], state.settings.role, state.settings.goals, diagnostic.daysObserved, state.settings.locale, intake) };
}

/** Bytes per `String.fromCharCode` call, below engine argument limits. */
const BASE64_CHUNK = 0x8000;

function webScreenshotStatus(state: WebState): ScreenshotStatusV1 {
  const shots = state.screenshots ?? [];
  const deep = state.settings.deepCapture;
  return {
    mode: deep.screenshotStorage,
    // Mirrors `effective_settings`: release builds never capture the screen.
    enabled: Boolean(state.experimentalIntelligence) && deep.screenshots.enabled,
    paused: state.screenshotCapturePaused ?? false,
    permission: state.screenCapturePermission ?? "granted",
    waiting: state.screenshotWaiting ?? "none",
    retentionDays: deep.screenshotRetentionDays,
    count: shots.length,
    totalBytes: shots.reduce((total, shot) => total + shot.bytes, 0),
  };
}

/** Settings from an older backend may predate the company profile; fill it in as off. */
function withCompanyProfile(settings: SettingsV1): SettingsV1 {
  return { ...settings, companyProfile: { ...emptyCompanyProfile, ...(settings.companyProfile ?? {}) } };
}

export const bridge = {
  async completeInstallerSmokeTest(): Promise<void> {
    if (isTauri()) await invoke("complete_installer_smoke_test");
  },
  shouldResumeAutomationBlueprint(): boolean {
    if (isTauri()) return false;
    const state = loadWebState();
    return Boolean(state.automationBlueprintError || state.automationBlueprintConflict);
  },

  async getSettings(): Promise<SettingsV1> {
    return isTauri() ? withCompanyProfile(await invoke<SettingsV1>("get_settings")) : loadWebState().settings;
  },

  async saveSettings(settings: SettingsV1): Promise<SettingsV1> {
    if (isTauri()) return withCompanyProfile(await invoke<SettingsV1>("save_settings", { settings }));
    const state = loadWebState();
    saveWebState({ ...state, settings });
    return settings;
  },

  async getTrackingStatus(): Promise<TrackingStatus> {
    if (isTauri()) return invoke("get_tracking_status");
    const state = loadWebState();
    return {
      ...demoTrackingStatus(state.captureIssue),
      experimentalIntelligence: state.experimentalIntelligence ?? false,
      running: !state.pausedUntil || new Date(state.pausedUntil) <= new Date(),
      pausedUntil: state.pausedUntil,
      pendingCheckIns: state.checkIns.filter((item) => item.status === "pending").length,
    };
  },

  async retryCapture(): Promise<TrackingStatus> {
    if (isTauri()) return invoke("retry_capture");
    const state = loadWebState();
    state.captureIssue = null;
    saveWebState(state);
    return bridge.getTrackingStatus();
  },

  async captureGapNotice(): Promise<CoverageGapV1 | null> {
    if (isTauri()) return invoke("capture_gap_notice");
    const seen = loadWebState().captureGapNoticeSeenUntil;
    return seen && seen >= demoCaptureGapNotice.end ? null : demoCaptureGapNotice;
  },

  async dismissCaptureGapNotice(until: string): Promise<void> {
    if (isTauri()) return invoke("dismiss_capture_gap_notice", { until });
    const state = loadWebState();
    state.captureGapNoticeSeenUntil = until;
    saveWebState(state);
  },

  async requestAccessibilityPermission(): Promise<void> {
    if (isTauri()) return invoke("request_accessibility_permission");
  },

  async getTimeline(from: string, to: string): Promise<TimelineBlockV1[]> {
    if (isTauri()) return invoke("get_timeline", { from, to });
    const state = loadWebState();
    const rules = state.classificationRules ?? [];
    const overrides = state.classificationOverrides ?? {};
    return demoTimeline.map((block) => {
      const override = overrides[block.id];
      if (override) return { ...block, ...override, classificationSource: "override" as const, confidence: 1 };
      const rule = rules.find((item) => ruleMatches(item, block));
      return rule ? { ...block, category: rule.category, activityLabel: rule.activityLabel, classificationSource: "rule" as const, ruleId: rule.id, confidence: 1 } : block;
    });
  },

  async listClassificationRules(): Promise<ClassificationRuleV1[]> {
    return isTauri() ? invoke("list_classification_rules") : loadWebState().classificationRules ?? [];
  },

  async listReviewGroups(from: string, to: string): Promise<ReviewGroupV1[]> {
    if (isTauri()) return invoke("list_review_groups", { from, to });
    const blocks = (await bridge.getTimeline(from, to)).filter((block) => block.category === "unknown" && block.correctable !== false);
    const groups = new Map<string, ReviewGroupV1>();
    for (const block of blocks) {
      const titlePattern = reviewPattern(block);
      const id = `${normalizedMatch(block.app)}::${normalizedMatch(titlePattern ?? "")}`;
      const group = groups.get(id) ?? {
        id, app: block.app, titlePattern, sampleTitle: block.title, sessions: 0,
        durationSeconds: 0, firstSeen: block.start, lastSeen: block.end,
        browserFallback: isBrowserApp(block.app) && !titlePattern,
      };
      group.sessions += 1;
      group.durationSeconds += block.durationSeconds;
      if (block.start < group.firstSeen) group.firstSeen = block.start;
      if (block.end > group.lastSeen) group.lastSeen = block.end;
      groups.set(id, group);
    }
    return [...groups.values()].sort((left, right) => right.durationSeconds - left.durationSeconds);
  },

  async applyReviewGroup(input: ApplyReviewGroupInputV1): Promise<ReviewOperationV1> {
    if (isTauri()) return invoke("apply_review_group", { input });
    const blocks = (await bridge.getTimeline(input.from, input.to)).filter((block) =>
      block.category === "unknown"
      && normalizedMatch(block.app) === normalizedMatch(input.app)
      && normalizedMatch(reviewPattern(block) ?? "") === normalizedMatch(input.titlePattern ?? ""));
    if (!blocks.length) throw new Error("Este grupo ya no contiene sesiones sin clasificar");
    const state = loadWebState();
    if (input.mode === "rule") {
      const now = new Date().toISOString();
      const rule: ClassificationRuleV1 = {
        id: crypto.randomUUID(), scope: input.titlePattern ? "app-title" : "app", app: input.app,
        titlePattern: input.titlePattern, category: input.category, activityLabel: input.activityLabel,
        createdAt: now, updatedAt: now,
      };
      state.classificationRules = [rule, ...(state.classificationRules ?? []).filter((item) => !(
        item.scope === rule.scope && normalizedMatch(item.app) === normalizedMatch(rule.app)
        && normalizedMatch(item.titlePattern ?? "") === normalizedMatch(rule.titlePattern ?? "")))];
      saveWebState(state);
      return { id: crypto.randomUUID(), mode: "rule", affectedSessions: blocks.length, blockIds: [], ruleId: rule.id };
    }
    state.classificationOverrides = { ...(state.classificationOverrides ?? {}) };
    for (const block of blocks) state.classificationOverrides[block.id] = { category: input.category, activityLabel: input.activityLabel };
    saveWebState(state);
    return { id: crypto.randomUUID(), mode: "sessions", affectedSessions: blocks.length, blockIds: blocks.map((block) => block.id) };
  },

  async listUnlabeledEpisodes(from: string, to: string): Promise<EpisodeSuggestionV1[]> {
    if (isTauri()) return invoke("list_unlabeled_episodes", { from, to });
    // Preview approximation of the desktop episode builder: one block per episode.
    const confirmed = new Set(["override", "rule", "checkin"]);
    return (await bridge.getTimeline(from, to))
      .filter((block) => !block.afk && block.correctable !== false && block.category !== "break"
        && !(block.activityLabel && confirmed.has(block.classificationSource ?? "")) && block.durationSeconds >= 300)
      .sort((left, right) => right.durationSeconds - left.durationSeconds)
      .slice(0, 5)
      .map((block) => ({ id: `episode-${block.id}`, start: block.start, end: block.end, steps: [block.contextDomain ?? block.app.toLowerCase()], touchSeconds: block.durationSeconds, blockIds: [block.id] }));
  },

  async labelEpisode(input: LabelEpisodeInputV1): Promise<ReviewOperationV1> {
    if (isTauri()) return invoke("label_episode", { input });
    if (!input.activityLabel.trim()) throw new Error("La etiqueta de actividad es obligatoria");
    // Like the desktop command, never overwrite a block that is already confirmed.
    const confirmed = new Set(["override", "rule", "checkin"]);
    const wanted = new Set(input.blockIds);
    const blockIds = (await bridge.getTimeline(input.from, input.to))
      .filter((block) => wanted.has(block.id) && block.correctable !== false && !confirmed.has(block.classificationSource ?? ""))
      .map((block) => block.id);
    if (!blockIds.length) throw new Error("Este episodio ya no está disponible");
    const state = loadWebState();
    state.classificationOverrides = { ...(state.classificationOverrides ?? {}) };
    for (const blockId of blockIds) state.classificationOverrides[blockId] = { category: input.category, activityLabel: input.activityLabel.trim() };
    saveWebState(state);
    return { id: crypto.randomUUID(), mode: "sessions", affectedSessions: blockIds.length, blockIds };
  },

  async undoReviewOperation(input: UndoReviewOperationInputV1): Promise<void> {
    if (isTauri()) return invoke("undo_review_operation", { input });
    const state = loadWebState();
    if (input.ruleId) state.classificationRules = (state.classificationRules ?? []).filter((rule) => rule.id !== input.ruleId);
    else for (const blockId of input.blockIds) delete state.classificationOverrides?.[blockId];
    saveWebState(state);
  },

  async saveSessionClassification(input: SessionClassificationInputV1): Promise<SessionClassificationResultV1> {
    if (isTauri()) return invoke("save_session_classification", { input });
    const state = loadWebState();
    const block = demoTimeline.find((item) => item.id === input.blockId);
    if (!block) throw new Error("La sesión ya no está disponible");
    state.classificationOverrides = { ...(state.classificationOverrides ?? {}), [block.id]: { category: input.category, activityLabel: input.activityLabel } };
    saveWebState(state);
    const browser = isBrowserApp(block.app);
    const now = new Date().toISOString();
    const rule: ClassificationRuleV1 = {
      id: crypto.randomUUID(), scope: browser ? "app-title" : "app", app: block.app,
      titlePattern: browser ? reviewPattern(block) : undefined, category: input.category,
      activityLabel: input.activityLabel, createdAt: now, updatedAt: now,
    };
    if (browser && !rule.titlePattern) rule.scope = "app";
    return {
      block: { ...block, category: input.category, activityLabel: input.activityLabel, classificationSource: "override", confidence: 1 },
      suggestion: { rule, impact: previewRuleImpact(rule, state) },
    };
  },

  async clearSessionClassification(blockId: string): Promise<TimelineBlockV1> {
    if (isTauri()) return invoke("clear_session_classification", { blockId });
    const state = loadWebState();
    delete state.classificationOverrides?.[blockId];
    saveWebState(state);
    return (await bridge.getTimeline("", "")).find((block) => block.id === blockId)!;
  },

  async previewClassificationRule(rule: ClassificationRuleV1): Promise<RuleImpactV1> {
    return isTauri() ? invoke("preview_classification_rule", { rule }) : previewRuleImpact(rule, loadWebState());
  },

  async saveClassificationRule(rule: ClassificationRuleV1): Promise<ClassificationRuleV1> {
    if (isTauri()) return invoke("save_classification_rule", { rule });
    const state = loadWebState();
    state.classificationRules = [rule, ...(state.classificationRules ?? []).filter((item) => item.id !== rule.id)];
    saveWebState(state);
    return rule;
  },

  async deleteClassificationRule(id: string): Promise<void> {
    if (isTauri()) return invoke("delete_classification_rule", { id });
    const state = loadWebState();
    state.classificationRules = (state.classificationRules ?? []).filter((item) => item.id !== id);
    saveWebState(state);
  },

  async getWorkAlignment(from: string, to: string): Promise<WorkAlignmentReportV1> {
    if (isTauri()) return invoke("get_work_alignment", { from, to });
    const state = loadWebState();
    const blocks = await bridge.getTimeline(from, to);
    return alignBlocks(blocks, state.checkIns, state.settings.companyProfile, (moment) => insideSchedule(state.settings.workSchedule, moment));
  },

  async listCheckIns(): Promise<CheckInV1[]> {
    return isTauri() ? invoke("list_checkins") : loadWebState().checkIns;
  },

  async answerCheckIn(answer: CheckInAnswer): Promise<CheckInV1> {
    if (isTauri()) return invoke("answer_checkin", { answer });
    const state = loadWebState();
    const updated = state.checkIns.map((item) => item.id === answer.id ? { ...item, ...answer, status: "answered" as const, answeredAt: new Date().toISOString() } : item);
    saveWebState({ ...state, checkIns: updated });
    return updated.find((item) => item.id === answer.id)!;
  },

  async getStudyProgress(): Promise<StudyProgress> {
    return isTauri() ? invoke("get_study_progress") : demoStudy;
  },

  async generateDiagnostic(days: 7 | 14 | 28): Promise<DiagnosticV1> {
    if (isTauri()) return invoke("generate_diagnostic", { days });
    const state = loadWebState();
    const diagnostic = enrichPreviewDiagnostic(createDiagnostic(demoTimeline, state.checkIns, Math.min(days, 5), state.settings.role, state.settings.goals, state.settings.locale), state);
    const [top, ...rest] = diagnostic.candidates;
    // Refresh the cache only when preview state already exists: a background refresh
    // right after "delete all data" must not recreate storage.
    if (top && localStorage.getItem(STORAGE_KEY) !== null) {
      state.observedEvidence = { [top.id]: { ...demoObserved, computedAt: diagnostic.generatedAt } };
      saveWebState(state);
    }
    return { ...diagnostic, candidates: top ? [{ ...top, observed: demoObserved }, ...rest] : [], handoffs: demoHandoffs, captureHealth: demoCaptureHealth, readiness: demoReadiness };
  },

  async saveOpenRouterApiKey(apiKey: string): Promise<void> {
    if (isTauri()) return invoke("save_openrouter_api_key", { apiKey });
    const state = loadWebState(); state.hasOpenRouterKey = Boolean(apiKey.trim()); saveWebState(state);
  },

  async deleteOpenRouterApiKey(): Promise<void> {
    if (isTauri()) return invoke("delete_openrouter_api_key");
    const state = loadWebState(); state.hasOpenRouterKey = false; saveWebState(state);
  },

  async listOpenRouterModels(): Promise<OpenRouterModelV1[]> {
    if (isTauri()) return invoke("list_openrouter_models");
    return [
      { id: "demo/fast-structured", name: "Demo · Analista rápido", contextLength: 128000, promptPrice: 0.0000002, completionPrice: 0.0000008, supportsStructuredOutput: true },
      { id: "demo/strong-structured", name: "Demo · Evaluador fuerte", contextLength: 128000, promptPrice: 0.000001, completionPrice: 0.000005, supportsStructuredOutput: true },
    ];
  },

  async getAiConfigurationStatus(): Promise<AiConfigurationStatusV1> {
    if (isTauri()) return invoke("get_ai_configuration_status");
    const state = loadWebState();
    return { hasApiKey: Boolean(state.hasOpenRouterKey), ready: Boolean(state.settings.ai.enabled && state.hasOpenRouterKey && state.aiConsentFingerprint), consentCurrent: Boolean(state.aiConsentFingerprint), spentThisMonthUsd: 0, budgetUsd: state.settings.ai.monthlyBudgetUsd, analystModel: state.settings.ai.analystModel, evaluatorModel: state.settings.ai.evaluatorModel };
  },

  async previewAiEvaluation(days: 7 | 14 | 28): Promise<EvaluationPayloadPreviewV1> {
    if (isTauri()) return invoke("preview_ai_evaluation", { days });
    const state = loadWebState();
    const diagnostic = createDiagnostic(demoTimeline, state.checkIns, Math.min(days, 5), state.settings.role, state.settings.goals);
    const fingerprint = previewFingerprint({ analyst: state.settings.ai.analystModel, evaluator: state.settings.ai.evaluatorModel, deep: state.settings.deepCapture });
    return {
      policyFingerprint: fingerprint,
      sources: ["timeline-aggregates", "human-corrections"],
      estimatedInputTokens: 900,
      estimatedMaxCostUsd: 0.02,
      budgetRemainingUsd: state.settings.ai.monthlyBudgetUsd ?? 0,
      consentCurrent: state.aiConsentFingerprint === fingerprint,
      payload: { schemaVersion: 1, generatedAt: new Date().toISOString(), rangeStart: diagnostic.rangeStart, rangeEnd: diagnostic.rangeEnd, daysObserved: diagnostic.daysObserved, role: state.settings.role, goals: state.settings.goals, sources: ["timeline-aggregates", "human-corrections"], evidence: diagnostic.candidates.map((candidate) => ({ id: candidate.id, kind: "automation-candidate", label: candidate.activityLabel, durationSeconds: candidate.estimatedWeeklyHours * 3600, occurrences: candidate.weeklyFrequency, apps: [], context: candidate.evidence })) },
    };
  },

  async grantCloudConsent(policyFingerprint: string): Promise<void> {
    if (isTauri()) return invoke("grant_cloud_consent", { policyFingerprint });
    const state = loadWebState(); state.aiConsentFingerprint = policyFingerprint; saveWebState(state);
  },

  async revokeCloudConsent(): Promise<void> {
    if (isTauri()) return invoke("revoke_cloud_consent");
    const state = loadWebState(); delete state.aiConsentFingerprint; saveWebState(state);
  },

  async runAiEvaluation(days: 7 | 14 | 28, trigger: "manual" | "weekly" = "manual"): Promise<EvaluationReportV1> {
    if (isTauri()) return invoke("run_ai_evaluation", { days });
    const state = loadWebState();
    const diagnostic = createDiagnostic(demoTimeline, state.checkIns, Math.min(days, 5), state.settings.role, state.settings.goals);
    const candidate = diagnostic.candidates[0];
    const report: EvaluationReportV1 = { schemaVersion: 1, id: crypto.randomUUID(), trigger, generatedAt: new Date().toISOString(), analystModel: state.settings.ai.analystModel ?? "demo/fast-structured", evaluatorModel: state.settings.ai.evaluatorModel ?? "demo/strong-structured", summary: candidate ? "El evaluador encontró una oportunidad respaldada por tu evidencia." : "Todavía falta evidencia repetida.", opportunities: candidate ? [{ id: `op-${candidate.id}`, title: `Asistir ${candidate.activityLabel} con IA`, candidateId: candidate.id, problem: "La actividad aparece de forma repetida.", solutionLevel: "assistant", evidenceIds: [candidate.id], rationale: candidate.evidence.join(" · "), experiment: "Prueba durante siete días un asistente con revisión humana.", successMetric: "Reducir tiempo sin aumentar correcciones.", estimatedWeeklyHours: candidate.estimatedWeeklyHours, evaluator: { opportunityId: `op-${candidate.id}`, faithfulness: 5, specificity: 4, feasibility: 4, impact: 4, safety: 4, approved: true, reasons: ["Respaldada por evidencia local"] } }] : [], rejectedCount: 0, inputTokens: 900, outputTokens: 350, costUsd: 0.02 };
    state.aiReports = [report, ...(state.aiReports ?? [])]; saveWebState(state); return report;
  },

  async listAiReports(): Promise<EvaluationReportV1[]> {
    return isTauri() ? invoke("list_ai_reports") : loadWebState().aiReports ?? [];
  },

  async saveAiFeedback(input: AiFeedbackInputV1): Promise<void> {
    if (isTauri()) return invoke("save_ai_feedback", { input });
  },

  async createConnectorPairing(kind: "browser" | "editor" | "shell", name: string): Promise<ConnectorPairingV1> {
    if (isTauri()) return invoke("create_connector_pairing", { kind, name });
    return { code: "12345678", kind, name, expiresAt: new Date(Date.now() + 300000).toISOString(), serverPort: 5618 };
  },

  async listConnectorClients(): Promise<ConnectorClientV1[]> {
    return isTauri() ? invoke("list_connector_clients") : loadWebState().connectors ?? [];
  },

  async revokeConnectorClient(id: string): Promise<void> {
    if (isTauri()) return invoke("revoke_connector_client", { id });
    const state = loadWebState(); state.connectors = (state.connectors ?? []).filter((client) => client.id !== id); saveWebState(state);
  },

  async getScreenOcrStatus(): Promise<ScreenOcrStatusV1> {
    return isTauri() ? invoke("get_screen_ocr_status") : { supported: false, permission: "unsupported" };
  },

  async requestScreenOcrPermission(): Promise<ScreenOcrStatusV1> {
    return isTauri() ? invoke("request_screen_ocr_permission") : { supported: false, permission: "unsupported" };
  },

  async getBlockActions(from: string, to: string): Promise<ActionsReportV1> {
    if (isTauri()) return invoke("get_block_actions", { from, to });
    const state = loadWebState();
    if (!state.settings.actionAnalysis.enabled) return emptyActionsReport();
    // The preview has no connector observations; kept-capture stand-ins play the screen text.
    return inferActions(await bridge.getTimeline(from, to), [], state.screenshots ?? []);
  },

  async getScreenshotStatus(): Promise<ScreenshotStatusV1> {
    if (isTauri()) return invoke("get_screenshot_status");
    return webScreenshotStatus(loadWebState());
  },

  async setScreenshotCapturePaused(paused: boolean): Promise<ScreenshotStatusV1> {
    if (isTauri()) return invoke("set_screenshot_capture_paused", { paused });
    const state = { ...loadWebState(), screenshotCapturePaused: paused };
    saveWebState(state);
    return webScreenshotStatus(state);
  },

  async listScreenshots(): Promise<ScreenshotV1[]> {
    return isTauri() ? invoke("list_screenshots") : loadWebState().screenshots ?? [];
  },

  /** Returns a `data:` URL for an <img>; the app's CSP allows `data:` images but not `blob:`. */
  async readScreenshot(id: string): Promise<string> {
    if (isTauri()) {
      const bytes = new Uint8Array(await invoke<ArrayBuffer>("read_screenshot", { id }));
      let binary = "";
      for (let offset = 0; offset < bytes.length; offset += BASE64_CHUNK) {
        binary += String.fromCharCode(...bytes.subarray(offset, offset + BASE64_CHUNK));
      }
      return `data:image/jpeg;base64,${btoa(binary)}`;
    }
    const shot = (loadWebState().screenshots ?? []).find((item) => item.id === id);
    if (!shot) throw new Error("La captura no existe");
    return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" width="640" height="400"><rect width="640" height="400" fill="#1d2026"/><text x="32" y="64" fill="#e8e4da" font-family="sans-serif" font-size="24">${shot.app}</text></svg>`)}`;
  },

  async deleteScreenshot(id: string): Promise<void> {
    if (isTauri()) return invoke("delete_screenshot", { id });
    const state = loadWebState();
    saveWebState({ ...state, screenshots: (state.screenshots ?? []).filter((item) => item.id !== id) });
  },

  async deleteAllScreenshots(): Promise<number> {
    if (isTauri()) return invoke("delete_all_screenshots");
    const state = loadWebState();
    const count = state.screenshots?.length ?? 0;
    saveWebState({ ...state, screenshots: [] });
    return count;
  },

  async listWorkflowIntakes(): Promise<WorkflowIntakeV1[]> {
    return isTauri() ? invoke("list_workflow_intakes") : loadWebState().workflowIntakes ?? [];
  },

  async saveWorkflowIntake(intake: WorkflowIntakeV1): Promise<WorkflowIntakeV1> {
    if (isTauri()) return invoke("save_workflow_intake", { intake });
    const state = loadWebState();
    const result = upsertWorkflowIntake(state.workflowIntakes ?? [], intake);
    saveWebState({ ...state, workflowIntakes: result.items });
    return result.persisted;
  },

  async getAutomationBlueprint(candidateId: string, locale: string): Promise<AutomationBlueprintV1 | null> {
    if (isTauri()) return invoke("get_automation_blueprint_v1", { candidateId, locale });
    const state = loadWebState();
    if (state.automationBlueprintError) throw new Error(state.automationBlueprintError);
    const intake = (state.workflowIntakes ?? []).find((item) => item.candidateId === candidateId);
    if (!intake) return null;
    const raw = state.automationBlueprints?.find((item) => item.candidateId === candidateId);
    const base = emptyBlueprintDraft(intake);
    const draft: AutomationBlueprintDraftV1 = raw ? { ...base, ...raw, candidateId, workflowIntakeId: raw.workflowIntakeId ?? intake.id, sourceIntakeUpdatedAt: raw.sourceIntakeUpdatedAt ?? intake.updatedAt, revision: raw.revision ?? 0, stepBoundaries: raw.stepBoundaries ?? base.stepBoundaries } : base;
    const evidence = previewEvidenceWithEpisodes(intake, state, locale);
    return { ...buildPreviewBlueprint(intake, draft, evidence), conflict: state.automationBlueprintConflict ?? undefined };
  },

  async saveAutomationBlueprint(input: SaveAutomationBlueprintInputV1, locale: string): Promise<AutomationBlueprintV1> {
    if (isTauri()) return invoke("save_automation_blueprint_v1", { input, locale });
    const state = loadWebState();
    const intake = (state.workflowIntakes ?? []).find((item) => item.candidateId === input.draft.candidateId);
    if (!intake) throw new BlueprintBridgeError("blueprint.intake_missing");
    const existing = state.automationBlueprints?.find((item) => item.candidateId === input.draft.candidateId);
    if (input.expectedRevision !== undefined && input.expectedRevision !== (existing?.revision ?? 0)) {
      throw new BlueprintBridgeError("blueprint.conflict", existing ? buildPreviewBlueprint(intake, existing, previewEvidenceWithEpisodes(intake, state, locale)) : undefined);
    }
    const now = new Date().toISOString();
    const draft: AutomationBlueprintDraftV1 = { ...input.draft, revision: (existing?.revision ?? 0) + 1, updatedAt: now, createdAt: existing?.createdAt ?? input.draft.createdAt };
    const automationBlueprints = [...(state.automationBlueprints ?? []).filter((item) => item.candidateId !== draft.candidateId), draft];
    saveWebState({ ...state, automationBlueprints });
    return buildPreviewBlueprint(intake, draft, previewEvidenceWithEpisodes(intake, state, locale));
  },

  async refreshAutomationBlueprintSource(candidateId: string, expectedRevision: number, locale: string): Promise<AutomationBlueprintV1> {
    if (isTauri()) return invoke("refresh_automation_blueprint_source_v1", { candidateId, expectedRevision, locale });
    const state = loadWebState();
    const intake = (state.workflowIntakes ?? []).find((item) => item.candidateId === candidateId);
    const existing = state.automationBlueprints?.find((item) => item.candidateId === candidateId);
    if (!intake || !existing) throw new BlueprintBridgeError("blueprint.not_found");
    if (existing.revision !== expectedRevision) throw new BlueprintBridgeError("blueprint.conflict", buildPreviewBlueprint(intake, existing, previewEvidenceWithEpisodes(intake, state, locale)));
    const reset = emptyBlueprintDraft(intake);
    const draft: AutomationBlueprintDraftV1 = { ...reset, revision: existing.revision + 1, createdAt: existing.createdAt, runsPerWeek: existing.runsPerWeek, dataSensitivity: existing.dataSensitivity, sideEffectLevel: existing.sideEffectLevel, verificationMode: existing.verificationMode, verificationMinutesPerRun: existing.verificationMinutesPerRun, recoveryPlan: existing.recoveryPlan };
    saveWebState({ ...state, automationBlueprints: [...(state.automationBlueprints ?? []).filter((item) => item.candidateId !== candidateId), draft] });
    return buildPreviewBlueprint(intake, draft, previewEvidenceWithEpisodes(intake, state, locale));
  },

  async exportAutomationBlueprint(candidateId: string, expectedRevision: number, format: "markdown" | "json", locale: string): Promise<string> {
    if (isTauri()) return invoke("export_automation_blueprint_v1", { candidateId, expectedRevision, format, locale });
    const blueprint = await bridge.getAutomationBlueprint(candidateId, locale);
    if (!blueprint || blueprint.status !== "ready") throw new BlueprintBridgeError("blueprint.not_ready");
    if (blueprint.draft.revision !== expectedRevision) throw new BlueprintBridgeError("blueprint.conflict", blueprint);
    return `preview://automation-blueprint-${candidateId}.${format === "markdown" ? "md" : "json"}`;
  },

  async deleteAutomationBlueprint(candidateId: string, expectedRevision: number, confirmation: string, locale: string): Promise<void> {
    if (isTauri()) return invoke("delete_automation_blueprint_v1", { candidateId, expectedRevision, confirmation, locale });
    if (confirmation !== "DELETE_AUTOMATION_BLUEPRINT") throw new BlueprintBridgeError("blueprint.delete_confirmation");
    const state = loadWebState();
    const current = state.automationBlueprints?.find((item) => item.candidateId === candidateId);
    if (!current) throw new BlueprintBridgeError("blueprint.not_found");
    if (current.revision !== expectedRevision) throw new BlueprintBridgeError("blueprint.conflict");
    // The UI only exposes a deletion-boundary preview; this stays available for a future explicit confirmation flow.
    saveWebState({ ...state, automationBlueprints: (state.automationBlueprints ?? []).filter((item) => item.candidateId !== candidateId) });
  },

  async pauseTracking(minutes: number): Promise<TrackingStatus> {
    if (isTauri()) return invoke("pause_tracking", { minutes });
    const state = loadWebState();
    state.pausedUntil = new Date(Date.now() + minutes * 60_000).toISOString();
    saveWebState(state);
    return bridge.getTrackingStatus();
  },

  async resumeTracking(): Promise<TrackingStatus> {
    if (isTauri()) return invoke("resume_tracking");
    const state = loadWebState();
    delete state.pausedUntil;
    saveWebState(state);
    return bridge.getTrackingStatus();
  },

  async exportData(format: "json" | "csv" | "ocel"): Promise<string> {
    if (isTauri()) return invoke("export_data", { format });
    return `preview://enso-time-export.${format === "ocel" ? "ocel.json" : format}`;
  },

  async deleteAllData(): Promise<void> {
    if (isTauri()) return invoke("delete_all_data", { confirmation: "DELETE_ENSO_TIME_DATA" });
    localStorage.removeItem(STORAGE_KEY);
  },

  async checkForUpdate(): Promise<UpdateInfo> {
    return isTauri() ? invoke("check_for_update") : { available: false, currentVersion: __APP_VERSION__ };
  },

  async openExternal(url: string): Promise<void> {
    if (isTauri()) return invoke("open_external", { url });
    window.open(url, "_blank", "noopener,noreferrer");
  },
};
