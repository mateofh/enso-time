import type { CompanyProfileV1, Locale, WorkAlignmentReason, WorkAlignmentStatus } from "./types";

export type ProfileListField = keyof Pick<CompanyProfileV1, "functions" | "clients" | "projects" | "workApps" | "workDomains" | "otherApps" | "otherDomains">;

interface WorkAlignmentCopy {
  settingsTitle: string;
  settingsHint: string;
  enable: string;
  enableHint: string;
  description: string;
  descriptionPlaceholder: string;
  role: string;
  listHint: string;
  fields: Record<ProfileListField, string>;
  summaryTitle: string;
  summaryHint: string;
  status: Record<WorkAlignmentStatus, string>;
  outsideSchedule: (duration: string) => string;
  emptyProfile: string;
  reason: (reason: WorkAlignmentReason, matched?: string | null) => string;
  badgeLabel: (status: string, reason: string) => string;
}

const es: WorkAlignmentCopy = {
  settingsTitle: "Empresa y rol",
  settingsHint: "Describe qué hace la empresa y cuál es tu función. Ensō Time lo compara con tu actividad en este equipo para distinguir el trabajo de la empresa de otras cosas. Nada sale del equipo.",
  enable: "Distinguir trabajo de la empresa",
  enableHint: "Marca cada bloque como empresa, otra cosa o sin determinar, y muestra por qué.",
  description: "Qué hace la empresa",
  descriptionPlaceholder: "Ej.: estudio de software para empresas de logística",
  role: "Tu rol",
  listHint: "Uno por línea o separados por comas.",
  fields: {
    functions: "Tus funciones",
    clients: "Clientes",
    projects: "Proyectos",
    workApps: "Apps de trabajo",
    workDomains: "Sitios de trabajo",
    otherApps: "Apps que no son de la empresa",
    otherDomains: "Sitios que no son de la empresa",
  },
  summaryTitle: "Empresa u otra cosa",
  summaryHint: "Según tu perfil de empresa",
  status: { company: "Empresa", other: "Otra cosa", undetermined: "Sin determinar" },
  outsideSchedule: (duration) => `${duration} fuera de tu horario`,
  emptyProfile: "Agrega clientes, proyectos, apps o sitios en Ajustes para que haya menos tiempo sin determinar.",
  reason: (reason, matched) => {
    const value = matched ? `: ${matched}` : "";
    switch (reason) {
      case "project": return `Proyecto o cliente${value}`;
      case "work-domain": return `Sitio de trabajo${value}`;
      case "other-domain": return `Sitio fuera de la empresa${value}`;
      case "named-work": return `Menciona${value}`;
      case "function": return `Tu función${value}`;
      case "other-app": return `App fuera de la empresa${value}`;
      case "personal-category": return "Clasificado como personal";
      case "work-app": return `App de trabajo${value}`;
      default: return "Ninguna señal del perfil coincide";
    }
  },
  badgeLabel: (status, reason) => `${status}. ${reason}`,
};

const en: WorkAlignmentCopy = {
  settingsTitle: "Company and role",
  settingsHint: "Describe what the company does and what your role is. Ensō Time compares it with your activity on this computer to tell company work from other things. Nothing leaves this device.",
  enable: "Tell company work apart",
  enableHint: "Marks each block as company, other, or undetermined, and shows why.",
  description: "What the company does",
  descriptionPlaceholder: "E.g. software studio for logistics companies",
  role: "Your role",
  listHint: "One per line or comma-separated.",
  fields: {
    functions: "Your responsibilities",
    clients: "Clients",
    projects: "Projects",
    workApps: "Work apps",
    workDomains: "Work sites",
    otherApps: "Apps outside the company",
    otherDomains: "Sites outside the company",
  },
  summaryTitle: "Company or other",
  summaryHint: "Based on your company profile",
  status: { company: "Company", other: "Other", undetermined: "Undetermined" },
  outsideSchedule: (duration) => `${duration} outside your schedule`,
  emptyProfile: "Add clients, projects, apps, or sites in Settings to leave less time undetermined.",
  reason: (reason, matched) => {
    const value = matched ? `: ${matched}` : "";
    switch (reason) {
      case "project": return `Project or client${value}`;
      case "work-domain": return `Work site${value}`;
      case "other-domain": return `Site outside the company${value}`;
      case "named-work": return `Mentions${value}`;
      case "function": return `Your responsibility${value}`;
      case "other-app": return `App outside the company${value}`;
      case "personal-category": return "Classified as personal";
      case "work-app": return `Work app${value}`;
      default: return "No profile signal matches";
    }
  },
  badgeLabel: (status, reason) => `${status}. ${reason}`,
};

export function workAlignmentCopy(locale: Locale): WorkAlignmentCopy {
  return locale === "en" ? en : es;
}
