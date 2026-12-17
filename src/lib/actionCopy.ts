import type { ActionSource, Locale } from "./types";

const LABELS_ES: Record<string, string> = {
  "email.compose": "Redactó un correo",
  "email.reply": "Respondió un correo",
  "email.sent": "Envió un correo",
  "meeting.attend": "Estuvo en una reunión",
  "chat.message": "Conversó por chat",
  "calendar.schedule": "Agendó un evento",
  "code.edit": "Editó código",
  "code.commit": "Hizo un commit",
  "code.review": "Revisó cambios de código",
  "doc.write": "Escribió un documento",
  "sheet.edit": "Trabajó en una hoja de cálculo",
  "design.edit": "Diseñó",
  "invoice.create": "Creó una factura",
  "ticket.update": "Actualizó un ticket",
  "web.search": "Buscó en la web",
  "decision.approve": "Aprobó",
  "decision.reject": "Rechazó",
  "decision.merge": "Fusionó cambios",
  "decision.pay": "Confirmó un pago",
  "decision.sign": "Firmó un documento",
  "decision.publish": "Publicó",
  "decision.assign": "Asignó trabajo",
  "decision.close": "Cerró o resolvió un caso",
};

const LABELS_EN: Record<string, string> = {
  "email.compose": "Wrote an email",
  "email.reply": "Replied to an email",
  "email.sent": "Sent an email",
  "meeting.attend": "Was in a meeting",
  "chat.message": "Chatted",
  "calendar.schedule": "Scheduled an event",
  "code.edit": "Edited code",
  "code.commit": "Made a commit",
  "code.review": "Reviewed code changes",
  "doc.write": "Wrote a document",
  "sheet.edit": "Worked on a spreadsheet",
  "design.edit": "Designed",
  "invoice.create": "Created an invoice",
  "ticket.update": "Updated a ticket",
  "web.search": "Searched the web",
  "decision.approve": "Approved",
  "decision.reject": "Rejected",
  "decision.merge": "Merged changes",
  "decision.pay": "Confirmed a payment",
  "decision.sign": "Signed a document",
  "decision.publish": "Published",
  "decision.assign": "Assigned work",
  "decision.close": "Closed or resolved a case",
};

const es = {
  labels: LABELS_ES,
  settingsTitle: "Acciones y decisiones",
  settingsIntro: "Detecta en este equipo qué hace la persona en cada app y qué decisiones toma, a partir de títulos, conectores y el texto de las capturas guardadas.",
  enable: "Detectar acciones y decisiones",
  enableHint: "Apagado por defecto. No captura nada nuevo: usa solo lo que la app ya registra.",
  location: "Dónde se analiza",
  locations: { local: "En este equipo", cloud: "En la nube (pendiente)" },
  possibleNote: "Se marca como «posible» lo que solo aparece en el texto de la pantalla y lo que es el nombre de una página o un botón («Aprobar», «Re:»): verlo no significa que la persona lo haya hecho. Aun las formas terminadas («aprobado») describen el estado del elemento, no quién actuó.",
  summaryTitle: "Qué hizo y decidió en cada app",
  summaryHint: (actions: number, decisions: number, possible: number) => `${actions} ${actions === 1 ? "acción" : "acciones"} · ${decisions} ${decisions === 1 ? "decisión" : "decisiones"}${possible ? ` · ${possible} ${possible === 1 ? "posible" : "posibles"}` : ""}`,
  empty: "Todavía no se detectaron acciones hoy.",
  decision: "Decisión",
  action: "Acción",
  possible: "posible",
  blocks: (count: number) => `${count} ${count === 1 ? "bloque" : "bloques"}`,
  more: (count: number) => `+${count}`,
  sources: {
    context: "por la app o el sitio",
    title: "en el título de la ventana",
    browser: "en la pestaña del navegador",
    editor: "en el editor",
    shell: "en la terminal",
    "screen-terms": "en palabras leídas de la pantalla",
    "screen-text": "en el texto de una captura guardada",
  } satisfies Record<ActionSource, string>,
  because: (evidence: string, source: string) => `«${evidence}» ${source}`,
};

type ActionCopy = typeof es;

const en: ActionCopy = {
  labels: LABELS_EN,
  settingsTitle: "Actions and decisions",
  settingsIntro: "Detects on this computer what the person does in each app and which decisions they make, from titles, connectors and the text of kept captures.",
  enable: "Detect actions and decisions",
  enableHint: "Off by default. Captures nothing new: it only uses what the app already records.",
  location: "Where the analysis runs",
  locations: { local: "On this computer", cloud: "In the cloud (pending)" },
  possibleNote: "Marked “possible”: anything found only in screen text, and page names or buttons (“Approve”, “Re:”). Seeing them does not mean the person did it. Even completed forms (“approved”) describe the item's state, not who acted.",
  summaryTitle: "What they did and decided in each app",
  summaryHint: (actions, decisions, possible) => `${actions} ${actions === 1 ? "action" : "actions"} · ${decisions} ${decisions === 1 ? "decision" : "decisions"}${possible ? ` · ${possible} possible` : ""}`,
  empty: "No actions detected yet today.",
  decision: "Decision",
  action: "Action",
  possible: "possible",
  blocks: (count) => `${count} ${count === 1 ? "block" : "blocks"}`,
  more: (count) => `+${count}`,
  sources: {
    context: "from the app or site",
    title: "in the window title",
    browser: "in the browser tab",
    editor: "in the editor",
    shell: "in the terminal",
    "screen-terms": "in words read from the screen",
    "screen-text": "in the text of a kept capture",
  },
  because: (evidence, source) => `“${evidence}” ${source}`,
};

export function actionCopy(locale: Locale): ActionCopy {
  return locale === "en" ? en : es;
}

export function actionLabel(locale: Locale, ruleId: string): string {
  return actionCopy(locale).labels[ruleId] ?? ruleId;
}
