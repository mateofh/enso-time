import { describe, expect, it } from "vitest";
import { alignBlocks, emptyCompanyProfile, insideSchedule, parseList } from "./workAlignment";
import type { CheckInV1, CompanyProfileV1, TimelineBlockV1 } from "./types";

const profile: CompanyProfileV1 = {
  enabled: true,
  companyDescription: "Estudio de software para logística",
  functions: ["Soporte a clientes", "Facturación"],
  clients: ["Transportes Norte"],
  projects: ["Portal Rutas"],
  workApps: ["Visual Studio Code", "Google Chrome"],
  workDomains: ["rutas.example.com"],
  otherApps: ["Steam"],
  otherDomains: ["videos.example.net"],
};

const block = (id: string, app: string, category: TimelineBlockV1["category"], extra: Partial<TimelineBlockV1> = {}): TimelineBlockV1 => ({
  id, start: "2026-03-02T15:00:00Z", end: "2026-03-02T15:30:00Z", durationSeconds: 1800, app, category,
  confidence: 0.9, afk: false, source: "window", classificationSource: "builtin", correctable: true, ...extra,
});

const always = () => true;
function verdictOf(item: TimelineBlockV1, checkIns: CheckInV1[] = []) {
  const [verdict] = alignBlocks([item], checkIns, profile, always).verdicts;
  if (!verdict) throw new Error(`no verdict for ${item.id}`);
  return verdict;
}

describe("work alignment", () => {
  it("does nothing while the profile is off", () => {
    expect(alignBlocks([block("b1", "Steam", "personal")], [], emptyCompanyProfile, always).verdicts).toEqual([]);
  });

  it("follows the same precedence as the desktop engine", () => {
    expect(verdictOf(block("b1", "Terminal", "focus", { contextProject: "portal-rutas" }))).toMatchObject({ status: "company", reason: "project", matched: "Portal Rutas" });
    expect(verdictOf(block("b2", "Google Chrome", "admin", { contextDomain: "app.rutas.example.com" })).reason).toBe("work-domain");
    expect(verdictOf(block("b3", "Google Chrome", "learning", { contextDomain: "videos.example.net" }))).toMatchObject({ status: "other", reason: "other-domain" });
    expect(verdictOf(block("b4", "Google Chrome", "admin"))).toMatchObject({ status: "undetermined", reason: "no-signal" });
    expect(verdictOf(block("b5", "Visual Studio Code", "focus")).reason).toBe("work-app");
    expect(verdictOf(block("b6", "Notion", "creation", { activityLabel: "Propuesta para Transportes Norte" })).reason).toBe("named-work");
    expect(verdictOf(block("b7", "Mail", "communication", { activityLabel: "Soporte a clientes" })).reason).toBe("function");
    expect(verdictOf(block("b8", "Steam", "focus")).reason).toBe("other-app");
    expect(verdictOf(block("b9", "Photos", "personal")).reason).toBe("personal-category");
  });

  it("uses the project answered in a check-in", () => {
    const checkIn: CheckInV1 = { id: "c1", intervalStart: "", intervalEnd: "", reason: "unknown", status: "answered", project: "Transportes Norte", createdAt: "" };
    expect(verdictOf(block("b1", "Preview", "admin", { checkInId: "c1" }), [checkIn]).reason).toBe("project");
  });

  it("counts away time only when an answered check-in explains it", () => {
    const meeting = block("b1", "Away", "meetings", { afk: true, checkInId: "c1" });
    const answered: CheckInV1 = { id: "c1", intervalStart: "", intervalEnd: "", reason: "afk", status: "answered", project: "Transportes Norte", createdAt: "" };
    expect(verdictOf(meeting, [answered])).toMatchObject({ status: "company", reason: "project" });
    expect(alignBlocks([meeting], [{ ...answered, status: "pending" }], profile, always).verdicts).toEqual([]);
  });

  it("leaves away time out and counts time outside the schedule apart", () => {
    const report = alignBlocks([
      block("b0", "Away", "meetings", { afk: true }),
      block("b1", "loginwindow", "unknown"),
      block("b2", "Visual Studio Code", "focus"),
      block("b3", "Steam", "focus"),
    ], [], profile, () => false);
    expect(report.verdicts).toHaveLength(2);
    expect(report.companySeconds).toBe(1800);
    expect(report.otherSeconds).toBe(1800);
    expect(report.outsideScheduleSeconds).toBe(3600);
  });

  it("parses list fields and checks the schedule", () => {
    expect(parseList("Acme, Beta\nAcme,  ,Gamma")).toEqual(["Acme", "Beta", "Gamma"]);
    const monday = new Date(2026, 2, 2, 10, 0);
    expect(insideSchedule({ start: "08:30", end: "18:00", days: [1, 2, 3, 4, 5] }, monday)).toBe(true);
    expect(insideSchedule({ start: "08:30", end: "18:00", days: [0, 6] }, monday)).toBe(false);
  });
});
