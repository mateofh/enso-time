import { useEffect, useState } from "react";
import { Camera, CameraOff, Clock, Pause, Play, Trash2 } from "lucide-react";
import { bridge } from "../lib/bridge";
import { formatTime } from "../lib/i18n";
import { formatBytes, screenshotCopy } from "../lib/screenshotCopy";
import type {
  Locale,
  ScreenshotRetentionDays,
  ScreenshotStatusV1,
  ScreenshotStorageMode,
  ScreenshotV1,
  SettingsV1,
} from "../lib/types";

const MODES: ScreenshotStorageMode[] = ["memory", "local", "cloud"];
const RETENTION_OPTIONS: ScreenshotRetentionDays[] = [1, 3, 7, 14, 30];
/** New captures land in the background (every 5 min at most), so the views re-read on this beat. */
export const SCREENSHOT_REFRESH_MS = 30_000;

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Storage mode, retention and the list of kept captures, inside Settings. */
export function ScreenshotCaptureSettings({ draft, saved, onChange }: { draft: SettingsV1; saved: SettingsV1; onChange: (settings: SettingsV1) => void }) {
  const copy = screenshotCopy(draft.locale);
  const mode = draft.deepCapture.screenshotStorage ?? "memory";
  const retention = draft.deepCapture.screenshotRetentionDays ?? 7;
  const update = (change: Partial<SettingsV1["deepCapture"]>) => onChange({ ...draft, deepCapture: { ...draft.deepCapture, ...change } });

  return <div className="screenshot-settings">
    <div className="two-columns">
      <label>{copy.storage}<select value={mode} onChange={(event) => update({ screenshotStorage: event.target.value as ScreenshotStorageMode })}>
        {MODES.map((value) => <option key={value} value={value} disabled={value === "cloud"}>{copy.modes[value]}</option>)}
      </select></label>
      {mode === "local" && <label>{copy.retention}<select value={retention} onChange={(event) => update({ screenshotRetentionDays: Number(event.target.value) as ScreenshotRetentionDays })}>
        {RETENTION_OPTIONS.map((days) => <option key={days} value={days}>{copy.days(days)}</option>)}
      </select></label>}
    </div>
    {mode === "local" && <p className="field-group-help">{copy.localWarning}</p>}
    <p className="field-group-help">{copy.cloudPending}</p>
    <ScreenshotLibrary locale={draft.locale} refreshKey={saved.deepCapture.screenshotStorage} />
  </div>;
}

function ScreenshotLibrary({ locale, refreshKey }: { locale: Locale; refreshKey: string }) {
  const copy = screenshotCopy(locale);
  const [shots, setShots] = useState<ScreenshotV1[]>([]);
  const [openId, setOpenId] = useState<string>();
  const [preview, setPreview] = useState<string>();
  const [confirming, setConfirming] = useState(false);
  const [error, setError] = useState<string>();

  async function refresh() {
    try { setShots(await bridge.listScreenshots()); } catch (caught) { setError(errorText(caught)); }
  }
  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => { void refresh(); }, SCREENSHOT_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [refreshKey]);

  async function toggle(shot: ScreenshotV1) {
    if (openId === shot.id) { setOpenId(undefined); setPreview(undefined); return; }
    setError(undefined);
    try { setPreview(await bridge.readScreenshot(shot.id)); setOpenId(shot.id); } catch (caught) { setError(errorText(caught)); }
  }
  async function remove(id: string) {
    setError(undefined);
    try {
      await bridge.deleteScreenshot(id);
      if (openId === id) { setOpenId(undefined); setPreview(undefined); }
      await refresh();
    } catch (caught) { setError(errorText(caught)); }
  }
  async function removeAll() {
    setError(undefined);
    try { await bridge.deleteAllScreenshots(); setConfirming(false); setOpenId(undefined); setPreview(undefined); await refresh(); } catch (caught) { setError(errorText(caught)); }
  }

  const totalBytes = shots.reduce((total, shot) => total + shot.bytes, 0);
  return <section className="screenshot-library" aria-labelledby="screenshot-library-title">
    <div className="screenshot-library-head">
      <p className="field-group-title" id="screenshot-library-title">{copy.libraryTitle}</p>
      <small>{shots.length ? copy.librarySummary(shots.length, formatBytes(totalBytes, locale)) : copy.libraryEmpty}</small>
      {shots.length > 0 && (confirming
        ? <span className="screenshot-confirm"><button type="button" className="text-button danger-text" onClick={() => void removeAll()}>{copy.confirmDeleteAll(shots.length)}</button><button type="button" className="text-button" onClick={() => setConfirming(false)}>{copy.cancel}</button></span>
        : <button type="button" className="text-button danger-text" onClick={() => setConfirming(true)}><Trash2 size={14} aria-hidden="true" />{copy.deleteAll}</button>)}
    </div>
    {error && <p className="form-error" role="alert">{error}</p>}
    {shots.map((shot) => {
      const time = formatTime(shot.capturedAt, locale);
      const day = new Intl.DateTimeFormat(locale, { dateStyle: "medium" }).format(new Date(shot.capturedAt));
      return <div className="screenshot-row" key={shot.id}>
        <div className="connector-row">
          <span><strong>{shot.app || "—"}</strong><small>{day} · {time} · {formatBytes(shot.bytes, locale)}</small></span>
          <span className="screenshot-actions">
            <button type="button" className="text-button" aria-expanded={openId === shot.id} onClick={() => void toggle(shot)}>{openId === shot.id ? copy.hide : copy.view}</button>
            <button type="button" className="text-button danger-text" aria-label={`${copy.delete}: ${shot.app} ${time}`} onClick={() => void remove(shot.id)}>{copy.delete}</button>
          </span>
        </div>
        {openId === shot.id && preview && <figure className="screenshot-preview">
          <img src={preview} alt={copy.previewAlt(shot.app, time)} />
          <figcaption><details><summary>{copy.ocrText}</summary><pre>{shot.ocrText || copy.noText}</pre></details></figcaption>
        </figure>}
      </div>;
    })}
  </section>;
}

/** Always-visible notice while screen capture is on, with a pause switch. */
export function ScreenshotIndicator({ settings, experimental }: { settings: SettingsV1; experimental: boolean }) {
  const copy = screenshotCopy(settings.locale);
  const [status, setStatus] = useState<ScreenshotStatusV1>();
  const [busy, setBusy] = useState(false);
  const enabledInSettings = experimental && settings.deepCapture.screenshots.enabled;

  useEffect(() => {
    if (!enabledInSettings) { setStatus(undefined); return; }
    let cancelled = false;
    const load = () => bridge.getScreenshotStatus()
      .then((next) => { if (!cancelled) setStatus(next); })
      .catch((caught) => console.error("Screenshot status unavailable", caught));
    void load();
    // Re-read so a permission granted or revoked in System Settings shows up without a restart.
    const timer = window.setInterval(() => { void load(); }, SCREENSHOT_REFRESH_MS);
    return () => { cancelled = true; window.clearInterval(timer); };
  }, [enabledInSettings, settings.deepCapture.screenshotStorage]);

  if (!enabledInSettings || !status?.enabled) return null;
  const blocked = status.permission !== "granted";

  async function run(action: () => Promise<ScreenshotStatusV1>, failure: string) {
    setBusy(true);
    try { setStatus(await action()); }
    catch (caught) { console.error(failure, caught); }
    finally { setBusy(false); }
  }
  const togglePause = () => run(() => bridge.setScreenshotCapturePaused(!status.paused), "Could not change screenshot pause");
  const authorize = () => run(async () => {
    await bridge.requestScreenOcrPermission();
    return bridge.getScreenshotStatus();
  }, "Could not request screen recording permission");

  if (blocked) {
    const label = status.permission === "required" ? copy.indicatorNoPermission : copy.indicatorUnsupported;
    return <div className="screenshot-indicator is-blocked" role="status">
      <CameraOff size={15} aria-hidden="true" />
      <span>{label}</span>
      {status.permission === "required" && <button type="button" className="text-button" disabled={busy} onClick={() => void authorize()}>{copy.authorize}</button>}
    </div>;
  }

  // The scheduler skips captures outside the work schedule or while tracking is paused;
  // saying "on" then would be false.
  const waiting = !status.paused && status.waiting !== "none";
  const label = status.paused
    ? copy.indicatorPaused
    : status.waiting === "outside-schedule"
      ? copy.indicatorOutsideSchedule(settings.workSchedule.start, settings.workSchedule.end)
      : status.waiting === "tracking-paused"
        ? copy.indicatorTrackingPaused
        : status.mode === "local" ? copy.indicatorLocal : copy.indicatorMemory;
  return <div className={`screenshot-indicator${status.paused || waiting ? " is-paused" : ""}`} role="status">
    {waiting ? <Clock size={15} aria-hidden="true" /> : <Camera size={15} aria-hidden="true" />}
    <span>{label}</span>
    <button type="button" className="text-button" disabled={busy} onClick={() => void togglePause()}>
      {status.paused ? <Play size={14} aria-hidden="true" /> : <Pause size={14} aria-hidden="true" />}
      {status.paused ? copy.resume : copy.pause}
    </button>
  </div>;
}
