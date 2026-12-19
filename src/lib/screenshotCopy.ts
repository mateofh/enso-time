import type { Locale, ScreenshotStorageMode } from "./types";

const es = {
  storage: "Qué hacer con cada captura",
  modes: {
    memory: "Solo leer el texto (la imagen no se guarda)",
    local: "Guardar imagen y texto en este equipo",
    cloud: "Enviar a la nube (destino pendiente)",
  } satisfies Record<ScreenshotStorageMode, string>,
  retention: "Borrar capturas guardadas después de",
  days: (days: number) => (days === 1 ? "1 día" : `${days} días`),
  localWarning: "La imagen se guarda tal cual, con todo lo que haya en la pantalla principal. El texto se guarda redactado: correos, tarjetas, teléfonos y claves. Si la app activa está excluida, no se captura nada; una app excluida que esté visible pero en segundo plano sí sale en la imagen.",
  cloudPending: "Destino en la nube pendiente: ninguna captura sale de este equipo.",
  sourceDetail: (mode: ScreenshotStorageMode, minutes: number) =>
    `Cada ${minutes} min · ${mode === "local" ? "se guardan imagen y texto en este equipo" : "la imagen nunca se guarda"}`,
  libraryTitle: "Capturas guardadas",
  libraryEmpty: "No hay capturas guardadas.",
  librarySummary: (count: number, size: string) => `${count} ${count === 1 ? "captura" : "capturas"} · ${size}`,
  view: "Ver",
  hide: "Ocultar",
  delete: "Borrar",
  deleteAll: "Borrar todas",
  confirmDeleteAll: (count: number) => `Confirmar: borrar ${count} ${count === 1 ? "captura" : "capturas"}`,
  cancel: "Cancelar",
  ocrText: "Texto leído (redactado)",
  noText: "Sin texto reconocido.",
  previewAlt: (app: string, time: string) => `Captura de ${app} a las ${time}`,
  indicatorLocal: "Capturas de pantalla activas · se guardan en este equipo",
  indicatorMemory: "Capturas de pantalla activas · solo se lee el texto",
  indicatorPaused: "Capturas de pantalla en pausa",
  indicatorNoPermission: "Capturas detenidas · falta el permiso de grabación de pantalla de macOS",
  indicatorUnsupported: "Capturas detenidas · este sistema no permite capturar la pantalla",
  indicatorOutsideSchedule: (start: string, end: string) => `Capturas en espera · fuera de tu horario (${start}–${end})`,
  indicatorTrackingPaused: "Capturas en espera · el registro está en pausa",
  pause: "Pausar capturas",
  resume: "Reanudar capturas",
  authorize: "Autorizar grabación de pantalla",
};

type ScreenshotCopy = typeof es;

const en: ScreenshotCopy = {
  storage: "What to do with each capture",
  modes: {
    memory: "Read the text only (the image is not kept)",
    local: "Keep image and text on this computer",
    cloud: "Send to the cloud (destination pending)",
  },
  retention: "Delete kept captures after",
  days: (days) => (days === 1 ? "1 day" : `${days} days`),
  localWarning: "The image is kept as is, with everything on the main display. The text is kept redacted: emails, cards, phone numbers and keys. Nothing is captured while an excluded app is active; an excluded app that is visible in the background does appear in the image.",
  cloudPending: "Cloud destination pending: no capture leaves this computer.",
  sourceDetail: (mode, minutes) =>
    `Every ${minutes} min · ${mode === "local" ? "image and text are kept on this computer" : "the image is never kept"}`,
  libraryTitle: "Kept captures",
  libraryEmpty: "No captures kept.",
  librarySummary: (count, size) => `${count} ${count === 1 ? "capture" : "captures"} · ${size}`,
  view: "View",
  hide: "Hide",
  delete: "Delete",
  deleteAll: "Delete all",
  confirmDeleteAll: (count) => `Confirm: delete ${count} ${count === 1 ? "capture" : "captures"}`,
  cancel: "Cancel",
  ocrText: "Text read (redacted)",
  noText: "No text recognized.",
  previewAlt: (app, time) => `Capture of ${app} at ${time}`,
  indicatorLocal: "Screen captures on · kept on this computer",
  indicatorMemory: "Screen captures on · text read only",
  indicatorPaused: "Screen captures paused",
  indicatorNoPermission: "Captures stopped · macOS Screen Recording permission is missing",
  indicatorUnsupported: "Captures stopped · this system can't capture the screen",
  indicatorOutsideSchedule: (start: string, end: string) => `Captures waiting · outside your work hours (${start}–${end})`,
  indicatorTrackingPaused: "Captures waiting · tracking is paused",
  pause: "Pause captures",
  resume: "Resume captures",
  authorize: "Allow screen recording",
};

export function screenshotCopy(locale: Locale): ScreenshotCopy {
  return locale === "en" ? en : es;
}

export function formatBytes(bytes: number, locale: Locale): string {
  const units = ["B", "KB", "MB", "GB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const digits = unit === 0 || value >= 10 ? 0 : 1;
  return `${new Intl.NumberFormat(locale, { maximumFractionDigits: digits }).format(value)} ${units[unit]}`;
}
