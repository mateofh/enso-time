import { describe, expect, it } from "vitest";
import { ACTION_RULES, inferActions, words, type ActionObservation } from "./actions";
import type { ScreenshotV1, TimelineBlockV1 } from "./types";

// Mirrors the cases in src-tauri/src/actions.rs so both engines stay in step.
function block(id: string, app: string, title?: string, extra: Partial<TimelineBlockV1> = {}): TimelineBlockV1 {
  return { id, start: "2026-03-02T15:00:00Z", end: "2026-03-02T15:15:00Z", durationSeconds: 900, app, title, category: "admin", confidence: 1, afk: false, source: "window", classificationSource: "rule", correctable: true, ...extra };
}
const ids = (report: ReturnType<typeof inferActions>, id: string) => report.blocks.find((item) => item.blockId === id)?.actions.map((action) => action.ruleId) ?? [];
const capture = (app: string, capturedAt: string, ocrText: string): ScreenshotV1 => ({ id: `${app}-${capturedAt}`, app, capturedAt, ocrText, bytes: 1 });

describe("action rules mirror", () => {
  it("folds case and accents like Rust", () => {
    expect(words("Aprobación: ¡Publicar AHORA!")).toEqual(["aprobacion", "publicar", "ahora"]);
    expect(ACTION_RULES.length).toBeGreaterThanOrEqual(20);
  });

  it("matches whole words and puts observed decisions first", () => {
    expect(ids(inferActions([block("a", "Safari", "Disapproved items")], [], []), "a")).toEqual([]);
    const report = inferActions([block("a", "Safari", "Pull request #12 merged · Portal Rutas")], [], []);
    expect(report.blocks[0]?.actions[0]).toMatchObject({ ruleId: "decision.merge", confidence: "observed", source: "title" });
    expect([report.decisionCount, report.actionCount]).toEqual([1, 1]);
  });

  it("uses the browser tab that belongs to the block", () => {
    const tab: ActionObservation = { source: "browser", observedAt: "2026-03-02T15:05:00Z", domain: "mail.google.com", title: "Re: Ruta norte - Gmail" };
    const other: ActionObservation = { source: "browser", observedAt: "2026-03-02T15:06:00Z", domain: "videos.example.net", title: "Aprobado" };
    const report = inferActions([block("mail", "Google Chrome", undefined, { contextDomain: "mail.google.com" })], [tab, other], []);
    expect(report.blocks[0]?.actions.map((action) => [action.ruleId, action.source, action.confidence])).toEqual([["email.reply", "browser", "possible"]]);
  });

  it("marks screen text as possible and keeps it to the same app and time", () => {
    const report = inferActions([block("sheet", "Excel")], [], [
      capture("Excel", "2026-03-02T15:10:00Z", "Aprobar pago\nCancelar"),
      capture("Slack", "2026-03-02T15:10:00Z", "Firmar documento"),
      capture("Excel", "2026-03-02T18:00:00Z", "Publicar"),
    ]);
    const found = ids(report, "sheet");
    expect(found).toEqual(expect.arrayContaining(["decision.pay", "decision.approve", "sheet.edit"]));
    expect(found).not.toContain("decision.sign");
    expect(found).not.toContain("decision.publish");
    expect(report.blocks[0]?.actions.find((action) => action.ruleId === "decision.pay")).toMatchObject({ confidence: "possible", source: "screen-text" });
    expect([report.decisionCount, report.possibleCount]).toEqual([0, 2]);
    expect(report.apps[0]?.actions.find((action) => action.ruleId === "decision.pay")).toMatchObject({ blocks: 1, observedBlocks: 0 });
  });

  it("skips breaks and summarizes apps busiest first", () => {
    const report = inferActions([
      block("s1", "Slack"), block("s2", "Slack", "Asignado a Ana"), block("pause", "Slack", undefined, { category: "break" }), block("code", "Visual Studio Code"),
    ], [], []);
    expect(ids(report, "pause")).toEqual([]);
    expect(report.apps[0]?.app).toBe("Slack");
    expect(report.apps[0]?.actions).toEqual([{ ruleId: "decision.assign", kind: "decision", blocks: 1, observedBlocks: 1 }, { ruleId: "chat.message", kind: "action", blocks: 2, observedBlocks: 2 }]);
    expect(ids(report, "code")).toEqual(["code.edit"]);
  });

  it("treats page names and buttons in titles as possible only", () => {
    const report = inferActions([block("page", "Safari", "Approve expense report"), block("done", "Safari", "Expense report approved")], [], []);
    expect(report.blocks.find((item) => item.blockId === "page")?.actions[0]).toMatchObject({ ruleId: "decision.approve", confidence: "possible" });
    expect(report.blocks.find((item) => item.blockId === "done")?.actions[0]).toMatchObject({ confidence: "observed" });
    expect([report.decisionCount, report.possibleCount]).toEqual([1, 1]);
  });
});
