//! Local, rule-based detection of what a person does and decides in each app.
//!
//! The rules live in `src/lib/actionRules.json`, shared with the browser
//! preview, so both sides detect exactly the same things. Every detection
//! names the phrase and the source it came from. Matches found only in screen
//! text, and every match of a rule's `cues` (page names, buttons, imperatives
//! such as «Aprobar» or «Re:»), are marked `possible`: seeing them does not
//! mean the person acted.

use crate::intelligence::ContextObservationV2;
use crate::models::TimelineBlockV1;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

const RULES_JSON: &str = include_str!("../../src/lib/actionRules.json");

#[derive(Debug, Clone, Deserialize)]
struct RuleFile {
    rules: Vec<ActionRule>,
}

#[derive(Debug, Clone, Deserialize)]
struct ActionRule {
    id: String,
    kind: String,
    /// Completed forms: `observed` when found in a title or connector text.
    phrases: Vec<String>,
    /// Page names, buttons and imperatives: always `possible`.
    #[serde(default)]
    cues: Vec<String>,
    apps: Vec<String>,
    domains: Vec<String>,
}

static RULES: LazyLock<Vec<ActionRule>> = LazyLock::new(|| {
    serde_json::from_str::<RuleFile>(RULES_JSON)
        .expect("built-in action rules are valid")
        .rules
});

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DetectedActionV1 {
    pub rule_id: String,
    /// `action` or `decision`.
    pub kind: String,
    /// `observed` (title, connector or app context) or `possible` (screen text only).
    pub confidence: String,
    /// `context`, `title`, `browser`, `editor`, `shell`, `screen-terms` or `screen-text`.
    pub source: String,
    /// The normalized phrase, app or site that triggered the rule.
    pub evidence: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockActionsV1 {
    pub block_id: String,
    pub app: String,
    pub actions: Vec<DetectedActionV1>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ActionCountV1 {
    pub rule_id: String,
    pub kind: String,
    pub blocks: usize,
    /// Blocks where the detection was `observed`, not only `possible`.
    pub observed_blocks: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppActionsV1 {
    pub app: String,
    pub actions: Vec<ActionCountV1>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionsReportV1 {
    pub enabled: bool,
    pub blocks: Vec<BlockActionsV1>,
    pub apps: Vec<AppActionsV1>,
    /// Observed actions and decisions; `possible` ones are counted apart.
    pub action_count: usize,
    pub decision_count: usize,
    pub possible_count: usize,
}

/// Text from a kept screenshot (phase 2, `local` mode).
pub struct CaptureText<'a> {
    pub captured_at: &'a str,
    pub app: &'a str,
    pub text: &'a str,
}

/// Lowercase, fold common Latin accents and keep `[a-z0-9]` words. Mirrored in
/// `src/lib/actions.ts`; keep both identical.
pub fn words(value: &str) -> Vec<String> {
    let folded: String = value
        .chars()
        .flat_map(char::to_lowercase)
        .map(|character| match character {
            'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            other => other,
        })
        .collect();
    folded
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

fn contains_sequence(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn domain_matches(host: &str, domain: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    host == domain || host.ends_with(&format!(".{domain}"))
}

struct Source {
    name: &'static str,
    words: Vec<String>,
    /// Unordered OCR terms: only single-word phrases may match them.
    single_words_only: bool,
    possible: bool,
}

fn within(moment: &str, start: DateTime<Utc>, end: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(moment)
        .map(|value| {
            let value = value.with_timezone(&Utc);
            value >= start && value <= end
        })
        .unwrap_or(false)
}

fn sources_for(
    block: &TimelineBlockV1,
    observations: &[ContextObservationV2],
    captures: &[CaptureText<'_>],
) -> Vec<Source> {
    let mut sources = Vec::new();
    if let Some(title) = &block.title {
        sources.push(Source {
            name: "title",
            words: words(title),
            single_words_only: false,
            possible: false,
        });
    }
    let (Ok(start), Ok(end)) = (
        DateTime::parse_from_rfc3339(&block.start),
        DateTime::parse_from_rfc3339(&block.end),
    ) else {
        return sources;
    };
    let (start, end) = (start.with_timezone(&Utc), end.with_timezone(&Utc));
    for observation in observations
        .iter()
        .filter(|item| within(&item.observed_at, start, end))
    {
        let belongs = match observation.source.as_str() {
            "browser" => {
                block.context_domain.is_some() && observation.domain == block.context_domain
            }
            "editor" | "shell" => {
                block.context_project.is_some() && observation.project == block.context_project
            }
            "screenshot" => observation.app.as_deref() == Some(block.app.as_str()),
            _ => false,
        };
        if !belongs {
            continue;
        }
        if observation.source == "screenshot" {
            sources.push(Source {
                name: "screen-terms",
                words: observation
                    .ocr_terms
                    .iter()
                    .flat_map(|term| words(term))
                    .collect(),
                single_words_only: true,
                possible: true,
            });
            continue;
        }
        let name = match observation.source.as_str() {
            "browser" => "browser",
            "editor" => "editor",
            _ => "shell",
        };
        for text in [&observation.title, &observation.text_excerpt]
            .into_iter()
            .flatten()
        {
            sources.push(Source {
                name,
                words: words(text),
                single_words_only: false,
                possible: false,
            });
        }
    }
    for capture in captures
        .iter()
        .filter(|item| item.app == block.app && within(item.captured_at, start, end))
    {
        sources.push(Source {
            name: "screen-text",
            words: words(capture.text),
            single_words_only: false,
            possible: true,
        });
    }
    sources
}

fn context_evidence(rule: &ActionRule, block: &TimelineBlockV1) -> Option<String> {
    let app_words = words(&block.app);
    if let Some(app) = rule
        .apps
        .iter()
        .find(|app| contains_sequence(&app_words, &words(app)))
    {
        return Some(app.clone());
    }
    let host = block.context_domain.as_deref()?;
    rule.domains
        .iter()
        .find(|domain| domain_matches(host, domain))
        .cloned()
}

fn detect(
    rule: &ActionRule,
    block: &TimelineBlockV1,
    sources: &[Source],
) -> Option<DetectedActionV1> {
    let needs_context = !rule.apps.is_empty() || !rule.domains.is_empty();
    let context = context_evidence(rule, block);
    if needs_context && context.is_none() {
        return None;
    }
    let found = |confidence: &str, source: &str, evidence: String| DetectedActionV1 {
        rule_id: rule.id.clone(),
        kind: rule.kind.clone(),
        confidence: confidence.into(),
        source: source.into(),
        evidence,
    };
    if rule.phrases.is_empty() && rule.cues.is_empty() {
        return context.map(|evidence| found("observed", "context", evidence));
    }
    let wording = rule
        .phrases
        .iter()
        .map(|phrase| (phrase, false))
        .chain(rule.cues.iter().map(|cue| (cue, true)));
    let mut possible = None;
    for (phrase, is_cue) in wording {
        let phrase_words = words(phrase);
        for source in sources {
            if source.single_words_only && phrase_words.len() != 1 {
                continue;
            }
            if !contains_sequence(&source.words, &phrase_words) {
                continue;
            }
            let evidence = phrase_words.join(" ");
            if !source.possible && !is_cue {
                return Some(found("observed", source.name, evidence));
            }
            possible.get_or_insert_with(|| found("possible", source.name, evidence));
        }
    }
    possible
}

fn is_away(block: &TimelineBlockV1) -> bool {
    block.category == "break"
}

pub fn infer(
    blocks: &[TimelineBlockV1],
    observations: &[ContextObservationV2],
    captures: &[CaptureText<'_>],
) -> ActionsReportV1 {
    let mut report = ActionsReportV1 {
        enabled: true,
        ..ActionsReportV1::default()
    };
    // app -> rule id -> (kind, blocks, observed blocks)
    let mut per_app: BTreeMap<String, HashMap<String, (String, usize, usize)>> = BTreeMap::new();
    for block in blocks.iter().filter(|block| !is_away(block)) {
        let sources = sources_for(block, observations, captures);
        let mut actions: Vec<DetectedActionV1> = Vec::new();
        for rule in RULES.iter() {
            let Some(detected) = detect(rule, block, &sources) else {
                continue;
            };
            match actions
                .iter_mut()
                .find(|item| item.rule_id == detected.rule_id)
            {
                Some(existing)
                    if existing.confidence == "possible" && detected.confidence == "observed" =>
                {
                    *existing = detected;
                }
                Some(_) => {}
                None => actions.push(detected),
            }
        }
        if actions.is_empty() {
            continue;
        }
        let counts = per_app.entry(block.app.clone()).or_default();
        for action in &actions {
            let observed = action.confidence == "observed";
            let entry = counts
                .entry(action.rule_id.clone())
                .or_insert_with(|| (action.kind.clone(), 0, 0));
            entry.1 += 1;
            entry.2 += usize::from(observed);
            match (observed, action.kind.as_str()) {
                (false, _) => report.possible_count += 1,
                (true, "decision") => report.decision_count += 1,
                (true, _) => report.action_count += 1,
            }
        }
        // Decisions first: they are the rarer, more telling signal.
        actions.sort_by_key(|action| action.kind != "decision");
        report.blocks.push(BlockActionsV1 {
            block_id: block.id.clone(),
            app: block.app.clone(),
            actions,
        });
    }
    report.apps = per_app
        .into_iter()
        .map(|(app, counts)| {
            let mut actions: Vec<ActionCountV1> = counts
                .into_iter()
                .map(|(rule_id, (kind, blocks, observed_blocks))| ActionCountV1 {
                    rule_id,
                    kind,
                    blocks,
                    observed_blocks,
                })
                .collect();
            actions.sort_by(|left, right| {
                (
                    left.kind != "decision",
                    std::cmp::Reverse(left.blocks),
                    &left.rule_id,
                )
                    .cmp(&(
                        right.kind != "decision",
                        std::cmp::Reverse(right.blocks),
                        &right.rule_id,
                    ))
            });
            AppActionsV1 { app, actions }
        })
        .collect();
    report.apps.sort_by_key(|app| {
        std::cmp::Reverse(
            app.actions
                .iter()
                .map(|action| action.blocks)
                .sum::<usize>(),
        )
    });
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(id: &str, app: &str, title: Option<&str>) -> TimelineBlockV1 {
        TimelineBlockV1 {
            id: id.into(),
            start: "2026-03-02T15:00:00Z".into(),
            end: "2026-03-02T15:15:00Z".into(),
            duration_seconds: 900,
            app: app.into(),
            title: title.map(str::to_string),
            activity_label: None,
            category: "admin".into(),
            confidence: 1.0,
            afk: false,
            source: "window".into(),
            check_in_id: None,
            classification_source: "rule".into(),
            rule_id: None,
            correctable: true,
            context_domain: None,
            context_project: None,
            case_refs: Vec::new(),
        }
    }

    fn observation(source: &str, at: &str) -> ContextObservationV2 {
        ContextObservationV2 {
            schema_version: 2,
            id: format!("{source}-{at}"),
            source: source.into(),
            observed_at: at.into(),
            duration_seconds: 60,
            app: None,
            title: None,
            domain: None,
            project: None,
            repository: None,
            branch: None,
            file_type: None,
            text_excerpt: None,
            ocr_terms: Vec::new(),
            sensitivity: "normal".into(),
            client_id: None,
            created_at: at.into(),
        }
    }

    fn rule_ids(report: &ActionsReportV1, block_id: &str) -> Vec<String> {
        report
            .blocks
            .iter()
            .find(|item| item.block_id == block_id)
            .map(|item| {
                item.actions
                    .iter()
                    .map(|action| action.rule_id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn rules_file_parses_and_every_rule_is_well_formed() {
        assert!(RULES.len() >= 20);
        for rule in RULES.iter() {
            assert!(
                matches!(rule.kind.as_str(), "action" | "decision"),
                "{}",
                rule.id
            );
            assert!(
                !rule.phrases.is_empty()
                    || !rule.cues.is_empty()
                    || !rule.apps.is_empty()
                    || !rule.domains.is_empty(),
                "{} can never fire",
                rule.id
            );
            for phrase in rule.phrases.iter().chain(&rule.cues).chain(&rule.apps) {
                assert!(!words(phrase).is_empty(), "{} has an empty phrase", rule.id);
            }
        }
    }

    #[test]
    fn words_fold_case_and_accents() {
        assert_eq!(
            words("Aprobación: ¡Publicar AHORA!"),
            vec!["aprobacion", "publicar", "ahora"]
        );
    }

    #[test]
    fn phrases_match_whole_words_only() {
        let report = infer(&[block("a", "Safari", Some("Disapproved items"))], &[], &[]);
        assert!(
            rule_ids(&report, "a").is_empty(),
            "\"approved\" inside another word must not match"
        );
    }

    #[test]
    fn title_decisions_are_observed() {
        let report = infer(
            &[block(
                "a",
                "Safari",
                Some("Pull request #12 merged · Portal Rutas"),
            )],
            &[],
            &[],
        );
        let block = &report.blocks[0];
        assert_eq!(
            block.actions[0].rule_id, "decision.merge",
            "decisions come first"
        );
        assert_eq!(block.actions[0].confidence, "observed");
        assert_eq!(block.actions[0].source, "title");
        assert!(rule_ids(&report, "a").contains(&"code.review".to_string()));
        assert_eq!((report.decision_count, report.action_count), (1, 1));
    }

    #[test]
    fn context_rules_need_their_app_or_site() {
        let mut meet = block("meet", "Google Chrome", Some("Reunión semanal"));
        meet.context_domain = Some("meet.google.com".into());
        let report = infer(
            &[
                meet,
                block("zoom", "zoom.us", None),
                block("other", "Preview", Some("Re: plan")),
            ],
            &[],
            &[],
        );
        assert_eq!(rule_ids(&report, "meet"), vec!["meeting.attend"]);
        assert_eq!(rule_ids(&report, "zoom"), vec!["meeting.attend"]);
        assert!(
            rule_ids(&report, "other").is_empty(),
            "an email phrase outside an email app is ignored"
        );
    }

    #[test]
    fn email_reply_in_a_mail_site_via_browser_connector() {
        let mut gmail = block("mail", "Google Chrome", None);
        gmail.context_domain = Some("mail.google.com".into());
        let mut tab = observation("browser", "2026-03-02T15:05:00Z");
        tab.domain = Some("mail.google.com".into());
        tab.title = Some("Re: Ruta norte - equipo@example.com - Gmail".into());
        let mut other_site = observation("browser", "2026-03-02T15:06:00Z");
        other_site.domain = Some("videos.example.net".into());
        other_site.title = Some("Aprobado".into());

        let report = infer(&[gmail], &[tab, other_site], &[]);

        let actions = &report.blocks[0].actions;
        assert_eq!(
            actions.len(),
            1,
            "the other site's title does not belong to this block"
        );
        assert_eq!(
            (actions[0].rule_id.as_str(), actions[0].source.as_str()),
            ("email.reply", "browser")
        );
        assert_eq!(
            actions[0].confidence, "possible",
            "opening a «Re:» thread is not proof of replying"
        );
    }

    #[test]
    fn screen_text_only_yields_possible_and_must_be_the_same_app_and_time() {
        let blocks = [block("sheet", "Excel", None)];
        let captures = [
            CaptureText {
                captured_at: "2026-03-02T15:10:00Z",
                app: "Excel",
                text: "Aprobar pago\nCancelar",
            },
            CaptureText {
                captured_at: "2026-03-02T15:10:00Z",
                app: "Slack",
                text: "Firmar documento",
            },
            CaptureText {
                captured_at: "2026-03-02T18:00:00Z",
                app: "Excel",
                text: "Publicar",
            },
        ];
        let report = infer(&blocks, &[], &captures);
        let ids = rule_ids(&report, "sheet");
        assert!(ids.contains(&"decision.pay".to_string()));
        assert!(ids.contains(&"decision.approve".to_string()));
        assert!(!ids.contains(&"decision.sign".to_string()), "other app");
        assert!(
            !ids.contains(&"decision.publish".to_string()),
            "outside the block"
        );
        let pay = report.blocks[0]
            .actions
            .iter()
            .find(|item| item.rule_id == "decision.pay")
            .unwrap();
        assert_eq!(
            (pay.confidence.as_str(), pay.source.as_str()),
            ("possible", "screen-text")
        );
        assert_eq!(
            report.decision_count, 0,
            "possible decisions are not counted as decisions"
        );
        assert_eq!(report.possible_count, 2);
        let pay_count = report.apps[0]
            .actions
            .iter()
            .find(|item| item.rule_id == "decision.pay")
            .unwrap();
        assert_eq!((pay_count.blocks, pay_count.observed_blocks), (1, 0));
    }

    #[test]
    fn ocr_terms_only_match_single_word_phrases() {
        let mut terms = observation("screenshot", "2026-03-02T15:10:00Z");
        terms.app = Some("Excel".into());
        terms.ocr_terms = vec!["confirmar".into(), "pago".into(), "rechazado".into()];
        let report = infer(&[block("sheet", "Excel", None)], &[terms], &[]);
        let ids = rule_ids(&report, "sheet");
        assert!(ids.contains(&"decision.reject".to_string()));
        assert!(
            !ids.contains(&"decision.pay".to_string()),
            "\"confirmar pago\" needs word order"
        );
    }

    #[test]
    fn observed_beats_possible_for_the_same_rule() {
        let captures = [CaptureText {
            captured_at: "2026-03-02T15:10:00Z",
            app: "Safari",
            text: "Approve",
        }];
        let report = infer(
            &[block("a", "Safari", Some("Request approved"))],
            &[],
            &captures,
        );
        let approve = &report.blocks[0].actions[0];
        assert_eq!(
            (approve.rule_id.as_str(), approve.confidence.as_str()),
            ("decision.approve", "observed")
        );
    }

    #[test]
    fn breaks_are_skipped_and_apps_are_summarized() {
        let mut pause = block("pause", "Slack", None);
        pause.category = "break".into();
        let report = infer(
            &[
                block("s1", "Slack", None),
                block("s2", "Slack", Some("Asignado a Ana")),
                pause,
                block("code", "Visual Studio Code", None),
            ],
            &[],
            &[],
        );
        assert!(rule_ids(&report, "pause").is_empty());
        let slack = report.apps.iter().find(|app| app.app == "Slack").unwrap();
        assert_eq!(
            slack.actions[0],
            ActionCountV1 {
                rule_id: "decision.assign".into(),
                kind: "decision".into(),
                blocks: 1,
                observed_blocks: 1,
            }
        );
        assert_eq!(
            slack.actions[1].blocks, 2,
            "chat.message in both Slack blocks"
        );
        assert_eq!(report.apps[0].app, "Slack", "busiest app first");
        assert_eq!(rule_ids(&report, "code"), vec!["code.edit"]);
    }

    #[test]
    fn analysis_is_off_by_default_and_cloud_is_refused() {
        let defaults = crate::models::SettingsV1::default();
        assert!(!defaults.action_analysis.enabled);
        assert_eq!(defaults.action_analysis.location, "local");

        let mut value = serde_json::to_value(&defaults).unwrap();
        value.as_object_mut().unwrap().remove("actionAnalysis");
        let loaded: crate::models::SettingsV1 = serde_json::from_value(value).unwrap();
        assert!(!loaded.action_analysis.enabled && loaded.validate().is_ok());

        let mut cloud = defaults.clone();
        cloud.action_analysis.location = "cloud".into();
        assert!(cloud.validate().unwrap_err().contains("nube"));
        cloud.action_analysis.location = "elsewhere".into();
        assert!(cloud.validate().is_err());
    }

    #[test]
    fn page_names_and_buttons_in_titles_are_only_possible() {
        let report = infer(
            &[
                block("page", "Safari", Some("Approve expense report")),
                block("done", "Safari", Some("Expense report approved")),
            ],
            &[],
            &[],
        );
        let page = &report
            .blocks
            .iter()
            .find(|item| item.block_id == "page")
            .unwrap()
            .actions[0];
        assert_eq!(
            (page.rule_id.as_str(), page.confidence.as_str()),
            ("decision.approve", "possible")
        );
        let done = &report
            .blocks
            .iter()
            .find(|item| item.block_id == "done")
            .unwrap()
            .actions[0];
        assert_eq!(done.confidence, "observed");
        assert_eq!((report.decision_count, report.possible_count), (1, 1));
    }
}
