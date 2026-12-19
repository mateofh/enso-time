import { afterEach, describe, expect, it, vi } from "vitest";
import { bridge, previewBlueprintEvidence } from "./bridge";
import { candidateId } from "./candidateIdentity";
import type { CheckInV1, WorkflowIntakeV1 } from "./types";

const intake: WorkflowIntakeV1 = {
  id: "workflow-evidence",
  candidateId: "candidate-evidence",
  candidateLabel: "Weekly report",
  trigger: "Close",
  tools: ["Sheet"],
  steps: ["Export"],
  humanDecisions: "Review",
  inputs: "CSV",
  desiredOutput: "Report",
  frequency: "Weekly",
  minutesPerRun: 30,
  painPoints: "Formatting",
  createdAt: "2026-08-20T12:00:00.000Z",
  updatedAt: "2026-08-21T12:00:00.000Z",
};

function answered(id: string, intervalStart: string, repetitive: boolean, rulesClear: boolean): CheckInV1 {
  return {
    id,
    intervalStart,
    intervalEnd: "2026-08-04T12:15:00.000Z",
    reason: "ambiguous",
    status: "answered",
    activityLabel: "  WEEKLY REPORT  ",
    category: "admin",
    repetitive,
    rulesClear,
    createdAt: "2026-08-04T12:15:00.000Z",
    answeredAt: "2026-08-04T12:16:00.000Z",
  };
}

describe("preview blueprint evidence", () => {
  it("keeps recorded intervals distinct from repetition confirmations", () => {
    const evidence = previewBlueprintEvidence(intake, [
      answered("checkin-01", "2026-08-01T12:00:00.000Z", true, true),
      answered("checkin-02", "2026-08-02T12:00:00.000Z", false, true),
      answered("checkin-03", "2026-08-03T12:00:00.000Z", true, false),
      { ...answered("checkin-other", "2026-08-04T12:00:00.000Z", true, true), activityLabel: "Different workflow" },
      { ...answered("checkin-pending", "2026-08-04T12:00:00.000Z", true, true), status: "pending" },
    ], "en");

    expect(evidence).toMatchObject({
      repeatedObservations: 2,
      observedDays: 3,
      declaredRepeatedDays: 2,
      rulesQuality: 0.5,
      observedWeeklyFrequency: 7,
    });
    expect(evidence.observed).toHaveLength(3);
    expect(evidence.observed.every((item) => item.startsWith("Recorded check-in interval:"))).toBe(true);
    expect(evidence.observed.join(" ")).not.toContain("confirmed");
    expect(evidence.declared).toContain("Activity label confirmed by you:   WEEKLY REPORT  ");
    expect(evidence.declared).toContain("Repetition frequency confirmed by you: 2 confirmation(s) across 2 declared UTC day(s)");

    const spanishEvidence = previewBlueprintEvidence(intake, [
      answered("checkin-01", "2026-08-01T12:00:00.000Z", true, true),
      answered("checkin-02", "2026-08-02T12:00:00.000Z", false, true),
      answered("checkin-03", "2026-08-03T12:00:00.000Z", true, false),
    ], "es-419");
    expect(spanishEvidence.observed).toHaveLength(3);
    expect(spanishEvidence.declared).toContain("Frecuencia de repetición confirmada por ti: 2 confirmación(es) en 2 día(s) UTC declarados");
  });
});


describe("preview persistence evidence guards", () => {
  afterEach(() => vi.unstubAllGlobals());
  it("saving a complete draft cannot fabricate observations or enable export", async () => {
    const source = { ...intake, candidateId: candidateId(intake.candidateLabel) };
    let stored = JSON.stringify({ settings: { locale: "en" }, workflowIntakes: [source], checkIns: [answered("one", "2026-08-01T12:00:00.000Z", true, true)] });
    vi.stubGlobal("window", {});
    vi.stubGlobal("localStorage", { getItem: () => stored, setItem: (_key: string, value: string) => { stored = value; } });
    const initial = await bridge.getAutomationBlueprint(source.candidateId, "en");
    const draft = { ...initial!.draft, runsPerWeek: 5, dataSensitivity: "low" as const, sideEffectLevel: "none" as const,
      verificationMode: "every-run" as const, verificationMinutesPerRun: 1, recoveryPlan: "Review manually",
      stepBoundaries: initial!.draft.stepBoundaries.map((step) => ({ ...step, disposition: "automatable" as const, rationale: "Deterministic rules" })) };
    const saved = await bridge.saveAutomationBlueprint({ draft, expectedRevision: 0 }, "en");
    expect(saved.evidence.repeatedObservations).toBe(1);
    expect(saved.status).toBe("draft");
    await expect(bridge.exportAutomationBlueprint(source.candidateId, 1, "markdown", "en")).rejects.toThrow();
  });

  it("keeps cached observed episodes on read and save responses", async () => {
    const source = { ...intake, candidateId: candidateId(intake.candidateLabel) };
    const observedEpisodes = { episodes: 4, observedDays: 3, medianMinutes: 14, computedAt: "2026-08-21T12:00:00.000Z" };
    let stored = JSON.stringify({ settings: { locale: "en" }, workflowIntakes: [source], checkIns: [], observedEvidence: { [source.candidateId]: observedEpisodes } });
    vi.stubGlobal("window", {});
    vi.stubGlobal("localStorage", { getItem: () => stored, setItem: (_key: string, value: string) => { stored = value; } });
    const initial = await bridge.getAutomationBlueprint(source.candidateId, "en");
    expect(initial!.evidence.observedEpisodes).toEqual(observedEpisodes);
    const saved = await bridge.saveAutomationBlueprint({ draft: { ...initial!.draft, runsPerWeek: 3 }, expectedRevision: 0 }, "en");
    expect(saved.evidence.observedEpisodes).toEqual(observedEpisodes);
  });
});

describe("preview screenshot capture", () => {
  afterEach(() => vi.unstubAllGlobals());
  const shot = (id: string, bytes: number) => ({ id, capturedAt: "2026-08-21T15:00:00.000Z", app: "Editor", ocrText: "", bytes });
  function stubState(state: Record<string, unknown>) {
    let stored = JSON.stringify(state);
    vi.stubGlobal("window", {});
    vi.stubGlobal("localStorage", { getItem: () => stored, setItem: (_key: string, value: string) => { stored = value; } });
  }

  it("old settings default to keeping nothing, and release builds never report capture on", async () => {
    stubState({ settings: { locale: "es-419", deepCapture: { screenshots: { enabled: true, cloudAllowed: false } } }, checkIns: [] });
    const settings = await bridge.getSettings();
    expect(settings.deepCapture.screenshotStorage).toBe("memory");
    expect(settings.deepCapture.screenshotRetentionDays).toBe(7);
    expect((await bridge.getScreenshotStatus()).enabled).toBe(false);
  });

  it("pauses, counts and deletes kept captures", async () => {
    stubState({
      settings: { locale: "es-419", deepCapture: { screenshots: { enabled: true, cloudAllowed: false }, screenshotStorage: "local" } },
      checkIns: [], experimentalIntelligence: true, screenshots: [shot("a", 1000), shot("b", 500)],
    });
    expect(await bridge.getScreenshotStatus()).toMatchObject({ enabled: true, mode: "local", paused: false, permission: "granted", waiting: "none", count: 2, totalBytes: 1500 });
    expect((await bridge.setScreenshotCapturePaused(true)).paused).toBe(true);
    expect((await bridge.getScreenshotStatus()).paused).toBe(true);
    await bridge.deleteScreenshot("a");
    expect((await bridge.listScreenshots()).map((item) => item.id)).toEqual(["b"]);
    expect(await bridge.deleteAllScreenshots()).toBe(1);
    expect(await bridge.listScreenshots()).toEqual([]);
    await expect(bridge.readScreenshot("a")).rejects.toThrow();
  });
});
