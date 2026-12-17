// Browser-preview mirror of `src-tauri/src/actions.rs`. Both read the same
// `actionRules.json`; keep `words`, matching and ordering identical.
import ruleFile from "./actionRules.json";
import type {
  ActionConfidence,
  ActionCountV1,
  ActionKind,
  ActionSource,
  ActionsReportV1,
  AppActionsV1,
  BlockActionsV1,
  DetectedActionV1,
  ScreenshotV1,
  TimelineBlockV1,
} from "./types";

interface ActionRule {
  id: string;
  kind: ActionKind;
  /** Completed forms: `observed` when found in a title or connector text. */
  phrases: string[];
  /** Page names, buttons and imperatives: always `possible`. */
  cues?: string[];
  apps: string[];
  domains: string[];
}

export const ACTION_RULES = ruleFile.rules as ActionRule[];

/** Context the preview has; the desktop app also reads connector observations. */
export interface ActionObservation {
  source: "browser" | "editor" | "shell" | "screenshot";
  observedAt: string;
  app?: string;
  title?: string;
  domain?: string;
  project?: string;
  textExcerpt?: string;
  ocrTerms?: string[];
}

const ACCENTS: Record<string, string> = {
  á: "a", à: "a", ä: "a", â: "a", ã: "a",
  é: "e", è: "e", ë: "e", ê: "e",
  í: "i", ì: "i", ï: "i", î: "i",
  ó: "o", ò: "o", ö: "o", ô: "o", õ: "o",
  ú: "u", ù: "u", ü: "u", û: "u",
  ñ: "n", ç: "c",
};

export function words(value: string): string[] {
  const folded = Array.from(value.toLowerCase(), (character) => ACCENTS[character] ?? character).join("");
  return folded.split(/[^a-z0-9]+/).filter(Boolean);
}

function containsSequence(haystack: string[], needle: string[]): boolean {
  if (needle.length === 0 || haystack.length < needle.length) return false;
  for (let start = 0; start + needle.length <= haystack.length; start += 1) {
    if (needle.every((word, offset) => haystack[start + offset] === word)) return true;
  }
  return false;
}

function domainMatches(host: string, domain: string): boolean {
  const value = host.trim().toLowerCase();
  return value === domain || value.endsWith(`.${domain}`);
}

interface Source { name: ActionSource; words: string[]; singleWordsOnly: boolean; possible: boolean }

function within(moment: string, start: number, end: number): boolean {
  const value = Date.parse(moment);
  return !Number.isNaN(value) && value >= start && value <= end;
}

function sourcesFor(block: TimelineBlockV1, observations: ActionObservation[], captures: ScreenshotV1[]): Source[] {
  const sources: Source[] = [];
  if (block.title) sources.push({ name: "title", words: words(block.title), singleWordsOnly: false, possible: false });
  const start = Date.parse(block.start);
  const end = Date.parse(block.end);
  if (Number.isNaN(start) || Number.isNaN(end)) return sources;
  for (const observation of observations.filter((item) => within(item.observedAt, start, end))) {
    const belongs = observation.source === "browser" ? Boolean(block.contextDomain) && observation.domain === block.contextDomain
      : observation.source === "screenshot" ? observation.app === block.app
        : Boolean(block.contextProject) && observation.project === block.contextProject;
    if (!belongs) continue;
    if (observation.source === "screenshot") {
      sources.push({ name: "screen-terms", words: (observation.ocrTerms ?? []).flatMap(words), singleWordsOnly: true, possible: true });
      continue;
    }
    for (const text of [observation.title, observation.textExcerpt]) {
      if (text) sources.push({ name: observation.source, words: words(text), singleWordsOnly: false, possible: false });
    }
  }
  for (const capture of captures.filter((item) => item.app === block.app && within(item.capturedAt, start, end))) {
    sources.push({ name: "screen-text", words: words(capture.ocrText), singleWordsOnly: false, possible: true });
  }
  return sources;
}

function contextEvidence(rule: ActionRule, block: TimelineBlockV1): string | undefined {
  const appWords = words(block.app);
  const app = rule.apps.find((item) => containsSequence(appWords, words(item)));
  if (app) return app;
  if (!block.contextDomain) return undefined;
  return rule.domains.find((domain) => domainMatches(block.contextDomain!, domain));
}

function detect(rule: ActionRule, block: TimelineBlockV1, sources: Source[]): DetectedActionV1 | undefined {
  const needsContext = rule.apps.length > 0 || rule.domains.length > 0;
  const context = contextEvidence(rule, block);
  if (needsContext && !context) return undefined;
  const found = (confidence: ActionConfidence, source: ActionSource, evidence: string): DetectedActionV1 => ({ ruleId: rule.id, kind: rule.kind, confidence, source, evidence });
  const cues = rule.cues ?? [];
  if (rule.phrases.length === 0 && cues.length === 0) return context ? found("observed", "context", context) : undefined;
  let possible: DetectedActionV1 | undefined;
  const wording = [...rule.phrases.map((phrase) => ({ phrase, isCue: false })), ...cues.map((phrase) => ({ phrase, isCue: true }))];
  for (const { phrase, isCue } of wording) {
    const phraseWords = words(phrase);
    for (const source of sources) {
      if (source.singleWordsOnly && phraseWords.length !== 1) continue;
      if (!containsSequence(source.words, phraseWords)) continue;
      const evidence = phraseWords.join(" ");
      if (!source.possible && !isCue) return found("observed", source.name, evidence);
      possible ??= found("possible", source.name, evidence);
    }
  }
  return possible;
}

export function emptyActionsReport(): ActionsReportV1 {
  return { enabled: false, blocks: [], apps: [], actionCount: 0, decisionCount: 0, possibleCount: 0 };
}

export function inferActions(blocks: TimelineBlockV1[], observations: ActionObservation[], captures: ScreenshotV1[]): ActionsReportV1 {
  const report: ActionsReportV1 = { ...emptyActionsReport(), enabled: true };
  const perApp = new Map<string, Map<string, { kind: ActionKind; blocks: number; observedBlocks: number }>>();
  for (const block of blocks.filter((item) => item.category !== "break")) {
    const sources = sourcesFor(block, observations, captures);
    const actions: DetectedActionV1[] = [];
    for (const rule of ACTION_RULES) {
      const detected = detect(rule, block, sources);
      if (!detected) continue;
      const index = actions.findIndex((item) => item.ruleId === detected.ruleId);
      if (index === -1) actions.push(detected);
      else if (actions[index]!.confidence === "possible" && detected.confidence === "observed") actions[index] = detected;
    }
    if (actions.length === 0) continue;
    const counts = perApp.get(block.app) ?? new Map<string, { kind: ActionKind; blocks: number; observedBlocks: number }>();
    perApp.set(block.app, counts);
    for (const action of actions) {
      const observed = action.confidence === "observed";
      const entry = counts.get(action.ruleId) ?? { kind: action.kind, blocks: 0, observedBlocks: 0 };
      counts.set(action.ruleId, { ...entry, blocks: entry.blocks + 1, observedBlocks: entry.observedBlocks + Number(observed) });
      if (!observed) report.possibleCount += 1;
      else if (action.kind === "decision") report.decisionCount += 1;
      else report.actionCount += 1;
    }
    // Stable sort, decisions first, as in Rust.
    const ordered = [...actions.filter((item) => item.kind === "decision"), ...actions.filter((item) => item.kind !== "decision")];
    report.blocks.push({ blockId: block.id, app: block.app, actions: ordered } satisfies BlockActionsV1);
  }
  const apps: AppActionsV1[] = [...perApp.entries()]
    .sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0))
    .map(([app, counts]) => ({
      app,
      actions: [...counts.entries()]
        .map(([ruleId, { kind, blocks, observedBlocks }]): ActionCountV1 => ({ ruleId, kind, blocks, observedBlocks }))
        .sort((left, right) => Number(left.kind !== "decision") - Number(right.kind !== "decision") || right.blocks - left.blocks || (left.ruleId < right.ruleId ? -1 : left.ruleId > right.ruleId ? 1 : 0)),
    }));
  const total = (app: AppActionsV1) => app.actions.reduce((sum, action) => sum + action.blocks, 0);
  report.apps = [...apps].sort((left, right) => total(right) - total(left));
  return report;
}
