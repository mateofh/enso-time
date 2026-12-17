import { describe, expect, it } from "vitest";
import { formatBytes, screenshotCopy } from "./screenshotCopy";

describe("screenshot copy", () => {
  it("formats sizes with sensible precision", () => {
    expect(formatBytes(512, "en")).toBe("512 B");
    expect(formatBytes(1536, "en")).toBe("1.5 KB");
    expect(formatBytes(25 * 1024 * 1024, "en")).toBe("25 MB");
  });

  it("says plainly whether the image is kept", () => {
    expect(screenshotCopy("es-419").sourceDetail("local", 15)).toContain("se guardan imagen y texto");
    expect(screenshotCopy("es-419").sourceDetail("memory", 15)).toContain("la imagen nunca se guarda");
    expect(screenshotCopy("en").days(1)).toBe("1 day");
  });
});
