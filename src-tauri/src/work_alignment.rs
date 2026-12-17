//! Tells company work from other work, block by block, on this device only.
//!
//! Nothing here captures new data: it compares timeline blocks that already exist with
//! the company profile (what the company does, its clients, projects, apps and sites)
//! and the person's role functions. Every verdict carries the reason and the value that
//! matched, so the person can see why a block was marked and correct the profile.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::models::{CheckInV1, CompanyProfileV1, TimelineBlockV1};
use crate::process_context::{
    accepts_browser_context, app_identity, domain_matches, is_lock_screen,
};

pub const STATUS_COMPANY: &str = "company";
pub const STATUS_OTHER: &str = "other";
pub const STATUS_UNDETERMINED: &str = "undetermined";

/// Shorter terms ("ana", "ops") match inside unrelated words; ignore them.
const MIN_TERM_CHARS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkAlignmentVerdictV1 {
    pub block_id: String,
    pub status: String,
    /// Stable code for the rule that decided: the UI translates it.
    pub reason: String,
    /// The profile value that matched, when there is one.
    pub matched: Option<String>,
    pub outside_schedule: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkAlignmentReportV1 {
    pub enabled: bool,
    pub company_seconds: i64,
    pub other_seconds: i64,
    pub undetermined_seconds: i64,
    /// Seconds of any status that started outside the work schedule.
    pub outside_schedule_seconds: i64,
    pub verdicts: Vec<WorkAlignmentVerdictV1>,
}

struct Decision {
    status: &'static str,
    reason: &'static str,
    matched: Option<String>,
}

impl Decision {
    fn new(status: &'static str, reason: &'static str, matched: Option<&str>) -> Self {
        Self {
            status,
            reason,
            matched: matched.map(str::to_string),
        }
    }
}

/// Lowercase letters and digits only, so "Acme-Portal", "acme portal" and "ACME_PORTAL"
/// compare equal.
fn compact(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|character| character.is_alphanumeric())
        .collect()
}

/// The first profile term contained in `text`, ignoring terms too short to be specific.
fn term_in<'a>(text: &str, terms: &'a [String]) -> Option<&'a str> {
    let text = compact(text);
    if text.is_empty() {
        return None;
    }
    terms.iter().map(String::as_str).find(|term| {
        let term = compact(term);
        term.chars().count() >= MIN_TERM_CHARS && text.contains(&term)
    })
}

/// A function phrase that contains the activity label, or is contained in it.
fn function_for_label<'a>(label: &str, functions: &'a [String]) -> Option<&'a str> {
    let label = compact(label);
    if label.chars().count() < MIN_TERM_CHARS {
        return None;
    }
    functions.iter().map(String::as_str).find(|function| {
        let function = compact(function);
        function.chars().count() >= MIN_TERM_CHARS
            && (function.contains(&label) || label.contains(&function))
    })
}

fn domain_in<'a>(domain: &str, domains: &'a [String]) -> Option<&'a str> {
    domains
        .iter()
        .map(String::as_str)
        .find(|rule| domain_matches(domain, rule))
}

fn app_in<'a>(app: &str, apps: &'a [String]) -> Option<&'a str> {
    let identity = app_identity(app);
    if identity.is_empty() {
        return None;
    }
    apps.iter()
        .map(String::as_str)
        .find(|candidate| app_identity(candidate) == identity)
}

/// A browser or chat app is used for everything, so listing it as a company app says
/// nothing about one block.
fn is_general_purpose(app: &str) -> bool {
    accepts_browser_context(app) || crate::activitywatch::is_browser(&app_identity(app))
}

/// Away and lock-screen time is left out of the totals unless the person answered a
/// check-in for it (a meeting away from the keyboard is still work). Breaks always are.
fn is_away(block: &TimelineBlockV1, answered: &HashSet<&str>) -> bool {
    let explained = block
        .check_in_id
        .as_deref()
        .is_some_and(|id| answered.contains(id));
    block.category == "break" || (!explained && (block.afk || is_lock_screen(&block.app)))
}

fn decide(
    block: &TimelineBlockV1,
    profile: &CompanyProfileV1,
    check_in_project: Option<&str>,
) -> Decision {
    let named_work: Vec<String> = profile
        .clients
        .iter()
        .chain(profile.projects.iter())
        .cloned()
        .collect();

    for project in [block.context_project.as_deref(), check_in_project]
        .into_iter()
        .flatten()
    {
        if let Some(term) = term_in(project, &named_work) {
            return Decision::new(STATUS_COMPANY, "project", Some(term));
        }
    }
    if let Some(domain) = block.context_domain.as_deref() {
        if let Some(rule) = domain_in(domain, &profile.other_domains) {
            return Decision::new(STATUS_OTHER, "other-domain", Some(rule));
        }
        if let Some(rule) = domain_in(domain, &profile.work_domains) {
            return Decision::new(STATUS_COMPANY, "work-domain", Some(rule));
        }
    }
    for text in [block.activity_label.as_deref(), block.title.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(term) = term_in(text, &named_work) {
            return Decision::new(STATUS_COMPANY, "named-work", Some(term));
        }
    }
    if let Some(function) = block
        .activity_label
        .as_deref()
        .and_then(|label| function_for_label(label, &profile.functions))
    {
        return Decision::new(STATUS_COMPANY, "function", Some(function));
    }
    if let Some(app) = app_in(&block.app, &profile.other_apps) {
        return Decision::new(STATUS_OTHER, "other-app", Some(app));
    }
    if block.category == "personal" {
        return Decision::new(STATUS_OTHER, "personal-category", None);
    }
    if !is_general_purpose(&block.app) {
        if let Some(app) = app_in(&block.app, &profile.work_apps) {
            return Decision::new(STATUS_COMPANY, "work-app", Some(app));
        }
    }
    Decision::new(STATUS_UNDETERMINED, "no-signal", None)
}

/// Marks each block as company work, other work or undetermined.
///
/// Returns an empty, disabled report while the profile is off. `inside_schedule` says
/// whether a moment falls inside the person's work schedule.
pub fn align(
    blocks: &[TimelineBlockV1],
    check_ins: &[CheckInV1],
    profile: &CompanyProfileV1,
    inside_schedule: &dyn Fn(DateTime<Utc>) -> bool,
) -> WorkAlignmentReportV1 {
    if !profile.enabled {
        return WorkAlignmentReportV1::default();
    }
    let answered: Vec<&CheckInV1> = check_ins
        .iter()
        .filter(|check_in| check_in.status == "answered")
        .collect();
    let answered_ids: HashSet<&str> = answered
        .iter()
        .map(|check_in| check_in.id.as_str())
        .collect();
    let projects: HashMap<&str, &str> = answered
        .iter()
        .filter_map(|check_in| Some((check_in.id.as_str(), check_in.project.as_deref()?)))
        .collect();

    let mut report = WorkAlignmentReportV1 {
        enabled: true,
        ..WorkAlignmentReportV1::default()
    };
    for block in blocks.iter().filter(|block| !is_away(block, &answered_ids)) {
        let check_in_project = block
            .check_in_id
            .as_deref()
            .and_then(|id| projects.get(id).copied());
        let decision = decide(block, profile, check_in_project);
        let seconds = block.duration_seconds.max(0);
        match decision.status {
            STATUS_COMPANY => report.company_seconds += seconds,
            STATUS_OTHER => report.other_seconds += seconds,
            _ => report.undetermined_seconds += seconds,
        }
        let outside_schedule = DateTime::parse_from_rfc3339(&block.start)
            .map(|start| !inside_schedule(start.with_timezone(&Utc)))
            .unwrap_or(false);
        if outside_schedule {
            report.outside_schedule_seconds += seconds;
        }
        report.verdicts.push(WorkAlignmentVerdictV1 {
            block_id: block.id.clone(),
            status: decision.status.into(),
            reason: decision.reason.into(),
            matched: decision.matched,
            outside_schedule,
        });
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SettingsV1;

    fn block(id: &str, app: &str, category: &str) -> TimelineBlockV1 {
        TimelineBlockV1 {
            id: id.into(),
            start: "2026-03-02T15:00:00Z".into(),
            end: "2026-03-02T15:30:00Z".into(),
            duration_seconds: 1_800,
            app: app.into(),
            title: None,
            activity_label: None,
            category: category.into(),
            confidence: 0.9,
            afk: false,
            source: "window".into(),
            check_in_id: None,
            classification_source: "builtin".into(),
            rule_id: None,
            correctable: true,
            context_domain: None,
            context_project: None,
            case_refs: vec![],
        }
    }

    fn profile() -> CompanyProfileV1 {
        CompanyProfileV1 {
            enabled: true,
            company_description: "Estudio de software para logística".into(),
            functions: vec!["Soporte a clientes".into(), "Facturación".into()],
            clients: vec!["Transportes Norte".into()],
            projects: vec!["Portal Rutas".into()],
            work_apps: vec!["Visual Studio Code".into(), "Google Chrome".into()],
            work_domains: vec!["rutas.example.com".into()],
            other_apps: vec!["Steam".into()],
            other_domains: vec!["videos.example.net".into()],
        }
    }

    fn always_inside(_: DateTime<Utc>) -> bool {
        true
    }

    fn only(blocks: &[TimelineBlockV1], check_ins: &[CheckInV1]) -> WorkAlignmentVerdictV1 {
        let report = align(blocks, check_ins, &profile(), &always_inside);
        assert_eq!(report.verdicts.len(), 1);
        report.verdicts[0].clone()
    }

    #[test]
    fn a_disabled_profile_marks_nothing() {
        let mut disabled = profile();
        disabled.enabled = false;
        let report = align(
            &[block("b1", "Steam", "personal")],
            &[],
            &disabled,
            &always_inside,
        );
        assert_eq!(report, WorkAlignmentReportV1::default());
    }

    #[test]
    fn a_connector_project_matching_a_project_is_company_work() {
        let mut item = block("b1", "Terminal", "focus");
        item.context_project = Some("portal-rutas".into());
        let verdict = only(&[item], &[]);
        assert_eq!(verdict.status, STATUS_COMPANY);
        assert_eq!(verdict.reason, "project");
        assert_eq!(verdict.matched.as_deref(), Some("Portal Rutas"));
    }

    fn check_in(id: &str, status: &str, project: &str) -> CheckInV1 {
        CheckInV1 {
            id: id.into(),
            interval_start: "2026-03-02T15:00:00Z".into(),
            interval_end: "2026-03-02T15:30:00Z".into(),
            reason: "ambiguous".into(),
            status: status.into(),
            activity_label: Some("Revisar guías".into()),
            category: Some("admin".into()),
            project: Some(project.into()),
            repetitive: None,
            rules_clear: None,
            created_at: "2026-03-02T15:30:00Z".into(),
            answered_at: None,
        }
    }

    #[test]
    fn the_check_in_project_counts_as_project_evidence() {
        let mut item = block("b1", "Preview", "admin");
        item.check_in_id = Some("c1".into());
        let verdict = only(&[item], &[check_in("c1", "answered", "Transportes Norte")]);
        assert_eq!(verdict.status, STATUS_COMPANY);
        assert_eq!(verdict.reason, "project");
    }

    #[test]
    fn away_time_explained_in_an_answered_check_in_counts() {
        let mut meeting = block("b1", "loginwindow", "meetings");
        meeting.afk = true;
        meeting.check_in_id = Some("c1".into());
        let verdict = only(
            &[meeting.clone()],
            &[check_in("c1", "answered", "Transportes Norte")],
        );
        assert_eq!(verdict.status, STATUS_COMPANY);
        assert_eq!(verdict.reason, "project");

        let pending = align(
            &[meeting],
            &[check_in("c1", "pending", "Transportes Norte")],
            &profile(),
            &always_inside,
        );
        assert!(
            pending.verdicts.is_empty(),
            "an unanswered check-in explains nothing"
        );
    }

    #[test]
    fn work_domains_match_subdomains_and_other_domains_win() {
        let mut work = block("b1", "Google Chrome", "admin");
        work.context_domain = Some("app.rutas.example.com".into());
        assert_eq!(only(&[work], &[]).reason, "work-domain");

        let mut other = block("b2", "Google Chrome", "learning");
        other.context_domain = Some("videos.example.net".into());
        let verdict = only(&[other], &[]);
        assert_eq!(verdict.status, STATUS_OTHER);
        assert_eq!(verdict.reason, "other-domain");
    }

    #[test]
    fn a_browser_listed_as_a_work_app_alone_stays_undetermined() {
        let verdict = only(&[block("b1", "Google Chrome", "admin")], &[]);
        assert_eq!(verdict.status, STATUS_UNDETERMINED);
        assert_eq!(verdict.reason, "no-signal");
    }

    #[test]
    fn a_dedicated_work_app_is_company_work() {
        let verdict = only(&[block("b1", "Visual Studio Code", "focus")], &[]);
        assert_eq!(verdict.status, STATUS_COMPANY);
        assert_eq!(verdict.reason, "work-app");
    }

    #[test]
    fn named_work_and_functions_in_the_label_are_company_work() {
        let mut named = block("b1", "Notion", "creation");
        named.activity_label = Some("Propuesta para Transportes Norte".into());
        assert_eq!(only(&[named], &[]).reason, "named-work");

        let mut function = block("b2", "Mail", "communication");
        function.activity_label = Some("Soporte a clientes".into());
        let verdict = only(&[function], &[]);
        assert_eq!(verdict.reason, "function");
        assert_eq!(verdict.matched.as_deref(), Some("Soporte a clientes"));
    }

    #[test]
    fn personal_category_and_other_apps_are_other_work() {
        assert_eq!(
            only(&[block("b1", "Steam", "focus")], &[]).reason,
            "other-app"
        );
        let verdict = only(&[block("b2", "Photos", "personal")], &[]);
        assert_eq!(verdict.status, STATUS_OTHER);
        assert_eq!(verdict.reason, "personal-category");
    }

    #[test]
    fn short_terms_do_not_match_inside_words() {
        let mut short = profile();
        short.clients = vec!["Ana".into()];
        let mut item = block("b1", "Notion", "creation");
        item.activity_label = Some("Plan semanal".into());
        let report = align(&[item], &[], &short, &always_inside);
        assert_eq!(report.verdicts[0].status, STATUS_UNDETERMINED);
    }

    #[test]
    fn away_time_is_left_out_and_totals_add_up() {
        let mut away = block("b0", "Away", "meetings");
        away.afk = true;
        let blocks = vec![
            away,
            block("b1", "loginwindow", "unknown"),
            block("b2", "Visual Studio Code", "focus"),
            block("b3", "Steam", "focus"),
            block("b4", "Google Chrome", "admin"),
        ];
        let report = align(&blocks, &[], &profile(), &always_inside);
        assert_eq!(report.verdicts.len(), 3);
        assert_eq!(report.company_seconds, 1_800);
        assert_eq!(report.other_seconds, 1_800);
        assert_eq!(report.undetermined_seconds, 1_800);
        assert_eq!(report.outside_schedule_seconds, 0);
    }

    #[test]
    fn time_outside_the_schedule_is_counted_apart_not_as_other_work() {
        let report = align(
            &[block("b1", "Visual Studio Code", "focus")],
            &[],
            &profile(),
            &|_| false,
        );
        assert_eq!(report.verdicts[0].status, STATUS_COMPANY);
        assert!(report.verdicts[0].outside_schedule);
        assert_eq!(report.outside_schedule_seconds, 1_800);
    }

    #[test]
    fn settings_without_a_company_profile_still_load() {
        let mut value = serde_json::to_value(SettingsV1::default()).unwrap();
        value.as_object_mut().unwrap().remove("companyProfile");
        let settings: SettingsV1 = serde_json::from_value(value).unwrap();
        assert!(!settings.company_profile.enabled);
        settings.validate().unwrap();
    }

    #[test]
    fn oversized_or_blank_profile_values_are_rejected() {
        let mut settings = SettingsV1::default();
        settings.company_profile.clients = vec!["   ".into()];
        assert!(settings.validate().is_err());
        settings.company_profile.clients = vec![];
        settings.company_profile.company_description = "x".repeat(2_001);
        assert!(settings.validate().is_err());
    }
}
