use crate::activitywatch::{completed_interval, ActivityWatchRuntime};
use crate::blueprint::{
    assess_blueprint, draft_from_input, ephemeral_draft, validate_blueprint_locale,
    AutomationBlueprintExportEnvelopeV2, AutomationBlueprintV1, BlueprintConflictV1,
    BlueprintStatusV1, SaveAutomationBlueprintInputV1, BLUEPRINT_EXPORT_SCHEMA_VERSION,
};
use crate::diagnostics::create_diagnostic;
use crate::intelligence::{
    AiConfigurationStatusV1, AiFeedbackInputV1, ContextObservationV2, EvaluationPayloadPreviewV1,
    EvaluationReportV1, EvidenceBundleV1, OpenRouterModelV1,
};
use crate::models::{
    iso_now, parse_utc, ApplyReviewGroupInputV1, CheckInAnswer, CheckInV1,
    ClassificationOverrideV1, ClassificationRuleV1, DiagnosticV1, ExportEnvelope, ReviewGroupV1,
    ReviewOperationV1, RuleImpactV1, RuleSuggestionV1, SessionClassificationInputV1,
    SessionClassificationResultV1, SettingsV1, StudyProgress, TimelineBlockV1, TrackingStatus,
    UndoReviewOperationInputV1, UpdateInfo, WorkflowIntakeV1,
};
use crate::storage::{BlueprintStoreResult, LocalStore};
use chrono::{Datelike, Duration, Timelike, Utc};
use chrono_tz::Tz;
use std::collections::{HashMap, HashSet};
use std::fs::{OpenOptions, Permissions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread::JoinHandle;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_autostart::ManagerExt as AutostartManagerExt;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use url::Url;
use uuid::Uuid;

pub struct AppState {
    pub scheduler: SchedulerHandle,
    pub capture_gate: Arc<CaptureGate>,
    pub store: Arc<LocalStore>,
    pub activity: Arc<ActivityWatchRuntime>,
    pub app_data_dir: PathBuf,
    pub connector_gateway: Arc<crate::connectors::ConnectorGateway>,
}

pub struct CaptureGate {
    access: RwLock<()>,
    exclusive_serial: Mutex<()>,
    tracking_serial: Mutex<()>,
    generation: AtomicU64,
    cancelling: AtomicBool,
    #[cfg(test)]
    exclusive_requests: AtomicU64,
}

pub(crate) struct CaptureOperation<'a> {
    gate: &'a CaptureGate,
    generation: u64,
    _access: RwLockReadGuard<'a, ()>,
}

// Acquire capture access first, then serialize lifecycle/paused-state changes.
// Delete can cancel queued transitions without deadlocking on this mutex.
pub(crate) struct CaptureTransition<'a> {
    _serial: MutexGuard<'a, ()>,
    operation: CaptureOperation<'a>,
}

impl CaptureTransition<'_> {
    pub(crate) fn ensure_current(&self) -> Result<(), String> {
        self.operation.ensure_current()
    }
}

struct CaptureExclusive<'a> {
    gate: &'a CaptureGate,
    activity: &'a ActivityWatchRuntime,
    _access: RwLockWriteGuard<'a, ()>,
    _serial: MutexGuard<'a, ()>,
}

impl CaptureGate {
    pub fn new() -> Self {
        Self {
            access: RwLock::new(()),
            exclusive_serial: Mutex::new(()),
            tracking_serial: Mutex::new(()),
            generation: AtomicU64::new(0),
            cancelling: AtomicBool::new(false),
            #[cfg(test)]
            exclusive_requests: AtomicU64::new(0),
        }
    }

    pub(crate) fn operation(&self) -> Result<CaptureOperation<'_>, String> {
        if self.cancelling.load(Ordering::Acquire) {
            return Err("La captura está cancelándose para una operación exclusiva".into());
        }
        let access = self
            .access
            .read()
            .map_err(|_| "No se pudo coordinar la captura".to_string())?;
        if self.cancelling.load(Ordering::Acquire) {
            return Err("La captura está cancelándose para una operación exclusiva".into());
        }
        Ok(CaptureOperation {
            gate: self,
            generation: self.generation.load(Ordering::Acquire),
            _access: access,
        })
    }

    pub(crate) fn tracking_operation(&self) -> Result<CaptureTransition<'_>, String> {
        let operation = self.operation()?;
        let serial = self
            .tracking_serial
            .lock()
            .map_err(|_| "No se pudo coordinar el seguimiento".to_string())?;
        operation.ensure_current()?;
        Ok(CaptureTransition {
            _serial: serial,
            operation,
        })
    }

    fn cancel_and_wait<'a>(
        &'a self,
        activity: &'a ActivityWatchRuntime,
    ) -> Result<CaptureExclusive<'a>, String> {
        #[cfg(test)]
        self.exclusive_requests.fetch_add(1, Ordering::AcqRel);
        let serial = self
            .exclusive_serial
            .lock()
            .map_err(|_| "No se pudo serializar el borrado privado".to_string())?;
        self.cancelling.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        let _ = activity.cancel_pending_capture();
        let access = match self.access.write() {
            Ok(access) => access,
            Err(_) => {
                activity.resume_pending_capture();
                self.cancelling.store(false, Ordering::Release);
                return Err("No se pudo obtener acceso exclusivo a la captura".into());
            }
        };
        Ok(CaptureExclusive {
            gate: self,
            activity,
            _access: access,
            _serial: serial,
        })
    }

    pub(crate) fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn exclusive_request_count(&self) -> u64 {
        self.exclusive_requests.load(Ordering::Acquire)
    }
}

impl CaptureOperation<'_> {
    pub(crate) fn ensure_current(&self) -> Result<(), String> {
        if self.gate.cancelling.load(Ordering::Acquire)
            || self.gate.generation.load(Ordering::Acquire) != self.generation
        {
            Err("La operación de captura fue cancelada".into())
        } else {
            Ok(())
        }
    }
}

impl Drop for CaptureExclusive<'_> {
    fn drop(&mut self) {
        // Resume while the write lock is still held, then open the gate. This
        // prevents a scheduler reader from slipping through between both steps.
        self.activity.resume_pending_capture();
        self.gate.cancelling.store(false, Ordering::Release);
    }
}

impl CaptureExclusive<'_> {
    fn resume_for_rollback(&mut self) {
        // A failed delete may restore the previous capture state, but it must do
        // so before releasing either the writer gate or the delete serializer.
        self.activity.resume_pending_capture();
    }
}

pub struct SchedulerHandle {
    state: Mutex<SchedulerState>,
}

struct SchedulerState {
    stop_sender: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl SchedulerHandle {
    pub fn shutdown(&self) -> Result<(), String> {
        let (sender, thread) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "No se pudo detener el scheduler".to_string())?;
            (state.stop_sender.take(), state.thread.take())
        };
        if let Some(sender) = sender {
            let _ = sender.send(());
        }
        if let Some(thread) = thread {
            thread
                .join()
                .map_err(|_| "El scheduler terminó de forma inesperada".to_string())?;
        }
        Ok(())
    }
}

impl Drop for SchedulerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Result<SettingsV1, String> {
    state
        .store
        .settings()
        .map(crate::features::effective_settings)
}

#[tauri::command]
pub fn save_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: SettingsV1,
) -> Result<SettingsV1, String> {
    let operation = state.capture_gate.tracking_operation()?;
    let previous = state.store.settings()?;
    let settings = crate::features::effective_settings(settings);
    settings.validate()?;
    configure_autostart(&app, settings.onboarding_completed && settings.autostart)?;
    state.store.save_settings(&settings)?;
    state
        .activity
        .set_excluded_apps(&settings.deep_capture.excluded_apps);
    crate::update_tray_locale(&app, &settings.locale)?;
    if previous.onboarding_completed && !settings.onboarding_completed {
        state.activity.stop_watchers()?;
    } else if !previous.onboarding_completed && settings.onboarding_completed {
        operation.ensure_current()?;
        state
            .activity
            .start_watchers(settings.capture_window_titles)?;
    } else if previous.capture_window_titles != settings.capture_window_titles
        && is_running(&state.store)?
    {
        operation.ensure_current()?;
        if let Err(error) = state
            .activity
            .restart_window_watcher(settings.capture_window_titles)
        {
            // Persisted settings remain correct; surface the capture failure instead of
            // pretending the privacy change was applied to a running process.
            return Err(format!(
                "La configuración se guardó, pero el capturador no pudo reiniciarse: {error}"
            ));
        }
    }
    state.store.prune_checkins(settings.retention_days)?;
    state
        .store
        .prune_classification_overrides(settings.retention_days)?;
    state
        .store
        .prune_context_and_ai_runs(settings.retention_days)?;
    state.activity.prune_activity(settings.retention_days)?;
    Ok(settings)
}

#[tauri::command]
pub fn get_tracking_status(state: State<'_, AppState>) -> Result<TrackingStatus, String> {
    status(&state)
}

#[tauri::command]
pub fn retry_capture(state: State<'_, AppState>) -> Result<TrackingStatus, String> {
    let operation = state.capture_gate.tracking_operation()?;
    if is_running(&state.store)? {
        let settings = state.store.settings()?;
        operation.ensure_current()?;
        state
            .activity
            .retry_watchers(settings.capture_window_titles)?;
    }
    drop(operation);
    status(&state)
}

#[tauri::command]
pub fn request_accessibility_permission(state: State<'_, AppState>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        state.activity.request_accessibility_permission()?;
        let status = std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .status()
            .map_err(|error| format!("No se pudo abrir Accesibilidad: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("Ajustes del Sistema terminó con {status}"))
        }
    }
    #[cfg(not(target_os = "macos"))]
    Err("Accesibilidad sólo está disponible en macOS".into())
}

#[tauri::command]
pub fn get_timeline(
    state: State<'_, AppState>,
    from: String,
    to: String,
) -> Result<Vec<TimelineBlockV1>, String> {
    let from_date = parse_utc(&from)?;
    let to_date = parse_utc(&to)?;
    validate_range(from_date, to_date)?;
    let settings = state.store.settings()?;
    let checkins = state.store.checkins_between(&from, &to)?;
    let rules = state.store.classification_rules()?;
    let overrides = state.store.classification_overrides_between(&from, &to)?;
    let context = crate::intelligence::timeline_context_between(&state.store, &from, &to)?;
    state.activity.timeline_with_context(
        from_date, to_date, &settings, &checkins, &rules, &overrides, &context,
    )
}

/// Company work, other work and undetermined time for the range, block by block. It is
/// computed on this device from data already captured; nothing is sent anywhere.
#[tauri::command]
pub fn get_work_alignment(
    state: State<'_, AppState>,
    from: String,
    to: String,
) -> Result<crate::work_alignment::WorkAlignmentReportV1, String> {
    let settings = state.store.settings()?;
    if !settings.company_profile.enabled {
        return Ok(crate::work_alignment::WorkAlignmentReportV1::default());
    }
    let blocks = timeline_for_review(&state, &from, &to)?;
    let checkins = state.store.checkins_between(&from, &to)?;
    Ok(crate::work_alignment::align(
        &blocks,
        &checkins,
        &settings.company_profile,
        &|moment| inside_work_schedule(&settings, moment),
    ))
}

#[tauri::command]
pub fn list_checkins(state: State<'_, AppState>) -> Result<Vec<CheckInV1>, String> {
    state.store.checkins()
}

#[tauri::command]
pub fn answer_checkin(
    state: State<'_, AppState>,
    answer: CheckInAnswer,
) -> Result<CheckInV1, String> {
    let operation = state.capture_gate.operation()?;
    operation.ensure_current()?;
    state.store.answer_checkin(&answer)
}

#[tauri::command]
pub fn list_classification_rules(
    state: State<'_, AppState>,
) -> Result<Vec<ClassificationRuleV1>, String> {
    state.store.classification_rules()
}

#[tauri::command]
pub fn list_review_groups(
    state: State<'_, AppState>,
    from: String,
    to: String,
) -> Result<Vec<ReviewGroupV1>, String> {
    let blocks = timeline_for_review(&state, &from, &to)?;
    let mut groups: HashMap<String, ReviewGroupV1> = HashMap::new();
    for block in blocks
        .into_iter()
        .filter(|block| block.category == "unknown" && block.correctable)
    {
        let domain = review_domain(&block);
        let title_pattern = if domain.is_some() {
            None
        } else {
            review_title_pattern(&block)
        };
        let normalized_app = crate::activitywatch::normalize_match_text(&block.app);
        let normalized_pattern = title_pattern
            .as_deref()
            .map(crate::activitywatch::normalize_match_text)
            .unwrap_or_default();
        let id = match domain.as_deref() {
            Some(domain) => format!("domain::{domain}"),
            None => format!("{normalized_app}::{normalized_pattern}"),
        };
        let entry = groups.entry(id.clone()).or_insert_with(|| ReviewGroupV1 {
            id,
            app: block.app.clone(),
            title_pattern: title_pattern.clone(),
            sample_title: block.title.clone(),
            sessions: 0,
            duration_seconds: 0,
            first_seen: block.start.clone(),
            last_seen: block.end.clone(),
            browser_fallback: crate::activitywatch::is_browser(&normalized_app)
                && title_pattern.is_none()
                && domain.is_none(),
            domain: domain.clone(),
        });
        entry.sessions += 1;
        entry.duration_seconds += block.duration_seconds;
        if block.start < entry.first_seen {
            entry.first_seen = block.start;
        }
        if block.end > entry.last_seen {
            entry.last_seen = block.end;
        }
    }
    let mut groups = groups.into_values().collect::<Vec<_>>();
    groups.sort_by(|left, right| {
        right
            .duration_seconds
            .cmp(&left.duration_seconds)
            .then_with(|| left.app.cmp(&right.app))
    });
    Ok(groups)
}

#[tauri::command]
pub fn apply_review_group(
    state: State<'_, AppState>,
    mut input: ApplyReviewGroupInputV1,
) -> Result<ReviewOperationV1, String> {
    input.app = input.app.trim().to_string();
    input.title_pattern = input
        .title_pattern
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    input.activity_label = input
        .activity_label
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    input.validate()?;
    let blocks = timeline_for_review(&state, &input.from, &input.to)?;
    let normalized_app = crate::activitywatch::normalize_match_text(&input.app);
    let normalized_pattern = input
        .title_pattern
        .as_deref()
        .map(crate::activitywatch::normalize_match_text);
    let matching = blocks
        .into_iter()
        .filter(|block| block.category == "unknown" && block.correctable)
        .filter(|block| match input.domain.as_deref() {
            Some(domain) => review_domain(block).as_deref() == Some(domain),
            None => {
                review_domain(block).is_none()
                    && crate::activitywatch::normalize_match_text(&block.app) == normalized_app
                    && review_title_pattern(block)
                        .as_deref()
                        .map(crate::activitywatch::normalize_match_text)
                        == normalized_pattern
            }
        })
        .collect::<Vec<_>>();
    if matching.is_empty() {
        return Err("Este grupo ya no contiene sesiones sin clasificar".into());
    }
    let operation_id = Uuid::new_v4().to_string();
    if input.mode == "rule" {
        let now = iso_now();
        let (scope, rule_app) = match input.domain {
            Some(domain) => ("domain", domain),
            None if input.title_pattern.is_some() => ("app-title", input.app),
            None => ("app", input.app),
        };
        let rule = ClassificationRuleV1 {
            id: Uuid::new_v4().to_string(),
            scope: scope.into(),
            app: rule_app,
            title_pattern: input.title_pattern,
            category: input.category,
            activity_label: input.activity_label,
            created_at: now.clone(),
            updated_at: now,
        };
        let rule = state.store.save_classification_rule(&rule)?;
        return Ok(ReviewOperationV1 {
            id: operation_id,
            mode: "rule".into(),
            affected_sessions: matching.len(),
            block_ids: Vec::new(),
            rule_id: Some(rule.id),
        });
    }

    let now = iso_now();
    let overrides = matching
        .iter()
        .map(|block| ClassificationOverrideV1 {
            block_id: block.id.clone(),
            event_start: block.start.clone(),
            event_end: block.end.clone(),
            category: input.category.clone(),
            activity_label: input.activity_label.clone(),
            created_at: now.clone(),
            updated_at: now.clone(),
        })
        .collect::<Vec<_>>();
    state.store.save_classification_overrides(&overrides)?;
    Ok(ReviewOperationV1 {
        id: operation_id,
        mode: "sessions".into(),
        affected_sessions: overrides.len(),
        block_ids: overrides.into_iter().map(|item| item.block_id).collect(),
        rule_id: None,
    })
}

#[tauri::command]
pub fn list_unlabeled_episodes(
    state: State<'_, AppState>,
    from: String,
    to: String,
) -> Result<Vec<crate::models::EpisodeSuggestionV1>, String> {
    let blocks = timeline_for_review(&state, &from, &to)?;
    Ok(episode_suggestions(&blocks))
}

fn episode_suggestions(blocks: &[TimelineBlockV1]) -> Vec<crate::models::EpisodeSuggestionV1> {
    let episodes = crate::episodes::build_episodes(blocks);
    crate::episodes::unlabeled_suggestions(&episodes)
        .into_iter()
        .map(|episode| crate::models::EpisodeSuggestionV1 {
            id: format!(
                "episode-{}",
                episode.block_ids.first().cloned().unwrap_or_default()
            ),
            start: episode.start.to_rfc3339(),
            end: episode.end.to_rfc3339(),
            steps: episode.steps.clone(),
            touch_seconds: episode.touch_seconds,
            block_ids: episode.block_ids.clone(),
        })
        .collect()
}

#[tauri::command]
pub fn label_episode(
    state: State<'_, AppState>,
    mut input: crate::models::LabelEpisodeInputV1,
) -> Result<ReviewOperationV1, String> {
    input.activity_label = input.activity_label.trim().to_string();
    input.validate()?;
    let operation = state.capture_gate.operation()?;
    let blocks = timeline_for_review(&state, &input.from, &input.to)?;
    operation.ensure_current()?;
    label_episode_inner(&state.store, &blocks, &input, &iso_now())
}

fn label_episode_inner(
    store: &LocalStore,
    blocks: &[TimelineBlockV1],
    input: &crate::models::LabelEpisodeInputV1,
    now: &str,
) -> Result<ReviewOperationV1, String> {
    let overrides = episode_overrides(blocks, input, now)?;
    store.save_classification_overrides(&overrides)?;
    Ok(ReviewOperationV1 {
        id: Uuid::new_v4().to_string(),
        mode: "sessions".into(),
        affected_sessions: overrides.len(),
        block_ids: overrides.into_iter().map(|item| item.block_id).collect(),
        rule_id: None,
    })
}

/// Overrides for the episode's blocks that still exist, can be corrected and carry no
/// confirmed classification yet. Already-confirmed blocks (a brief interruption the
/// person classified) are left alone, so labeling and its undo never destroy them.
fn episode_overrides(
    blocks: &[TimelineBlockV1],
    input: &crate::models::LabelEpisodeInputV1,
    now: &str,
) -> Result<Vec<ClassificationOverrideV1>, String> {
    let wanted = input.block_ids.iter().collect::<HashSet<_>>();
    let overrides = blocks
        .iter()
        .filter(|block| block.correctable && wanted.contains(&block.id))
        .filter(|block| {
            !matches!(
                block.classification_source.as_str(),
                "override" | "rule" | "checkin"
            )
        })
        .map(|block| ClassificationOverrideV1 {
            block_id: block.id.clone(),
            event_start: block.start.clone(),
            event_end: block.end.clone(),
            category: input.category.clone(),
            activity_label: Some(input.activity_label.clone()),
            created_at: now.into(),
            updated_at: now.into(),
        })
        .collect::<Vec<_>>();
    if overrides.is_empty() {
        return Err("Este episodio ya no está disponible".into());
    }
    Ok(overrides)
}

#[tauri::command]
pub fn undo_review_operation(
    state: State<'_, AppState>,
    input: UndoReviewOperationInputV1,
) -> Result<(), String> {
    if let Some(rule_id) = input.rule_id {
        if rule_id.is_empty() || rule_id.chars().count() > 128 {
            return Err("La regla no es válida".into());
        }
        state.store.delete_classification_rule(&rule_id)
    } else {
        state
            .store
            .delete_classification_overrides(&input.block_ids)
    }
}

fn timeline_for_review(
    state: &AppState,
    from: &str,
    to: &str,
) -> Result<Vec<TimelineBlockV1>, String> {
    let from_date = parse_utc(from)?;
    let to_date = parse_utc(to)?;
    validate_range(from_date, to_date)?;
    let settings = state.store.settings()?;
    let checkins = state.store.checkins_between(from, to)?;
    let rules = state.store.classification_rules()?;
    let overrides = state.store.classification_overrides_between(from, to)?;
    let context = crate::intelligence::timeline_context_between(&state.store, from, to)?;
    state.activity.timeline_with_context(
        from_date, to_date, &settings, &checkins, &rules, &overrides, &context,
    )
}

/// Browser sessions with connector context are reviewed per domain, across browsers.
fn review_domain(block: &TimelineBlockV1) -> Option<String> {
    block
        .context_domain
        .clone()
        .filter(|_| crate::process_context::accepts_browser_context(&block.app))
        .filter(|domain| crate::models::validate_rule_domain(domain).is_ok())
}

fn review_title_pattern(block: &TimelineBlockV1) -> Option<String> {
    crate::activitywatch::is_browser(&crate::activitywatch::normalize_match_text(&block.app))
        .then(|| {
            block
                .title
                .as_deref()
                .and_then(|title| suggest_title_pattern(title, &block.app))
        })
        .flatten()
}

fn same_rule_key(left: &ClassificationRuleV1, right: &ClassificationRuleV1) -> bool {
    left.scope == right.scope
        && crate::activitywatch::normalize_match_text(&left.app)
            == crate::activitywatch::normalize_match_text(&right.app)
        && left
            .title_pattern
            .as_deref()
            .map(crate::activitywatch::normalize_match_text)
            == right
                .title_pattern
                .as_deref()
                .map(crate::activitywatch::normalize_match_text)
}

#[tauri::command]
pub fn save_session_classification(
    state: State<'_, AppState>,
    input: SessionClassificationInputV1,
) -> Result<SessionClassificationResultV1, String> {
    input.validate()?;
    let current = classification_block(&state, &input.block_id)?;
    if !current.correctable {
        return Err("Esta sesión no admite una corrección manual".into());
    }
    let now = iso_now();
    let item = ClassificationOverrideV1 {
        block_id: current.id.clone(),
        event_start: current.start.clone(),
        event_end: current.end.clone(),
        category: input.category.clone(),
        activity_label: input
            .activity_label
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
        created_at: now.clone(),
        updated_at: now.clone(),
    };
    state.store.save_classification_override(&item)?;
    let block = classification_block(&state, &input.block_id)?;
    let suggestion = suggested_rule(&block, &now)
        .map(|rule| {
            let impact = classification_rule_impact(&state, &rule)?;
            Ok::<_, String>(RuleSuggestionV1 { rule, impact })
        })
        .transpose()?;
    Ok(SessionClassificationResultV1 { block, suggestion })
}

#[tauri::command]
pub fn clear_session_classification(
    state: State<'_, AppState>,
    block_id: String,
) -> Result<TimelineBlockV1, String> {
    state.store.delete_classification_override(&block_id)?;
    if let Some((source_id, _)) = block_id.split_once('@') {
        state.store.delete_classification_override(source_id)?;
    }
    classification_block(&state, &block_id)
}

#[tauri::command]
pub fn preview_classification_rule(
    state: State<'_, AppState>,
    rule: ClassificationRuleV1,
) -> Result<RuleImpactV1, String> {
    rule.validate()?;
    classification_rule_impact(&state, &rule)
}

#[tauri::command]
pub fn save_classification_rule(
    state: State<'_, AppState>,
    mut rule: ClassificationRuleV1,
) -> Result<ClassificationRuleV1, String> {
    let now = iso_now();
    let existing = state
        .store
        .classification_rules()?
        .into_iter()
        .find(|item| item.id == rule.id);
    rule.created_at = existing
        .as_ref()
        .map(|item| item.created_at.clone())
        .unwrap_or_else(|| now.clone());
    rule.updated_at = now;
    rule.app = rule.app.trim().to_string();
    rule.title_pattern = rule
        .title_pattern
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    rule.activity_label = rule
        .activity_label
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if existing.is_none() {
        if let Some(duplicate) = state
            .store
            .classification_rules()?
            .into_iter()
            .find(|item| same_rule_key(item, &rule))
        {
            rule.id = duplicate.id;
            rule.created_at = duplicate.created_at;
        }
    }
    state.store.save_classification_rule(&rule)
}

#[tauri::command]
pub fn delete_classification_rule(state: State<'_, AppState>, id: String) -> Result<(), String> {
    if id.is_empty() || id.chars().count() > 128 {
        return Err("La regla no es válida".into());
    }
    state.store.delete_classification_rule(&id)
}

fn classification_block(state: &AppState, block_id: &str) -> Result<TimelineBlockV1, String> {
    let (start, end) = state.activity.window_event_interval(block_id)?;
    let from = start.to_rfc3339();
    let to = end.to_rfc3339();
    let settings = state.store.settings()?;
    let checkins = state.store.checkins_between(&from, &to)?;
    let rules = state.store.classification_rules()?;
    let overrides = state.store.classification_overrides_between(&from, &to)?;
    let context = crate::intelligence::timeline_context_between(&state.store, &from, &to)?;
    state
        .activity
        .timeline_with_context(
            start, end, &settings, &checkins, &rules, &overrides, &context,
        )?
        .into_iter()
        .find(|block| block.id == block_id)
        .ok_or_else(|| "La sesión ya no está disponible".into())
}

fn suggested_rule(block: &TimelineBlockV1, now: &str) -> Option<ClassificationRuleV1> {
    if let Some(domain) = review_domain(block) {
        return Some(ClassificationRuleV1 {
            id: Uuid::new_v4().to_string(),
            scope: "domain".into(),
            app: domain,
            title_pattern: None,
            category: block.category.clone(),
            activity_label: block.activity_label.clone(),
            created_at: now.into(),
            updated_at: now.into(),
        });
    }
    let normalized_app = crate::activitywatch::normalize_match_text(&block.app);
    let (scope, title_pattern) = if crate::activitywatch::is_browser(&normalized_app) {
        match block
            .title
            .as_deref()
            .and_then(|title| suggest_title_pattern(title, &block.app))
        {
            Some(pattern) => ("app-title", Some(pattern)),
            None => ("app", None),
        }
    } else {
        ("app", None)
    };
    Some(ClassificationRuleV1 {
        id: Uuid::new_v4().to_string(),
        scope: scope.into(),
        app: block.app.clone(),
        title_pattern,
        category: block.category.clone(),
        activity_label: block.activity_label.clone(),
        created_at: now.into(),
        updated_at: now.into(),
    })
}

fn suggest_title_pattern(title: &str, app: &str) -> Option<String> {
    let mut separated = title.trim().to_string();
    for separator in [" — ", " – ", " - ", " | ", " · "] {
        separated = separated.replace(separator, "\u{1f}");
    }
    let normalized_app = crate::activitywatch::normalize_match_text(app);
    let candidate = separated
        .split('\u{1f}')
        .map(str::trim)
        .rev()
        .find(|segment| {
            let normalized = crate::activitywatch::normalize_match_text(segment);
            (3..=80).contains(&segment.chars().count())
                && normalized != normalized_app
                && !crate::activitywatch::is_browser(&normalized)
        })
        .or_else(|| {
            let trimmed = title.trim();
            (3..=80)
                .contains(&trimmed.chars().count())
                .then_some(trimmed)
        })?;
    Some(candidate.to_string())
}

fn classification_rule_impact(
    state: &AppState,
    rule: &ClassificationRuleV1,
) -> Result<RuleImpactV1, String> {
    rule.validate()?;
    let settings = state.store.settings()?;
    let now = Utc::now();
    let start = settings
        .retention_days
        .map(|days| now - Duration::days(i64::from(days)))
        .unwrap_or(chrono::DateTime::<Utc>::UNIX_EPOCH);
    let from = start.to_rfc3339();
    let to = now.to_rfc3339();
    let checkins = state.store.checkins_between(&from, &to)?;
    let overrides = state.store.classification_overrides_between(&from, &to)?;
    let current_rules = state.store.classification_rules()?;
    let context = crate::intelligence::timeline_context_between(&state.store, &from, &to)?;
    let current = state.activity.timeline_with_context(
        start,
        now,
        &settings,
        &checkins,
        &current_rules,
        &overrides,
        &context,
    )?;
    let mut proposed_rules = current_rules
        .into_iter()
        .filter(|item| item.id != rule.id)
        .collect::<Vec<_>>();
    proposed_rules.insert(0, rule.clone());
    let proposed = state.activity.timeline_with_context(
        start,
        now,
        &settings,
        &checkins,
        &proposed_rules,
        &overrides,
        &context,
    )?;
    let current_by_id = current
        .into_iter()
        .map(|block| (block.id.clone(), block))
        .collect::<std::collections::HashMap<_, _>>();
    let changed = proposed.into_iter().filter(|block| {
        block.rule_id.as_deref() == Some(rule.id.as_str())
            && current_by_id.get(&block.id).is_some_and(|current| {
                current.category != block.category
                    || current.activity_label != block.activity_label
                    || current.rule_id != block.rule_id
            })
    });
    let mut sessions = 0;
    let mut duration_seconds = 0;
    for block in changed {
        sessions += 1;
        duration_seconds += block.duration_seconds;
    }
    Ok(RuleImpactV1 {
        sessions,
        duration_seconds,
    })
}

#[tauri::command]
pub fn get_study_progress(state: State<'_, AppState>) -> Result<StudyProgress, String> {
    let settings = state.store.settings()?;
    let started_at = state
        .store
        .get_value("study_started_at")?
        .unwrap_or_else(iso_now);
    let start = parse_utc(&started_at)?;
    let now = Utc::now();
    let selected_days = state
        .store
        .get_value("selected_days")?
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|value| matches!(value, 7 | 14 | 28))
        .unwrap_or(7);
    let checkins = state
        .store
        .checkins_between(&start.to_rfc3339(), &now.to_rfc3339())?;
    let rules = state.store.classification_rules()?;
    let overrides = state
        .store
        .classification_overrides_between(&start.to_rfc3339(), &now.to_rfc3339())?;
    let context = crate::intelligence::timeline_context_between(
        &state.store,
        &start.to_rfc3339(),
        &now.to_rfc3339(),
    )?;
    let timeline = state.activity.timeline_with_context(
        start, now, &settings, &checkins, &rules, &overrides, &context,
    )?;
    let tracked_seconds: i64 = timeline
        .iter()
        .filter(|block| !block.afk)
        .map(|block| block.duration_seconds)
        .sum();
    let answered = checkins
        .iter()
        .filter(|item| item.status == "answered")
        .count();
    let expected_intervals =
        ((tracked_seconds as f64 / 60.0) / f64::from(settings.cadence_minutes)).ceil() as usize;
    let coverage = if expected_intervals == 0 {
        0
    } else {
        ((answered as f64 / expected_intervals as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as i32
    };
    let observed_days =
        ((now - start).num_seconds().max(0) as f64 / 86_400.0).min(f64::from(selected_days));
    Ok(StudyProgress {
        started_at,
        selected_days,
        observed_days,
        tracked_hours: tracked_seconds as f64 / 3600.0,
        answered_check_ins: answered,
        coverage_percent: coverage,
    })
}

#[tauri::command]
pub fn generate_diagnostic(state: State<'_, AppState>, days: u16) -> Result<DiagnosticV1, String> {
    let operation = state.capture_gate.operation()?;
    if !matches!(days, 7 | 14 | 28) {
        return Err("El diagnóstico debe cubrir 7, 14 o 28 días".into());
    }
    state.store.set_value("selected_days", &days.to_string())?;
    let settings = state.store.settings()?;
    let now = Utc::now();
    let requested_start = now - Duration::days(i64::from(days));
    let study_start = state
        .store
        .get_value("study_started_at")?
        .and_then(|value| parse_utc(&value).ok())
        .unwrap_or(requested_start);
    let start = requested_start.max(study_start);
    let checkins = state
        .store
        .checkins_between(&start.to_rfc3339(), &now.to_rfc3339())?;
    let workflows = state.store.list_workflow_intakes()?;
    let rules = state.store.classification_rules()?;
    let overrides = state
        .store
        .classification_overrides_between(&start.to_rfc3339(), &now.to_rfc3339())?;
    let context = crate::intelligence::timeline_context_between(
        &state.store,
        &start.to_rfc3339(),
        &now.to_rfc3339(),
    )?;
    let blocks = state.activity.timeline_with_context(
        start, now, &settings, &checkins, &rules, &overrides, &context,
    )?;
    let observed = ((now - start).num_seconds().max(0) as f64 / 86_400.0).min(f64::from(days));
    // Case ids come from titles the person chose to keep; they stay hashed in memory.
    let blocks = if settings.capture_window_titles {
        crate::case_refs::annotate(&blocks, &crate::case_refs::local_salt(&state.store)?)
    } else {
        blocks
    };
    operation.ensure_current()?;
    let mut diagnostic = create_diagnostic(&blocks, &checkins, observed, &settings, &workflows);
    let mut health = crate::capture_health::capture_health(
        &blocks,
        settings.capture_window_titles,
        &state.connector_gateway.list_clients()?,
        &crate::process_context::parse_observations(&context),
    );
    health.coverage = Some(capture_coverage(
        &state.store,
        &state.activity,
        &settings,
        &blocks,
        start,
        now,
    )?);
    diagnostic.readiness = Some(diagnostic_readiness(
        &state.store,
        &diagnostic,
        &health,
        &blocks,
        &workflows,
        &settings.locale,
    )?);
    diagnostic.capture_health = Some(health);
    let cached = diagnostic
        .candidates
        .iter()
        .filter_map(|candidate| {
            candidate
                .observed
                .clone()
                .map(|evidence| (candidate.id.clone(), evidence))
        })
        .collect::<Vec<_>>();
    state
        .store
        .replace_candidate_observed_evidence(&cached, &diagnostic.generated_at)?;
    Ok(diagnostic)
}

fn intelligence_bundle(
    state: &AppState,
    days: u16,
) -> Result<
    (
        SettingsV1,
        EvidenceBundleV1,
        Vec<crate::models::AutomationCandidateV1>,
    ),
    String,
> {
    intelligence_bundle_from(&state.store, &state.activity, days)
}

fn intelligence_bundle_from(
    store: &LocalStore,
    activity: &ActivityWatchRuntime,
    days: u16,
) -> Result<
    (
        SettingsV1,
        EvidenceBundleV1,
        Vec<crate::models::AutomationCandidateV1>,
    ),
    String,
> {
    if !matches!(days, 7 | 14 | 28) {
        return Err("La evaluación debe cubrir 7, 14 o 28 días".into());
    }
    let settings = store.settings()?;
    let now = Utc::now();
    let start = (now - Duration::days(i64::from(days))).max(
        store
            .get_value("study_started_at")?
            .and_then(|value| parse_utc(&value).ok())
            .unwrap_or(now - Duration::days(i64::from(days))),
    );
    let from = start.to_rfc3339();
    let to = now.to_rfc3339();
    let checkins = store.checkins_between(&from, &to)?;
    let workflows = store.list_workflow_intakes()?;
    let rules = store.classification_rules()?;
    let overrides = store.classification_overrides_between(&from, &to)?;
    let context = crate::intelligence::timeline_context_between(store, &from, &to)?;
    let blocks = activity.timeline_with_context(
        start, now, &settings, &checkins, &rules, &overrides, &context,
    )?;
    let observed = ((now - start).num_seconds().max(0) as f64 / 86_400.0).min(f64::from(days));
    let diagnostic = create_diagnostic(&blocks, &checkins, observed, &settings, &workflows);
    let observations = crate::intelligence::context_observations_between(store, &from, &to)?;
    let bundle = crate::intelligence::build_evidence_bundle(
        &settings,
        &blocks,
        &diagnostic.candidates,
        &observations,
        observed,
    );
    Ok((settings, bundle, diagnostic.candidates))
}

#[tauri::command]
pub fn save_openrouter_api_key(state: State<'_, AppState>, api_key: String) -> Result<(), String> {
    crate::features::require_experimental_intelligence()?;
    let operation = state.capture_gate.operation()?;
    crate::intelligence::save_openrouter_key(&api_key)?;
    operation.ensure_current()
}

#[tauri::command]
pub fn delete_openrouter_api_key(state: State<'_, AppState>) -> Result<(), String> {
    let operation = state.capture_gate.operation()?;
    crate::intelligence::delete_openrouter_key()?;
    operation.ensure_current()
}

#[tauri::command]
pub fn list_openrouter_models() -> Result<Vec<OpenRouterModelV1>, String> {
    crate::features::require_experimental_intelligence()?;
    crate::intelligence::list_openrouter_models()
}

#[tauri::command]
pub fn get_ai_configuration_status(
    state: State<'_, AppState>,
) -> Result<AiConfigurationStatusV1, String> {
    let settings = state.store.settings()?;
    crate::intelligence::configuration_status(&state.store, &settings)
}

#[tauri::command]
pub fn preview_ai_evaluation(
    state: State<'_, AppState>,
    days: u16,
) -> Result<EvaluationPayloadPreviewV1, String> {
    crate::features::require_experimental_intelligence()?;
    let (settings, bundle) = {
        let operation = state.capture_gate.operation()?;
        let (settings, bundle, _) = intelligence_bundle(&state, days)?;
        operation.ensure_current()?;
        (settings, bundle)
    };
    crate::intelligence::preview_evaluation(&state.store, &settings, bundle)
}

#[tauri::command]
pub fn grant_cloud_consent(
    state: State<'_, AppState>,
    policy_fingerprint: String,
) -> Result<(), String> {
    crate::features::require_experimental_intelligence()?;
    let operation = state.capture_gate.operation()?;
    let settings = state.store.settings()?;
    crate::intelligence::grant_consent(&state.store, &settings, &policy_fingerprint)?;
    operation.ensure_current()
}

#[tauri::command]
pub fn revoke_cloud_consent(state: State<'_, AppState>) -> Result<(), String> {
    let operation = state.capture_gate.operation()?;
    crate::intelligence::revoke_consent(&state.store)?;
    operation.ensure_current()
}

#[tauri::command]
pub fn run_ai_evaluation(
    state: State<'_, AppState>,
    days: u16,
) -> Result<EvaluationReportV1, String> {
    crate::features::require_experimental_intelligence()?;
    // Hold a shared capture operation until the provider response and audit row
    // finish, so deletion cannot be followed by a late write from this run.
    let operation = state.capture_gate.operation()?;
    let (settings, bundle, candidates) = intelligence_bundle(&state, days)?;
    let report = crate::intelligence::run_evaluation(
        &state.store,
        &settings,
        &bundle,
        &candidates,
        "manual",
    )?;
    operation.ensure_current()?;
    Ok(report)
}

#[tauri::command]
pub fn list_ai_reports(state: State<'_, AppState>) -> Result<Vec<EvaluationReportV1>, String> {
    crate::intelligence::list_reports(&state.store)
}

#[tauri::command]
pub fn save_ai_feedback(
    state: State<'_, AppState>,
    input: AiFeedbackInputV1,
) -> Result<(), String> {
    crate::features::require_experimental_intelligence()?;
    let operation = state.capture_gate.operation()?;
    crate::intelligence::save_feedback(&state.store, input)?;
    operation.ensure_current()
}

#[tauri::command]
pub fn save_context_observation(
    state: State<'_, AppState>,
    observation: ContextObservationV2,
) -> Result<ContextObservationV2, String> {
    let operation = state.capture_gate.operation()?;
    let settings = crate::features::effective_settings(state.store.settings()?);
    let enabled = match observation.source.as_str() {
        "browser" => settings.deep_capture.browser.enabled,
        "editor" => settings.deep_capture.editor.enabled,
        "shell" => settings.deep_capture.shell.enabled,
        "screenshot" => settings.deep_capture.screenshots.enabled,
        _ => false,
    };
    if !enabled {
        return Err("Esta fuente de contexto no está habilitada".into());
    }
    let observation = crate::intelligence::save_context_observation(&state.store, observation)?;
    operation.ensure_current()?;
    Ok(observation)
}

#[tauri::command]
pub fn get_screen_ocr_status(
    state: State<'_, AppState>,
) -> Result<crate::screen_ocr::ScreenOcrStatusV1, String> {
    Ok(crate::screen_ocr::ScreenOcrStatusV1 {
        supported: crate::screen_ocr::supported(),
        permission: crate::screen_ocr::permission().into(),
        last_observation_at: state.store.get_value("last_screenshot_ocr_at")?,
        last_error: state
            .store
            .get_value("last_screenshot_ocr_error")?
            .filter(|value| !value.is_empty()),
    })
}

#[tauri::command]
pub fn request_screen_ocr_permission(
    state: State<'_, AppState>,
) -> Result<crate::screen_ocr::ScreenOcrStatusV1, String> {
    crate::features::require_experimental_intelligence()?;
    let _ = crate::screen_ocr::request_permission();
    get_screen_ocr_status(state)
}

fn screenshot_status(state: &AppState) -> Result<crate::screenshots::ScreenshotStatusV1, String> {
    let settings = crate::features::effective_settings(state.store.settings()?);
    crate::screenshots::status(
        &crate::screenshots::directory(&state.app_data_dir),
        &settings,
        screenshot_capture_paused(&state.store)?,
        crate::screen_ocr::permission(),
        crate::screenshots::capture_waiting(
            is_running(&state.store)?,
            inside_work_schedule(&settings, Utc::now()),
        ),
    )
}

/// Actions and decisions per block, from data already on this computer.
#[tauri::command]
pub fn get_block_actions(
    state: State<'_, AppState>,
    from: String,
    to: String,
) -> Result<crate::actions::ActionsReportV1, String> {
    let settings = state.store.settings()?;
    if !settings.action_analysis.enabled {
        return Ok(crate::actions::ActionsReportV1::default());
    }
    let blocks = timeline_for_review(&state, &from, &to)?;
    let observations = crate::intelligence::context_observations_between(&state.store, &from, &to)?;
    let kept = crate::screenshots::list(&crate::screenshots::directory(&state.app_data_dir))?;
    let captures: Vec<crate::actions::CaptureText<'_>> = kept
        .iter()
        .map(|shot| crate::actions::CaptureText {
            captured_at: &shot.captured_at,
            app: &shot.app,
            text: &shot.ocr_text,
        })
        .collect();
    Ok(crate::actions::infer(&blocks, &observations, &captures))
}

#[tauri::command]
pub fn get_screenshot_status(
    state: State<'_, AppState>,
) -> Result<crate::screenshots::ScreenshotStatusV1, String> {
    screenshot_status(&state)
}

#[tauri::command]
pub fn set_screenshot_capture_paused(
    state: State<'_, AppState>,
    paused: bool,
) -> Result<crate::screenshots::ScreenshotStatusV1, String> {
    state.store.set_value(
        crate::screenshots::PAUSED_KEY,
        if paused { "1" } else { "" },
    )?;
    screenshot_status(&state)
}

#[tauri::command]
pub fn list_screenshots(
    state: State<'_, AppState>,
) -> Result<Vec<crate::screenshots::ScreenshotV1>, String> {
    crate::screenshots::list(&crate::screenshots::directory(&state.app_data_dir))
}

/// Raw JPEG bytes: the webview receives an ArrayBuffer instead of a JSON array.
#[tauri::command]
pub fn read_screenshot(
    state: State<'_, AppState>,
    id: String,
) -> Result<tauri::ipc::Response, String> {
    let bytes =
        crate::screenshots::read_image(&crate::screenshots::directory(&state.app_data_dir), &id)?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub fn delete_screenshot(state: State<'_, AppState>, id: String) -> Result<(), String> {
    crate::screenshots::delete(&crate::screenshots::directory(&state.app_data_dir), &id)
}

#[tauri::command]
pub fn delete_all_screenshots(state: State<'_, AppState>) -> Result<usize, String> {
    crate::screenshots::delete_all(&crate::screenshots::directory(&state.app_data_dir))
}

#[tauri::command]
pub fn create_connector_pairing(
    state: State<'_, AppState>,
    kind: String,
    name: String,
) -> Result<crate::connectors::ConnectorPairingV1, String> {
    let operation = state.capture_gate.operation()?;
    let settings = state.store.settings()?;
    let enabled = match kind.as_str() {
        "browser" => settings.deep_capture.browser.enabled,
        "editor" => settings.deep_capture.editor.enabled,
        "shell" => settings.deep_capture.shell.enabled,
        _ => false,
    };
    if !enabled {
        return Err("Habilita esta fuente antes de emparejar el conector".into());
    }
    let pairing =
        state
            .connector_gateway
            .create_pairing(&kind, &name, state.activity.port_if_ready())?;
    operation.ensure_current()?;
    Ok(pairing)
}

#[tauri::command]
pub fn list_connector_clients(
    state: State<'_, AppState>,
) -> Result<Vec<crate::connectors::ConnectorClientV1>, String> {
    state.connector_gateway.list_clients()
}

#[tauri::command]
pub fn revoke_connector_client(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.connector_gateway.revoke_client(&id)
}

#[tauri::command]
pub fn list_workflow_intakes(state: State<'_, AppState>) -> Result<Vec<WorkflowIntakeV1>, String> {
    list_workflow_intakes_inner(&state.store, &state.capture_gate)
}

#[tauri::command]
pub fn save_workflow_intake(
    state: State<'_, AppState>,
    intake: WorkflowIntakeV1,
) -> Result<WorkflowIntakeV1, String> {
    save_workflow_intake_inner(&state.store, &state.capture_gate, intake)
}

fn list_workflow_intakes_inner(
    store: &LocalStore,
    capture_gate: &CaptureGate,
) -> Result<Vec<WorkflowIntakeV1>, String> {
    let operation = capture_gate.operation()?;
    operation.ensure_current()?;
    store.list_workflow_intakes()
}

fn save_workflow_intake_inner(
    store: &LocalStore,
    capture_gate: &CaptureGate,
    intake: WorkflowIntakeV1,
) -> Result<WorkflowIntakeV1, String> {
    let operation = capture_gate.operation()?;
    operation.ensure_current()?;
    store.save_workflow_intake(intake)
}

fn assess_stored_blueprint(
    store: &LocalStore,
    draft: crate::blueprint::AutomationBlueprintDraftV1,
    locale: &str,
) -> Result<AutomationBlueprintV1, String> {
    let intake = store
        .workflow_intake_for_candidate(&draft.candidate_id)?
        .ok_or_else(|| "El intake fuente ya no existe".to_string())?;
    assess_with_store(store, draft, &intake, locale)
}

/// Assesses a draft with the check-in evidence and, as information only, the cached
/// work episodes from the latest diagnostic.
fn assess_with_store(
    store: &LocalStore,
    draft: crate::blueprint::AutomationBlueprintDraftV1,
    intake: &WorkflowIntakeV1,
    locale: &str,
) -> Result<AutomationBlueprintV1, String> {
    let observed = store.blueprint_observation_counts(&draft.candidate_id)?;
    let observed_episodes = store.candidate_observed_evidence(&draft.candidate_id)?;
    let mut blueprint = assess_blueprint(
        draft,
        intake,
        observed.total,
        observed.repeated,
        observed.observed_days,
        observed.declared_repeated_days,
        observed.rules_quality,
        locale,
    )?;
    blueprint.evidence.observed_episodes = observed_episodes;
    Ok(blueprint)
}

fn get_automation_blueprint_inner(
    store: &LocalStore,
    capture_gate: &CaptureGate,
    candidate_id: &str,
    locale: &str,
) -> Result<Option<AutomationBlueprintV1>, String> {
    let operation = capture_gate.operation()?;
    operation.ensure_current()?;
    validate_blueprint_locale(locale)?;
    let Some(intake) = store.workflow_intake_for_candidate(candidate_id)? else {
        return Ok(None);
    };
    let draft = store
        .automation_blueprint_draft(candidate_id)?
        .unwrap_or_else(|| ephemeral_draft(&intake));
    assess_with_store(store, draft, &intake, locale).map(Some)
}

#[tauri::command]
pub fn get_automation_blueprint_v1(
    state: State<'_, AppState>,
    candidate_id: String,
    locale: String,
) -> Result<Option<AutomationBlueprintV1>, String> {
    get_automation_blueprint_inner(&state.store, &state.capture_gate, &candidate_id, &locale)
}

#[tauri::command]
pub fn save_automation_blueprint_v1(
    state: State<'_, AppState>,
    input: SaveAutomationBlueprintInputV1,
    locale: String,
) -> Result<AutomationBlueprintV1, String> {
    save_automation_blueprint_inner(&state.store, &state.capture_gate, input, &locale)
}

fn save_automation_blueprint_inner(
    store: &LocalStore,
    capture_gate: &CaptureGate,
    input: SaveAutomationBlueprintInputV1,
    locale: &str,
) -> Result<AutomationBlueprintV1, String> {
    let operation = capture_gate.operation()?;
    operation.ensure_current()?;
    validate_blueprint_locale(locale)?;
    let intake = store
        .workflow_intake_for_candidate(&input.draft.candidate_id)?
        .ok_or_else(|| "blueprint.intake_missing".to_string())?;
    let existing = store.automation_blueprint_draft(&input.draft.candidate_id)?;
    if existing
        .as_ref()
        .is_some_and(|draft| draft.source_intake_updated_at != intake.updated_at)
    {
        return Err("blueprint.stale".into());
    }
    let expected_revision = input.expected_revision.unwrap_or(input.draft.revision);
    let draft = draft_from_input(&intake, existing.as_ref(), input.draft)?;
    match store.save_automation_blueprint_draft(draft, expected_revision, &intake)? {
        BlueprintStoreResult::Applied(draft) => assess_stored_blueprint(store, draft, locale),
        BlueprintStoreResult::Conflict(current) => {
            let mut current = assess_stored_blueprint(store, current, locale)?;
            current.conflict = Some(BlueprintConflictV1 {
                current_revision: current.draft.revision,
            });
            Ok(current)
        }
        BlueprintStoreResult::Deleted => Err("Resultado de persistencia inesperado".into()),
    }
}

#[tauri::command]
pub fn refresh_automation_blueprint_source_v1(
    state: State<'_, AppState>,
    candidate_id: String,
    expected_revision: u64,
    locale: String,
) -> Result<AutomationBlueprintV1, String> {
    refresh_automation_blueprint_source_inner(
        &state.store,
        &state.capture_gate,
        &candidate_id,
        expected_revision,
        &locale,
    )
}

fn refresh_automation_blueprint_source_inner(
    store: &LocalStore,
    capture_gate: &CaptureGate,
    candidate_id: &str,
    expected_revision: u64,
    locale: &str,
) -> Result<AutomationBlueprintV1, String> {
    let operation = capture_gate.operation()?;
    operation.ensure_current()?;
    validate_blueprint_locale(locale)?;
    let intake = store
        .workflow_intake_for_candidate(candidate_id)?
        .ok_or_else(|| "blueprint.not_found".to_string())?;
    match store.refresh_automation_blueprint_draft(candidate_id, expected_revision, &intake)? {
        BlueprintStoreResult::Applied(draft) => assess_stored_blueprint(store, draft, locale),
        BlueprintStoreResult::Conflict(current) => {
            let mut current = assess_stored_blueprint(store, current, locale)?;
            current.conflict = Some(BlueprintConflictV1 {
                current_revision: current.draft.revision,
            });
            Ok(current)
        }
        BlueprintStoreResult::Deleted => Err("Resultado de persistencia inesperado".into()),
    }
}

#[tauri::command]
pub fn export_automation_blueprint_v1(
    state: State<'_, AppState>,
    candidate_id: String,
    expected_revision: u64,
    format: String,
    locale: String,
) -> Result<String, String> {
    let operation = state.capture_gate.operation()?;
    operation.ensure_current()?;
    if !matches!(format.as_str(), "markdown" | "json") {
        return Err("El formato de blueprint debe ser markdown o json".into());
    }
    let draft = state
        .store
        .automation_blueprint_draft(&candidate_id)?
        .ok_or_else(|| "Guarda el blueprint antes de exportarlo".to_string())?;
    let blueprint = assess_stored_blueprint(&state.store, draft, &locale)?;
    if blueprint.draft.revision != expected_revision {
        return Err("blueprint.conflict".into());
    }
    if blueprint.status != BlueprintStatusV1::Ready {
        return Err("blueprint.not_ready".into());
    }
    let now = Utc::now();
    let contents = if format == "json" {
        serde_json::to_string_pretty(&AutomationBlueprintExportEnvelopeV2 {
            schema_version: BLUEPRINT_EXPORT_SCHEMA_VERSION,
            export_kind: "automation-blueprint",
            exported_at: now.to_rfc3339(),
            blueprint,
            deletion_boundary: deletion_boundary(&locale).into(),
        })
        .map_err(|error| format!("No se pudo preparar la exportación: {error}"))?
    } else {
        blueprint.rendered_markdown
    };
    let export_dir = state.app_data_dir.join("exports");
    create_private_directory(&export_dir)?;
    let extension = if format == "json" { "json" } else { "md" };
    let filename = format!(
        "enso-automation-blueprint-{}-{}.{}",
        now.format("%Y%m%d-%H%M%S"),
        Uuid::new_v4(),
        extension
    );
    let path = export_dir.join(filename);
    operation.ensure_current()?;
    write_private_new_file(&path, contents.as_bytes())?;
    Ok(path.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn delete_automation_blueprint_v1(
    state: State<'_, AppState>,
    candidate_id: String,
    expected_revision: u64,
    confirmation: String,
    locale: String,
) -> Result<(), String> {
    let operation = state.capture_gate.operation()?;
    operation.ensure_current()?;
    if confirmation != "DELETE_AUTOMATION_BLUEPRINT" {
        return Err("La confirmación de borrado del blueprint no coincide".into());
    }
    if !matches!(locale.as_str(), "es-419" | "en") {
        return Err("El idioma del blueprint no es compatible".into());
    }
    match state
        .store
        .delete_automation_blueprint_draft(&candidate_id, expected_revision)?
    {
        BlueprintStoreResult::Deleted => Ok(()),
        BlueprintStoreResult::Conflict(_) => Err("blueprint.conflict".into()),
        BlueprintStoreResult::Applied(_) => Err("Resultado de persistencia inesperado".into()),
    }
}

fn deletion_boundary(locale: &str) -> &'static str {
    if locale == "en" {
        "Ensō Time can delete its local database and app-managed exports. Clipboard contents, moved exports, backups, and synced copies remain outside its deletion boundary."
    } else {
        "Ensō Time puede borrar su base local y exports administrados. El portapapeles, exports movidos, respaldos y copias sincronizadas quedan fuera de su límite de borrado."
    }
}

fn create_private_directory(path: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|error| format!("No se pudo crear el directorio de exportación: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, Permissions::from_mode(0o700)).map_err(|error| {
            format!("No se pudo proteger el directorio de exportación: {error}")
        })?;
    }
    Ok(())
}

fn write_private_new_file(path: &std::path::Path, contents: &[u8]) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("No se pudo crear la exportación privada: {error}"))?;
    file.write_all(contents)
        .and_then(|_| file.sync_all())
        .map_err(|error| format!("No se pudo escribir la exportación: {error}"))
}

pub(crate) fn record_native_action_error(
    store: &LocalStore,
    gate: &CaptureGate,
    generation: u64,
) -> Result<(), String> {
    let operation = gate.operation()?;
    operation.ensure_current()?;
    if operation.generation != generation {
        return Err("Tracking action was superseded by deletion".into());
    }
    store.set_value("native_action_error", "tracking-action-failed")
}

#[tauri::command]
pub fn pause_tracking(state: State<'_, AppState>, minutes: u16) -> Result<TrackingStatus, String> {
    pause_tracking_inner(&state, minutes)
}

pub(crate) fn pause_tracking_inner(
    state: &AppState,
    minutes: u16,
) -> Result<TrackingStatus, String> {
    let operation = state.capture_gate.tracking_operation()?;
    if !(5..=1440).contains(&minutes) {
        return Err("La pausa debe durar entre 5 minutos y 24 horas".into());
    }
    let paused_until = Utc::now() + Duration::minutes(i64::from(minutes));
    state.activity.stop_watchers()?;
    state
        .store
        .set_paused_until(Some(&paused_until.to_rfc3339()))?;
    state.store.set_value("native_action_error", "")?;
    drop(operation);
    status(state)
}

#[tauri::command]
pub fn resume_tracking(state: State<'_, AppState>) -> Result<TrackingStatus, String> {
    resume_tracking_inner(&state)
}

pub(crate) fn resume_tracking_inner(state: &AppState) -> Result<TrackingStatus, String> {
    let operation = state.capture_gate.tracking_operation()?;
    let settings = state.store.settings()?;
    if !settings.onboarding_completed {
        return Err("Completa la configuración inicial antes de iniciar el seguimiento".into());
    }
    operation.ensure_current()?;
    state
        .activity
        .start_watchers(settings.capture_window_titles)?;
    state.store.set_paused_until(None)?;
    state.store.set_value("native_action_error", "")?;
    drop(operation);
    status(state)
}

#[tauri::command]
pub fn export_data(state: State<'_, AppState>, format: String) -> Result<String, String> {
    let operation = state.capture_gate.operation()?;
    if !matches!(format.as_str(), "json" | "csv" | "ocel") {
        return Err("El formato de exportación debe ser json, csv u ocel".into());
    }
    let settings = state.store.settings()?;
    let now = Utc::now();
    let start = settings
        .retention_days
        .map(|days| now - Duration::days(i64::from(days)))
        .unwrap_or(chrono::DateTime::<Utc>::UNIX_EPOCH);
    let checkins = state
        .store
        .checkins_between(&start.to_rfc3339(), &now.to_rfc3339())?;
    let workflows = state.store.list_workflow_intakes()?;
    let blueprint_drafts = state.store.list_automation_blueprint_drafts()?;
    let classification_rules = state.store.classification_rules()?;
    let classification_overrides = state.store.classification_overrides()?;
    let mut blueprints = Vec::with_capacity(blueprint_drafts.len());
    for draft in blueprint_drafts {
        blueprints.push(assess_stored_blueprint(
            &state.store,
            draft,
            &settings.locale,
        )?);
    }
    let context = crate::intelligence::timeline_context_between(
        &state.store,
        &start.to_rfc3339(),
        &now.to_rfc3339(),
    )?;
    let timeline = state.activity.timeline_with_context(
        start,
        now,
        &settings,
        &checkins,
        &classification_rules,
        &classification_overrides,
        &context,
    )?;
    let export_dir = state.app_data_dir.join("exports");
    create_private_directory(&export_dir)?;
    let extension = if format == "ocel" {
        "ocel.json"
    } else {
        format.as_str()
    };
    let filename = format!(
        "enso-time-{}-{}.{}",
        now.format("%Y%m%d-%H%M%S"),
        Uuid::new_v4(),
        extension
    );
    let path = export_dir.join(filename);
    operation.ensure_current()?;
    let contents = if format == "json" {
        json_export(
            &settings,
            &checkins,
            &timeline,
            &workflows,
            &blueprints,
            &classification_rules,
            &classification_overrides,
            &now,
        )?
    } else if format == "ocel" {
        ocel_contents(&timeline)?
    } else {
        timeline_csv(&timeline)
    };
    write_private_new_file(&path, contents.as_bytes())?;
    Ok(path.to_string_lossy().into_owned())
}

fn ocel_contents(timeline: &[TimelineBlockV1]) -> Result<String, String> {
    serde_json::to_string_pretty(&crate::ocel::ocel_export(&crate::episodes::build_episodes(
        timeline,
    )))
    .map_err(|error| error.to_string())
}

fn json_export(
    settings: &SettingsV1,
    checkins: &[CheckInV1],
    timeline: &[TimelineBlockV1],
    workflows: &[WorkflowIntakeV1],
    blueprints: &[AutomationBlueprintV1],
    classification_rules: &[ClassificationRuleV1],
    classification_overrides: &[ClassificationOverrideV1],
    exported_at: &chrono::DateTime<Utc>,
) -> Result<String, String> {
    serde_json::to_string_pretty(&ExportEnvelope {
        schema_version: BLUEPRINT_EXPORT_SCHEMA_VERSION,
        exported_at: exported_at.to_rfc3339(),
        settings: settings.clone(),
        check_ins: checkins.to_vec(),
        timeline: timeline.iter().map(Into::into).collect(),
        workflows: workflows.to_vec(),
        automation_blueprints: blueprints.to_vec(),
        classification_rules: classification_rules.to_vec(),
        classification_overrides: classification_overrides.to_vec(),
        deletion_boundary: deletion_boundary(&settings.locale).into(),
    })
    .map_err(|error| format!("No se pudo preparar la exportación: {error}"))
}

#[tauri::command]
pub fn delete_all_data(
    app: AppHandle,
    state: State<'_, AppState>,
    confirmation: String,
) -> Result<(), String> {
    if confirmation != "DELETE_ENSO_TIME_DATA" {
        return Err("La confirmación de borrado no coincide".into());
    }
    delete_all_data_inner(&state.store, &state.activity, &state.capture_gate)?;
    state.connector_gateway.clear_pending();
    crate::screenshots::delete_all(&crate::screenshots::directory(&state.app_data_dir)).map_err(
        |error| format!("Los datos locales se borraron, pero las capturas guardadas no: {error}"),
    )?;
    crate::intelligence::delete_openrouter_key().map_err(|error| {
        format!("Los datos locales se borraron, pero la credencial de OpenRouter no: {error}")
    })?;
    crate::update_tray_locale(&app, &state.store.settings()?.locale)
}

fn delete_all_data_inner(
    store: &LocalStore,
    activity: &ActivityWatchRuntime,
    capture_gate: &CaptureGate,
) -> Result<(), String> {
    run_exclusive_delete(
        activity,
        capture_gate,
        || {
            let previous_settings = store.settings().ok();
            let result = (|| {
                activity.stop_watchers()?;
                activity.delete_queued_activity()?;
                activity.delete_all_activity().map_err(|error| {
                    format!(
                        "No se pudo completar el borrado seguro del almacén de actividad: {error}"
                    )
                })?;
                store.delete_all()
            })();
            (result, previous_settings)
        },
        |previous_settings| {
            if let Some(settings) =
                previous_settings.filter(|settings| settings.onboarding_completed)
            {
                let _ = activity.start_watchers(settings.capture_window_titles);
            }
        },
    )
}

fn run_exclusive_delete<T, Delete, Rollback>(
    activity: &ActivityWatchRuntime,
    capture_gate: &CaptureGate,
    delete: Delete,
    rollback: Rollback,
) -> Result<(), String>
where
    Delete: FnOnce() -> (Result<(), String>, T),
    Rollback: FnOnce(T),
{
    let mut exclusive = capture_gate.cancel_and_wait(activity)?;
    let (delete_result, rollback_context) = delete();
    if delete_result.is_err() {
        exclusive.resume_for_rollback();
        rollback(rollback_context);
    }
    // CaptureExclusive keeps both the writer gate and delete serializer until
    // rollback has fully completed. A later delete can therefore invalidate all
    // state restored by an earlier failed attempt before it confirms success.
    drop(exclusive);
    delete_result
}

#[tauri::command]
pub fn check_for_update() -> Result<UpdateInfo, String> {
    // Releases are deliberately manual until a signed updater endpoint is configured.
    // Returning the installed version is truthful and avoids an undeclared network call.
    Ok(UpdateInfo {
        available: false,
        current_version: env!("CARGO_PKG_VERSION").into(),
        latest_version: None,
        release_url: None,
    })
}

#[tauri::command]
pub fn open_external(app: AppHandle, url: String) -> Result<(), String> {
    if url.len() > 2_048 {
        return Err("La URL excede el tamaño permitido".into());
    }
    let parsed = Url::parse(&url).map_err(|_| "La URL no es válida".to_string())?;
    if parsed.scheme() != "https" {
        return Err("Solo se permiten enlaces HTTPS".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "La URL no tiene un dominio".to_string())?;
    const ALLOWED: [&str; 5] = [
        "chatgpt.com",
        "claude.ai",
        "github.com",
        "activitywatch.net",
        "enso.group",
    ];
    if !ALLOWED.contains(&host) {
        return Err("El dominio externo no está autorizado".into());
    }
    app.opener()
        .open_url(parsed.as_str(), None::<&str>)
        .map_err(|error| error.to_string())
}

fn capture_coverage(
    store: &LocalStore,
    activity: &ActivityWatchRuntime,
    settings: &SettingsV1,
    blocks: &[TimelineBlockV1],
    from: chrono::DateTime<Utc>,
    to: chrono::DateTime<Utc>,
) -> Result<crate::capture_gaps::CaptureCoverageV1, String> {
    let window = blocks
        .iter()
        .filter(|block| !block.id.starts_with("manual-"))
        .filter_map(|block| Some((parse_utc(&block.start).ok()?, parse_utc(&block.end).ok()?)))
        .collect::<Vec<_>>();
    Ok(crate::capture_gaps::classify(
        from,
        to,
        &crate::runtime_sessions::sessions_between(store, from, to)?,
        crate::runtime_sessions::tracking_since(store)?,
        &window,
        &activity.presence_intervals(from, to)?,
        &|moment| inside_work_schedule(settings, moment),
    ))
}

fn diagnostic_readiness(
    store: &LocalStore,
    diagnostic: &DiagnosticV1,
    health: &crate::capture_health::CaptureHealthV1,
    blocks: &[TimelineBlockV1],
    workflows: &[WorkflowIntakeV1],
    locale: &str,
) -> Result<crate::readiness::ReadinessV1, String> {
    let named = diagnostic
        .candidates
        .iter()
        .filter(|candidate| !candidate.app_usage_only)
        .collect::<Vec<_>>();
    let best = crate::readiness::best_task(
        &named
            .iter()
            .filter_map(|candidate| candidate.observed.as_ref())
            .map(|observed| (observed.episodes, observed.observed_days))
            .collect::<Vec<_>>(),
    );
    let declared = named
        .iter()
        .filter(|candidate| {
            workflows
                .iter()
                .any(|intake| intake.candidate_id == candidate.id)
        })
        .collect::<Vec<_>>();
    // The same gate the blueprint view uses; readiness never relaxes it. A blueprint
    // that no longer matches its intake (stale) or fails to load is simply not ready:
    // it must never break the diagnostic the app needs to open.
    let blueprint_ready = declared.iter().any(|candidate| {
        store
            .automation_blueprint_draft(&candidate.id)
            .ok()
            .flatten()
            .and_then(|draft| assess_stored_blueprint(store, draft, locale).ok())
            .is_some_and(|blueprint| blueprint.status == crate::blueprint::BlueprintStatusV1::Ready)
    });
    let active = blocks
        .iter()
        .filter(|block| !block.afk && !block.id.starts_with("manual-"))
        .collect::<Vec<_>>();
    let active_seconds = active
        .iter()
        .map(|block| block.duration_seconds.max(0))
        .sum();
    // Days with real capture, not calendar time since the study started.
    let captured_days = active
        .iter()
        .filter_map(|block| parse_utc(&block.start).ok())
        .map(|start| start.with_timezone(&chrono::Local).date_naive())
        .collect::<std::collections::HashSet<_>>()
        .len();
    Ok(crate::readiness::assess(
        &crate::readiness::ReadinessInputs {
            captured_days,
            active_seconds,
            repeated_handoffs: diagnostic.handoffs.len(),
            best_task_episodes: best.0,
            best_task_days: best.1,
            browser_seconds: health.browser_seconds,
            browser_domain_share: health.browser_domain_share,
            project_seconds: health.project_seconds,
            project_share: health.project_share,
            has_intake: !declared.is_empty(),
            blueprint_ready,
        },
    ))
}

const CAPTURE_GAP_NOTICE_KEY: &str = "capture_gap_notice_seen_until";
/// Only gaps that cost at least this much of the work schedule are worth a notice.
const MIN_CAPTURE_GAP_NOTICE_SECONDS: i64 = 3_600;
/// Older parts of a very long gap are not measured.
const MAX_CAPTURE_GAP_NOTICE_DAYS: i64 = 60;

/// The last time Ensō stopped without its own exit path (crash, forced quit, power off),
/// if it cost an hour or more of the schedule and was not dismissed yet.
#[tauri::command]
pub fn capture_gap_notice(
    state: State<'_, AppState>,
) -> Result<Option<crate::capture_gaps::CoverageGapV1>, String> {
    capture_gap_notice_inner(&state.store)
}

fn capture_gap_notice_inner(
    store: &LocalStore,
) -> Result<Option<crate::capture_gaps::CoverageGapV1>, String> {
    let Some((from, to)) = crate::runtime_sessions::last_lost_gap(store)? else {
        return Ok(None);
    };
    let seen = store
        .get_value(CAPTURE_GAP_NOTICE_KEY)?
        .and_then(|value| parse_utc(&value).ok());
    if seen.is_some_and(|seen| seen >= to) {
        return Ok(None);
    }
    let settings = store.settings()?;
    let measured_from = from.max(to - Duration::days(MAX_CAPTURE_GAP_NOTICE_DAYS));
    let schedule_seconds =
        crate::capture_gaps::schedule_seconds_between(measured_from, to, &|moment| {
            inside_work_schedule(&settings, moment)
        });
    Ok(
        (schedule_seconds >= MIN_CAPTURE_GAP_NOTICE_SECONDS).then(|| {
            crate::capture_gaps::CoverageGapV1 {
                start: from.to_rfc3339(),
                end: to.to_rfc3339(),
                reason: "closed-or-off".into(),
                inferred: false,
                schedule_seconds,
            }
        }),
    )
}

#[tauri::command]
pub fn dismiss_capture_gap_notice(state: State<'_, AppState>, until: String) -> Result<(), String> {
    parse_utc(&until)?;
    state.store.set_value(CAPTURE_GAP_NOTICE_KEY, &until)
}

/// The uptime log must never stop check-ins or capture: failures are only logged.
fn record_heartbeat(
    heartbeat: &mut crate::runtime_sessions::Heartbeat,
    store: &LocalStore,
    window_status: &str,
    afk_status: &str,
    capture_issue: Option<String>,
    paused: bool,
) {
    let state = crate::runtime_sessions::RuntimeStateV1 {
        window_status: window_status.into(),
        afk_status: afk_status.into(),
        capture_issue,
        paused,
    };
    if let Err(error) = heartbeat.tick(store, Utc::now(), std::time::Instant::now(), &state) {
        eprintln!("Ensō Time uptime log: {error}");
    }
}

pub fn start_scheduler(
    app: AppHandle,
    store: Arc<LocalStore>,
    activity: Arc<ActivityWatchRuntime>,
    capture_gate: Arc<CaptureGate>,
    app_data_dir: PathBuf,
) -> Result<SchedulerHandle, String> {
    let mut heartbeat = crate::runtime_sessions::Heartbeat::default();
    spawn_scheduler(
        move || {
            scheduler_tick(
                &app,
                &store,
                &activity,
                &capture_gate,
                &app_data_dir,
                &mut heartbeat,
            )
        },
        std::time::Duration::from_secs(30),
    )
}

pub(crate) fn bootstrap_watchers_if_current(
    store: &LocalStore,
    activity: &ActivityWatchRuntime,
    capture_gate: &CaptureGate,
) -> Result<(), String> {
    let operation = capture_gate.tracking_operation()?;
    let settings = store.settings()?;
    if !settings.onboarding_completed || !is_running(store)? {
        return Ok(());
    }
    operation.ensure_current()?;
    if activity.shutdown_requested() {
        return Ok(());
    }
    activity.start_watchers(settings.capture_window_titles)
}

fn spawn_scheduler<F>(mut tick: F, interval: std::time::Duration) -> Result<SchedulerHandle, String>
where
    F: FnMut() -> Result<(), String> + Send + 'static,
{
    let (stop_sender, stop_receiver) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("enso-checkin-scheduler".into())
        .spawn(move || loop {
            if let Err(error) = tick() {
                eprintln!("Ensō Time scheduler: {error}");
            }
            match stop_receiver.recv_timeout(interval) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        })
        .map_err(|error| format!("No se pudo iniciar el scheduler: {error}"))?;
    Ok(SchedulerHandle {
        state: Mutex::new(SchedulerState {
            stop_sender: Some(stop_sender),
            thread: Some(thread),
        }),
    })
}

fn scheduler_tick(
    app: &AppHandle,
    store: &Arc<LocalStore>,
    activity: &Arc<ActivityWatchRuntime>,
    capture_gate: &Arc<CaptureGate>,
    app_data_dir: &std::path::Path,
    heartbeat: &mut crate::runtime_sessions::Heartbeat,
) -> Result<(), String> {
    let operation = capture_gate.tracking_operation()?;
    // The uptime log goes first: maintenance below can fail without making an open app
    // look closed.
    let statuses = match is_running(store) {
        Ok(true) => {
            let statuses = activity.watcher_statuses();
            let issue = activity
                .capture_issue()
                .and_then(|code| serde_json::to_value(code).ok())
                .and_then(|value| value.as_str().map(str::to_owned));
            record_heartbeat(heartbeat, store, &statuses.0, &statuses.1, issue, false);
            Some(statuses)
        }
        Ok(false) => {
            record_heartbeat(heartbeat, store, "paused", "paused", None, true);
            None
        }
        Err(error) => {
            eprintln!("Ensō Time uptime log: {error}");
            None
        }
    };
    let settings = store.settings()?;
    let today = Utc::now().date_naive().to_string();
    if store.get_value("last_retention_prune")?.as_deref() != Some(&today) {
        store.prune_checkins(settings.retention_days)?;
        store.prune_classification_overrides(settings.retention_days)?;
        store.prune_context_and_ai_runs(settings.retention_days)?;
        activity.prune_activity(settings.retention_days)?;
        crate::storage::cleanup_old_projection_backups(app_data_dir)?;
        crate::screenshots::purge(
            &crate::screenshots::directory(app_data_dir),
            Utc::now(),
            settings.deep_capture.screenshot_retention_days,
        )?;
        store.set_value("last_retention_prune", &today)?;
    }
    schedule_weekly_ai_if_due(app, store, activity, capture_gate, &settings)?;
    if !is_running(store)? {
        return Ok(());
    }
    let (window_status, afk_status) = statuses.unwrap_or_else(|| activity.watcher_statuses());
    if window_status != "running" || afk_status != "running" {
        if operation.ensure_current().is_err() || activity.shutdown_requested() {
            return Ok(());
        }
        if !activity.start_watchers_if_due(settings.capture_window_titles)? {
            return Ok(());
        }
    }
    if !inside_work_schedule(&settings, Utc::now()) {
        return Ok(());
    }
    schedule_screen_ocr_if_due(store, capture_gate, &settings, app_data_dir)?;
    let (start, end) = completed_interval(Utc::now(), settings.cadence_minutes);
    let rules = store.classification_rules()?;
    let context = crate::intelligence::timeline_context_between(
        store,
        &start.to_rfc3339(),
        &end.to_rfc3339(),
    )?;
    let Some(reason) = activity.interval_reason(start, end, &settings, &rules, &context)? else {
        return Ok(());
    };
    let checkin = CheckInV1 {
        id: Uuid::new_v4().to_string(),
        interval_start: start.to_rfc3339(),
        interval_end: end.to_rfc3339(),
        reason,
        status: "pending".into(),
        activity_label: None,
        category: None,
        project: None,
        repetitive: None,
        rules_clear: None,
        created_at: iso_now(),
        answered_at: None,
    };
    if operation.ensure_current().is_err() || activity.shutdown_requested() {
        return Ok(());
    }
    if store.create_checkin(&checkin)? {
        let copy = crate::native_copy::native_copy(&settings.locale);
        app.notification()
            .builder()
            .title(copy.missing_title)
            .body(copy.missing_body)
            .show()
            .map_err(|error| format!("Check-in saved; notification failed: {error}"))?;
    }
    Ok(())
}

fn screenshot_capture_paused(store: &LocalStore) -> Result<bool, String> {
    Ok(store.get_value(crate::screenshots::PAUSED_KEY)?.as_deref() == Some("1"))
}

fn schedule_screen_ocr_if_due(
    store: &Arc<LocalStore>,
    capture_gate: &Arc<CaptureGate>,
    settings: &SettingsV1,
    app_data_dir: &std::path::Path,
) -> Result<(), String> {
    if !crate::features::EXPERIMENTAL_INTELLIGENCE
        || !settings.deep_capture.screenshots.enabled
        || !crate::screen_ocr::supported()
        || screenshot_capture_paused(store)?
    {
        return Ok(());
    }
    // Only `local` keeps the image; `cloud` never validates, and anything else
    // falls back to the in-memory behaviour.
    let keep_locally = settings.deep_capture.screenshot_storage == "local";
    let screenshot_dir = crate::screenshots::directory(app_data_dir);
    if crate::screen_ocr::permission() != "granted" {
        store.set_value(
            "last_screenshot_ocr_error",
            "screen-recording-permission-required",
        )?;
        return Ok(());
    }
    let interval_seconds = i64::from(settings.deep_capture.screenshot_interval_minutes) * 60;
    let slot = Utc::now()
        .timestamp()
        .div_euclid(interval_seconds)
        .to_string();
    if store.get_value("last_screenshot_ocr_slot")?.as_deref() == Some(&slot) {
        return Ok(());
    }
    // Claim before spawning to prevent parallel Vision jobs on consecutive ticks.
    store.set_value("last_screenshot_ocr_slot", &slot)?;
    let worker_store = Arc::clone(store);
    let worker_gate = Arc::clone(capture_gate);
    let excluded_apps = settings.deep_capture.excluded_apps.clone();
    std::thread::Builder::new()
        .name("enso-screen-ocr".into())
        .spawn(move || {
            let result = (|| {
                let operation = worker_gate.operation()?;
                let capture =
                    crate::screen_ocr::capture_front_screen(&excluded_apps, keep_locally)?;
                operation.ensure_current()?;
                if let Some(jpeg) = &capture.jpeg {
                    crate::screenshots::save(
                        &screenshot_dir,
                        Utc::now(),
                        &capture.app,
                        &capture.full_text,
                        jpeg,
                    )?;
                }
                let crate::screen_ocr::ScreenCapture { app, terms, .. } = capture;
                if terms.is_empty() {
                    return Ok(());
                }
                let observed_at = iso_now();
                let observation = ContextObservationV2 {
                    schema_version: 2,
                    id: Uuid::new_v4().to_string(),
                    source: "screenshot".into(),
                    observed_at: observed_at.clone(),
                    duration_seconds: interval_seconds,
                    app: Some(app),
                    title: None,
                    domain: None,
                    project: None,
                    repository: None,
                    branch: None,
                    file_type: None,
                    text_excerpt: None,
                    ocr_terms: terms,
                    // Only normalized terms enter the timeline context. Pixels and the
                    // redacted full text are kept only in `local` mode, in their own
                    // folder, and never reach a cloud payload. Cloud inclusion of the
                    // terms still requires the separate screenshots.cloudAllowed policy.
                    sensitivity: "normal".into(),
                    client_id: None,
                    created_at: observed_at.clone(),
                };
                crate::intelligence::save_context_observation(&worker_store, observation)?;
                worker_store.set_value("last_screenshot_ocr_at", &observed_at)?;
                worker_store.set_value("last_screenshot_ocr_error", "")?;
                Ok::<(), String>(())
            })();
            if let Err(error) = result {
                if error != "excluded-app" {
                    let public_error = error.chars().take(500).collect::<String>();
                    let _ = worker_store.set_value("last_screenshot_ocr_error", &public_error);
                    eprintln!("Ensō Time screen OCR: {public_error}");
                }
            }
        })
        .map(|_| ())
        .map_err(|error| format!("No se pudo iniciar el OCR local: {error}"))
}

fn schedule_weekly_ai_if_due(
    app: &AppHandle,
    store: &Arc<LocalStore>,
    activity: &Arc<ActivityWatchRuntime>,
    capture_gate: &Arc<CaptureGate>,
    settings: &SettingsV1,
) -> Result<(), String> {
    if !crate::features::EXPERIMENTAL_INTELLIGENCE
        || !settings.ai.enabled
        || !settings.ai.weekly_enabled
    {
        return Ok(());
    }
    if !crate::intelligence::configuration_status(store, settings)?.ready {
        return Ok(());
    }
    let timezone: Tz = settings.timezone.parse().unwrap_or(chrono_tz::UTC);
    let local = Utc::now().with_timezone(&timezone);
    let local_day = local.weekday().num_days_from_sunday() as u8;
    let due = local_day > settings.ai.weekly_day
        || (local_day == settings.ai.weekly_day
            && local.hour() >= u32::from(settings.ai.weekly_hour));
    if !due {
        return Ok(());
    }
    let slot = format!("{}-{:02}", local.year(), local.format("%U"));
    if store.get_value("last_weekly_ai_attempt_slot")?.as_deref() == Some(&slot) {
        return Ok(());
    }

    // Claim the slot before any network request. A failed provider must not trigger
    // another charge attempt every 30 seconds; the user can still retry manually.
    store.set_value("last_weekly_ai_attempt_slot", &slot)?;
    store.set_value("last_weekly_ai_error", "")?;
    let days = store
        .get_value("selected_days")?
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|value| matches!(value, 7 | 14 | 28))
        .unwrap_or(7);
    let worker_app = app.clone();
    let worker_store = Arc::clone(store);
    let worker_activity = Arc::clone(activity);
    let worker_gate = Arc::clone(capture_gate);
    std::thread::Builder::new()
        .name("enso-weekly-ai".into())
        .spawn(move || {
            let result = (|| {
                let operation = worker_gate.operation()?;
                let (current, bundle, candidates) =
                    intelligence_bundle_from(&worker_store, &worker_activity, days)?;
                let report = crate::intelligence::run_evaluation(
                    &worker_store,
                    &current,
                    &bundle,
                    &candidates,
                    "weekly",
                )?;
                operation.ensure_current()?;
                Ok::<_, String>(report)
            })();
            match result {
                Ok(_) => {
                    let _ = worker_app
                        .notification()
                        .builder()
                        .title("Ensō Time · Evaluación semanal lista")
                        .body("El analista y el evaluador terminaron la revisión.")
                        .show();
                }
                Err(error) => {
                    let public_error = error.chars().take(500).collect::<String>();
                    let _ = worker_store.set_value("last_weekly_ai_error", &public_error);
                    eprintln!("Ensō Time weekly evaluation: {public_error}");
                }
            }
        })
        .map(|_| ())
        .map_err(|error| format!("No se pudo iniciar la evaluación semanal: {error}"))
}

fn status(state: &AppState) -> Result<TrackingStatus, String> {
    let _operation = state.capture_gate.tracking_operation()?;
    let should_run = is_running(&state.store)?;
    let paused_until = state.store.paused_until()?;
    let (window_watcher, afk_watcher) = state.activity.watcher_statuses();
    let running = should_run
        && window_watcher == "running"
        && afk_watcher == "running"
        && state.activity.port_if_ready().is_some();
    let settings = crate::features::effective_settings(state.store.settings()?);
    Ok(TrackingStatus {
        running,
        paused_until,
        server_port: state.activity.port_if_ready(),
        window_watcher,
        afk_watcher,
        last_event_at: state.activity.latest_event_at()?,
        pending_check_ins: state.store.pending_count()?,
        data_stays_local: !settings.ai.enabled,
        processing_mode: if settings.ai.enabled {
            "cloud-opt-in"
        } else {
            "local-only"
        }
        .into(),
        last_cloud_run_at: state.store.get_value("last_cloud_run_at")?,
        capture_issue: state.activity.capture_issue(),
        native_action_error: state
            .store
            .get_value("native_action_error")?
            .filter(|value| !value.is_empty()),
        experimental_intelligence: crate::features::EXPERIMENTAL_INTELLIGENCE,
    })
}

pub(crate) fn is_running(store: &LocalStore) -> Result<bool, String> {
    if !store.settings()?.onboarding_completed {
        return Ok(false);
    }
    let Some(value) = store.paused_until()? else {
        return Ok(true);
    };
    match parse_utc(&value) {
        Ok(until) if until > Utc::now() => Ok(false),
        _ => {
            store.set_paused_until(None)?;
            Ok(true)
        }
    }
}

fn configure_autostart(app: &AppHandle, enabled: bool) -> Result<(), String> {
    let manager = app.autolaunch();
    if enabled {
        manager
            .enable()
            .map_err(|error| format!("No se pudo activar el inicio automático: {error}"))
    } else {
        manager
            .disable()
            .map_err(|error| format!("No se pudo desactivar el inicio automático: {error}"))
    }
}

pub(crate) fn inside_work_schedule(settings: &SettingsV1, now: chrono::DateTime<Utc>) -> bool {
    let timezone: Tz = settings.timezone.parse().unwrap_or(chrono_tz::UTC);
    let local = now.with_timezone(&timezone);
    if !settings
        .work_schedule
        .days
        .contains(&(local.weekday().num_days_from_sunday() as u8))
    {
        return false;
    }
    let minutes = local.hour() * 60 + local.minute();
    let start = clock_minutes(&settings.work_schedule.start).unwrap_or(0);
    let end = clock_minutes(&settings.work_schedule.end).unwrap_or(24 * 60);
    minutes >= start && minutes < end
}

fn clock_minutes(value: &str) -> Option<u32> {
    let (hours, minutes) = value.split_once(':')?;
    Some(hours.parse::<u32>().ok()? * 60 + minutes.parse::<u32>().ok()?)
}

fn validate_range(from: chrono::DateTime<Utc>, to: chrono::DateTime<Utc>) -> Result<(), String> {
    if to <= from {
        return Err("El fin del rango debe ser posterior al inicio".into());
    }
    if to - from > Duration::days(366) {
        return Err("El rango máximo de consulta es 366 días".into());
    }
    Ok(())
}

fn timeline_csv(blocks: &[TimelineBlockV1]) -> String {
    let mut output =
        String::from("start,end,duration_seconds,app,category,confidence,afk,source,check_in_id\n");
    for block in blocks {
        let fields = [
            block.start.clone(),
            block.end.clone(),
            block.duration_seconds.to_string(),
            block.app.clone(),
            block.category.clone(),
            block.confidence.to_string(),
            block.afk.to_string(),
            block.source.clone(),
            block.check_in_id.clone().unwrap_or_default(),
        ];
        output.push_str(
            &fields
                .into_iter()
                .map(|value| csv_escape(&value))
                .collect::<Vec<_>>()
                .join(","),
        );
        output.push('\n');
    }
    output
}

fn csv_escape(value: &str) -> String {
    let safe_value = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{value}")
    } else {
        value.to_string()
    };
    if safe_value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", safe_value.replace('"', "\"\""))
    } else {
        safe_value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    fn blueprint_command_fixture() -> (TempDir, LocalStore, WorkflowIntakeV1) {
        let directory = TempDir::new().unwrap();
        let store = LocalStore::open(&directory.path().join("enso-time.sqlite")).unwrap();
        let candidate_label = "Reporte de locale";
        let intake = WorkflowIntakeV1 {
            id: "workflow-locale".into(),
            candidate_id: crate::models::automation_candidate_id(candidate_label),
            candidate_label: candidate_label.into(),
            trigger: "Cada viernes".into(),
            tools: vec!["Sheets".into()],
            steps: vec!["Extraer datos".into()],
            human_decisions: "Aprobar excepciones".into(),
            inputs: "Ventas".into(),
            desired_output: "Reporte".into(),
            frequency: "Semanal".into(),
            minutes_per_run: 45,
            pain_points: "Trabajo manual".into(),
            created_at: "2025-01-01T10:00:00Z".into(),
            updated_at: "2025-01-02T10:00:00Z".into(),
        };
        let intake = store.save_workflow_intake(intake).unwrap();
        (directory, store, intake)
    }

    #[test]
    fn a_stale_blueprint_never_breaks_the_diagnostic_readiness() {
        let (_directory, store, intake) = blueprint_command_fixture();
        let input = SaveAutomationBlueprintInputV1 {
            draft: ephemeral_draft(&intake),
            expected_revision: None,
        };
        save_automation_blueprint_inner(&store, &CaptureGate::new(), input, "es-419").unwrap();
        // The intake gains a step after the blueprint was saved: the blueprint is stale.
        let mut edited = intake.clone();
        edited.steps.push("Enviar reporte".into());
        edited.updated_at = "2025-01-03T10:00:00Z".into();
        let edited = store.save_workflow_intake(edited).unwrap();
        let stale = store
            .automation_blueprint_draft(&intake.candidate_id)
            .unwrap()
            .unwrap();
        assert!(
            assess_stored_blueprint(&store, stale, "es-419").is_err(),
            "fixture must reproduce the stale-blueprint error"
        );
        let block = |id: &str, day: &str| TimelineBlockV1 {
            id: id.into(),
            start: format!("2026-08-{day}T10:00:00Z"),
            end: format!("2026-08-{day}T10:30:00Z"),
            duration_seconds: 1_800,
            app: "Sheets".into(),
            title: None,
            activity_label: Some(intake.candidate_label.clone()),
            category: "admin".into(),
            confidence: 1.0,
            afk: false,
            source: "window".into(),
            check_in_id: None,
            classification_source: "rule".into(),
            rule_id: Some("rule-1".into()),
            correctable: true,
            context_domain: None,
            context_project: None,
            case_refs: Vec::new(),
        };
        let blocks = vec![block("a", "01"), block("b", "02"), block("c", "03")];
        let diagnostic = create_diagnostic(
            &blocks,
            &[],
            3.0,
            &SettingsV1::default(),
            std::slice::from_ref(&edited),
        );
        let health = crate::capture_health::capture_health(&blocks, false, &[], &[]);
        let readiness =
            diagnostic_readiness(&store, &diagnostic, &health, &blocks, &[edited], "es-419")
                .unwrap();
        assert!(readiness.level < 4);
    }

    #[test]
    fn concurrent_pause_and_resume_cannot_mix_watcher_and_pause_state() {
        let directory = TempDir::new().unwrap();
        let store = Arc::new(LocalStore::open(&directory.path().join("tracking.sqlite")).unwrap());
        let gate = Arc::new(CaptureGate::new());
        let capturing = Arc::new(AtomicBool::new(true));
        let (pause_stopped, stopped) = mpsc::channel();
        let (finish_pause, finish) = mpsc::channel();
        let (resume_entered, entered) = mpsc::channel();
        let pause = {
            let gate = Arc::clone(&gate);
            let store = Arc::clone(&store);
            let capturing = Arc::clone(&capturing);
            std::thread::spawn(move || {
                let operation = gate.tracking_operation().unwrap();
                capturing.store(false, Ordering::SeqCst);
                pause_stopped.send(()).unwrap();
                finish.recv().unwrap();
                operation.ensure_current().unwrap();
                store
                    .set_paused_until(Some("2099-01-01T00:00:00Z"))
                    .unwrap();
            })
        };
        stopped
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        let resume = {
            let gate = Arc::clone(&gate);
            let store = Arc::clone(&store);
            let capturing = Arc::clone(&capturing);
            std::thread::spawn(move || {
                let operation = gate.tracking_operation().unwrap();
                resume_entered.send(()).unwrap();
                operation.ensure_current().unwrap();
                capturing.store(true, Ordering::SeqCst);
                store.set_paused_until(None).unwrap();
            })
        };
        assert!(entered
            .recv_timeout(std::time::Duration::from_millis(50))
            .is_err());
        finish_pause.send(()).unwrap();
        pause.join().unwrap();
        resume.join().unwrap();
        assert!(capturing.load(Ordering::SeqCst));
        assert!(store.paused_until().unwrap().is_none());
    }

    #[test]
    fn a_queued_tracking_transition_is_cancelled_by_delete_generation() {
        let gate = Arc::new(CaptureGate::new());
        let first = gate.tracking_operation().unwrap();
        let queued_gate = Arc::clone(&gate);
        let queued = std::thread::spawn(move || queued_gate.tracking_operation().is_err());
        gate.cancelling.store(true, Ordering::Release);
        gate.generation.fetch_add(1, Ordering::AcqRel);
        drop(first);
        assert!(queued.join().unwrap());
    }

    #[test]
    fn delayed_tray_failure_cannot_reintroduce_state_after_deletion() {
        let directory = TempDir::new().unwrap();
        let store = LocalStore::open(&directory.path().join("test.sqlite")).unwrap();
        let gate = CaptureGate::new();
        let original_generation = gate.current_generation();
        record_native_action_error(&store, &gate, original_generation).unwrap();
        store.delete_all().unwrap();
        gate.generation.fetch_add(1, Ordering::AcqRel);
        assert!(record_native_action_error(&store, &gate, original_generation).is_err());
        assert!(store.get_value("native_action_error").unwrap().is_none());
    }

    #[test]
    fn capture_gap_notice_reports_a_lost_stretch_once_and_ignores_quits_and_short_gaps() {
        use crate::runtime_sessions::{close_session, Heartbeat, RuntimeStateV1};
        let directory = TempDir::new().unwrap();
        let store = LocalStore::open(&directory.path().join("gaps.sqlite")).unwrap();
        let mut settings = store.settings().unwrap();
        settings.timezone = "UTC".into();
        settings.work_schedule.start = "00:00".into();
        settings.work_schedule.end = "23:59".into();
        settings.work_schedule.days = (0..7).collect();
        store.save_settings(&settings).unwrap();
        let state = RuntimeStateV1 {
            window_status: "running".into(),
            afk_status: "running".into(),
            capture_issue: None,
            paused: false,
        };
        let at =
            |minutes: i64| parse_utc("2026-11-23T10:00:00Z").unwrap() + Duration::minutes(minutes);
        // A quit followed by a restart is deliberate: no notice.
        Heartbeat::default()
            .tick(&store, at(0), std::time::Instant::now(), &state)
            .unwrap();
        close_session(&store, at(1)).unwrap();
        Heartbeat::default()
            .tick(&store, at(180), std::time::Instant::now(), &state)
            .unwrap();
        assert!(capture_gap_notice_inner(&store).unwrap().is_none());
        // The process dies without quitting (session left open); 30 min later: too short.
        Heartbeat::default()
            .tick(&store, at(210), std::time::Instant::now(), &state)
            .unwrap();
        assert!(capture_gap_notice_inner(&store).unwrap().is_none());
        // Dies again; two hours later the notice appears, until it is dismissed.
        Heartbeat::default()
            .tick(&store, at(330), std::time::Instant::now(), &state)
            .unwrap();
        let notice = capture_gap_notice_inner(&store).unwrap().unwrap();
        assert_eq!(notice.start, at(210).to_rfc3339());
        assert_eq!(notice.end, at(330).to_rfc3339());
        assert_eq!(notice.schedule_seconds, 7_200);
        store
            .set_value(CAPTURE_GAP_NOTICE_KEY, &notice.end)
            .unwrap();
        assert!(capture_gap_notice_inner(&store).unwrap().is_none());
    }

    #[test]
    fn labeling_an_episode_persists_overrides_keeps_confirmed_blocks_and_undoes_cleanly() {
        let directory = TempDir::new().unwrap();
        let store = LocalStore::open(&directory.path().join("label.sqlite")).unwrap();
        let block = |id: &str, start: &str, end: &str, app: &str| TimelineBlockV1 {
            id: id.into(),
            start: start.into(),
            end: end.into(),
            duration_seconds: (parse_utc(end).unwrap() - parse_utc(start).unwrap()).num_seconds(),
            app: app.into(),
            title: None,
            activity_label: None,
            category: "admin".into(),
            confidence: 0.7,
            afk: false,
            source: "window".into(),
            check_in_id: None,
            classification_source: "builtin".into(),
            rule_id: None,
            correctable: true,
            context_domain: None,
            context_project: None,
            case_refs: Vec::new(),
        };
        let prior = ClassificationOverrideV1 {
            block_id: "w2".into(),
            event_start: "2026-11-21T10:06:00Z".into(),
            event_end: "2026-11-21T10:07:00Z".into(),
            category: "communication".into(),
            activity_label: None,
            created_at: "2026-11-21T09:00:00Z".into(),
            updated_at: "2026-11-21T09:00:00Z".into(),
        };
        store
            .save_classification_overrides(std::slice::from_ref(&prior))
            .unwrap();
        let mut blocks = vec![
            block(
                "w1",
                "2026-11-21T10:00:00Z",
                "2026-11-21T10:06:00Z",
                "Excel",
            ),
            // A brief interruption the person already classified, absorbed by the episode.
            block(
                "w2",
                "2026-11-21T10:06:00Z",
                "2026-11-21T10:07:00Z",
                "Slack",
            ),
            block(
                "w3",
                "2026-11-21T10:07:00Z",
                "2026-11-21T10:15:00Z",
                "Excel",
            ),
        ];
        blocks[1].category = "communication".into();
        blocks[1].classification_source = "override".into();
        let suggestions = episode_suggestions(&blocks);
        assert_eq!(suggestions.len(), 1);
        assert_eq!(suggestions[0].block_ids, vec!["w1", "w2", "w3"]);

        let input = crate::models::LabelEpisodeInputV1 {
            from: "2026-11-21T00:00:00Z".into(),
            to: "2026-11-22T00:00:00Z".into(),
            block_ids: suggestions[0].block_ids.clone(),
            category: "admin".into(),
            activity_label: "Conciliar pagos".into(),
        };
        input.validate().unwrap();
        let operation =
            label_episode_inner(&store, &blocks, &input, "2026-11-21T18:00:00Z").unwrap();
        assert_eq!(operation.block_ids, vec!["w1", "w3"]);
        let stored = store.classification_overrides().unwrap();
        let by_id = |id: &str| stored.iter().find(|item| item.block_id == id).cloned();
        assert_eq!(
            by_id("w1").unwrap().activity_label.as_deref(),
            Some("Conciliar pagos")
        );
        assert_eq!(
            by_id("w3").unwrap().activity_label.as_deref(),
            Some("Conciliar pagos")
        );
        assert_eq!(
            by_id("w2").unwrap(),
            prior,
            "a confirmed block must not be overwritten"
        );

        // Undo goes through the same store call as `undo_review_operation`.
        store
            .delete_classification_overrides(&operation.block_ids)
            .unwrap();
        assert_eq!(store.classification_overrides().unwrap(), vec![prior]);

        let missing = crate::models::LabelEpisodeInputV1 {
            block_ids: vec!["gone".into()],
            ..input
        };
        assert!(episode_overrides(&blocks, &missing, "2026-11-21T18:00:00Z").is_err());
        let unlabeled = crate::models::LabelEpisodeInputV1 {
            activity_label: "  ".into(),
            ..missing
        };
        assert!(unlabeled.validate().is_err());
    }

    #[test]
    fn ocel_export_contents_parse_and_reference_known_objects() {
        let block = TimelineBlockV1 {
            id: "w1".into(),
            start: "2026-11-21T10:00:00Z".into(),
            end: "2026-11-21T10:10:00Z".into(),
            duration_seconds: 600,
            app: "Excel".into(),
            title: Some("Nómina confidencial".into()),
            activity_label: Some("Conciliar pagos".into()),
            category: "admin".into(),
            confidence: 1.0,
            afk: false,
            source: "window".into(),
            check_in_id: None,
            classification_source: "rule".into(),
            rule_id: Some("r".into()),
            correctable: true,
            context_domain: None,
            context_project: None,
            case_refs: Vec::new(),
        };
        let contents = ocel_contents(&[block]).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&contents).unwrap();
        assert_eq!(parsed["events"][0]["type"], "conciliar pagos");
        assert_eq!(
            parsed["events"][0]["relationships"][0]["objectId"],
            "task:conciliar pagos"
        );
        assert!(!contents.contains("Nómina confidencial"));
    }

    #[test]
    fn cached_observed_episodes_reach_the_blueprint_without_opening_the_gate() {
        use crate::blueprint::{
            DataSensitivityV1, SideEffectLevelV1, StepBoundaryV1, StepDispositionV1,
            VerificationModeV1,
        };
        let (_directory, store, intake) = blueprint_command_fixture();
        let candidate_id = intake.candidate_id.clone();
        // A complete draft with an automatable step: only confirmed repetitions are missing.
        let mut draft = ephemeral_draft(&intake);
        draft.runs_per_week = Some(5);
        draft.step_boundaries = vec![StepBoundaryV1 {
            step_id: "step-01".into(),
            disposition: StepDispositionV1::Automatable,
            rationale: Some("Reglas deterministas".into()),
        }];
        draft.data_sensitivity = DataSensitivityV1::Low;
        draft.side_effect_level = SideEffectLevelV1::Reversible;
        draft.verification_mode = VerificationModeV1::EveryRun;
        draft.verification_minutes_per_run = Some(5);
        draft.recovery_plan = Some("Restaurar el reporte anterior".into());

        let evidence = crate::episodes::ObservedEvidenceV1 {
            episodes: 40,
            observed_days: 20,
            median_minutes: 14.0,
            variants: Some(1),
            top_variant_share: Some(1.0),
            top_variant_steps: vec!["mail.google.com".into(), "excel".into()],
            cases: None,
        };
        store
            .replace_candidate_observed_evidence(
                &[(candidate_id.clone(), evidence.clone())],
                "2026-11-21T12:00:00Z",
            )
            .unwrap();
        let observed_only = assess_with_store(&store, draft.clone(), &intake, "es-419").unwrap();
        let cached = observed_only.evidence.observed_episodes.as_ref().unwrap();
        assert_eq!(cached.evidence, evidence);
        assert_eq!(cached.computed_at, "2026-11-21T12:00:00Z");
        assert_eq!(observed_only.completeness.score, 100);
        // Abundant observed episodes never replace confirmed repetitions.
        assert_eq!(observed_only.status, BlueprintStatusV1::Draft);

        // Positive control: two confirmed repetitions on different days open the gate.
        for (position, start) in [(1, "2025-01-06T10:00:00Z"), (2, "2025-01-07T10:00:00Z")] {
            let checkin = CheckInV1 {
                id: format!("gate-control-{position}"),
                interval_start: start.into(),
                interval_end: (parse_utc(start).unwrap() + Duration::minutes(15)).to_rfc3339(),
                reason: "ambiguous".into(),
                status: "pending".into(),
                activity_label: None,
                category: None,
                project: None,
                repetitive: None,
                rules_clear: None,
                created_at: start.into(),
                answered_at: None,
            };
            store.create_checkin(&checkin).unwrap();
            store
                .answer_checkin(&crate::models::CheckInAnswer {
                    id: checkin.id,
                    activity_label: intake.candidate_label.clone(),
                    category: "admin".into(),
                    project: None,
                    repetitive: true,
                    rules_clear: true,
                })
                .unwrap();
        }
        let confirmed = assess_with_store(&store, draft, &intake, "es-419").unwrap();
        assert_eq!(confirmed.status, BlueprintStatusV1::Ready);
        assert_eq!(
            confirmed.estimates.confidence,
            assess_blueprint(
                confirmed.draft.clone(),
                &intake,
                2,
                2,
                2.0,
                2.0,
                1.0,
                "es-419"
            )
            .unwrap()
            .estimates
            .confidence,
            "observed episodes must not change confidence"
        );

        store
            .replace_candidate_observed_evidence(&[], "2026-11-22T12:00:00Z")
            .unwrap();
        assert!(store
            .candidate_observed_evidence(&candidate_id)
            .unwrap()
            .is_none());
        store
            .replace_candidate_observed_evidence(
                &[(candidate_id.clone(), evidence)],
                "2026-11-22T12:00:00Z",
            )
            .unwrap();
        store.delete_all().unwrap();
        assert!(store
            .candidate_observed_evidence(&candidate_id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn save_rejects_invalid_locale_without_persisting_a_draft() {
        let (_directory, store, intake) = blueprint_command_fixture();
        let candidate_id = intake.candidate_id.clone();
        let input = SaveAutomationBlueprintInputV1 {
            draft: ephemeral_draft(&intake),
            expected_revision: None,
        };

        let error =
            save_automation_blueprint_inner(&store, &CaptureGate::new(), input, "unsupported")
                .unwrap_err();

        assert_eq!(error, "El idioma del blueprint no es compatible");
        assert!(store
            .automation_blueprint_draft(&candidate_id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn refresh_rejects_invalid_locale_without_changing_the_saved_revision() {
        let (_directory, store, intake) = blueprint_command_fixture();
        let draft = ephemeral_draft(&intake);
        let BlueprintStoreResult::Applied(saved) = store
            .save_automation_blueprint_draft(draft, 0, &intake)
            .unwrap()
        else {
            panic!("expected a saved draft")
        };

        let error = refresh_automation_blueprint_source_inner(
            &store,
            &CaptureGate::new(),
            &intake.candidate_id,
            saved.revision,
            "pt-BR",
        )
        .unwrap_err();

        assert_eq!(error, "El idioma del blueprint no es compatible");
        assert_eq!(
            store
                .automation_blueprint_draft(&intake.candidate_id)
                .unwrap()
                .unwrap(),
            saved
        );
    }

    #[test]
    fn external_allowlist_does_not_accept_lookalike_hosts() {
        let url = Url::parse("https://chatgpt.com.evil.test").unwrap();
        assert!(!["chatgpt.com", "claude.ai"].contains(&url.host_str().unwrap()));
    }

    #[test]
    fn csv_quotes_sensitive_fields() {
        assert_eq!(csv_escape("Focus, \"deep\""), "\"Focus, \"\"deep\"\"\"");
    }

    #[test]
    fn csv_neutralizes_spreadsheet_formulas() {
        assert_eq!(
            csv_escape("=HYPERLINK(\"https://evil.test\")"),
            "\"'=HYPERLINK(\"\"https://evil.test\"\")\""
        );
        assert_eq!(csv_escape("+1+1"), "'+1+1");
    }

    #[test]
    fn status_is_observational_and_never_spawns_watchers() {
        let temp = TempDir::new().unwrap();
        let store = Arc::new(LocalStore::open(&temp.path().join("enso-time.sqlite")).unwrap());
        let mut settings = SettingsV1::default();
        settings.onboarding_completed = true;
        store.save_settings(&settings).unwrap();
        let activity = Arc::new(
            ActivityWatchRuntime::start(
                &temp.path().join("activity"),
                temp.path().join("empty-resources"),
            )
            .unwrap(),
        );
        let capture_gate = Arc::new(CaptureGate::new());
        let connector_gateway = Arc::new(crate::connectors::ConnectorGateway::new(
            Arc::clone(&store),
            Arc::clone(&capture_gate),
        ));
        let state = AppState {
            scheduler: SchedulerHandle {
                state: Mutex::new(SchedulerState {
                    stop_sender: None,
                    thread: None,
                }),
            },
            capture_gate,
            store,
            activity: Arc::clone(&activity),
            app_data_dir: temp.path().join("app-data"),
            connector_gateway,
        };

        assert_eq!(activity.test_managed_watcher_pids(), (None, None));
        let snapshot = status(&state).unwrap();
        assert!(!snapshot.running);
        assert_eq!(activity.test_managed_watcher_pids(), (None, None));
        activity.shutdown().unwrap();
    }

    #[test]
    fn scheduler_shutdown_is_prompt_idempotent_and_joins_thread() {
        let ticks = Arc::new(AtomicUsize::new(0));
        let worker_ticks = Arc::clone(&ticks);
        let held_runtime = Arc::new(());
        let worker_runtime = Arc::clone(&held_runtime);
        let scheduler = spawn_scheduler(
            move || {
                let _ = &worker_runtime;
                worker_ticks.fetch_add(1, Ordering::Release);
                Ok(())
            },
            std::time::Duration::from_secs(30),
        )
        .unwrap();
        for _ in 0..100 {
            if ticks.load(Ordering::Acquire) > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(ticks.load(Ordering::Acquire) > 0);

        scheduler.shutdown().unwrap();
        scheduler.shutdown().unwrap();
        assert_eq!(Arc::strong_count(&held_runtime), 1);
        let stopped_at = ticks.load(Ordering::Acquire);
        std::thread::sleep(std::time::Duration::from_millis(25));
        assert_eq!(ticks.load(Ordering::Acquire), stopped_at);
    }

    #[test]
    fn confirmed_delete_cancels_inflight_tick_before_any_late_write_or_restart() {
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("enso-time.sqlite");
        let store = Arc::new(LocalStore::open(&store_path).unwrap());
        let mut settings = SettingsV1::default();
        settings.onboarding_completed = true;
        store.save_settings(&settings).unwrap();
        let private_checkin = CheckInV1 {
            id: "private-checkin".into(),
            interval_start: "2026-08-21T12:00:00Z".into(),
            interval_end: "2026-08-21T12:15:00Z".into(),
            reason: "unknown".into(),
            status: "pending".into(),
            activity_label: Some("private-checkin-marker".into()),
            category: None,
            project: None,
            repetitive: None,
            rules_clear: None,
            created_at: "2026-08-21T12:15:00Z".into(),
            answered_at: None,
        };
        store.create_checkin(&private_checkin).unwrap();
        let private_workflow = WorkflowIntakeV1 {
            id: "private-workflow".into(),
            candidate_id: "candidate-private".into(),
            candidate_label: "private-workflow-marker".into(),
            trigger: "Cada viernes".into(),
            tools: vec!["Sheets".into()],
            steps: vec!["Extraer datos".into()],
            human_decisions: "Aprobar excepciones".into(),
            inputs: "Ventas".into(),
            desired_output: "Reporte".into(),
            frequency: "Semanal".into(),
            minutes_per_run: 45,
            pain_points: "Trabajo manual".into(),
            created_at: "2025-01-01T10:00:00Z".into(),
            updated_at: "2025-01-02T10:00:00Z".into(),
        };
        let private_candidate_id =
            crate::models::automation_candidate_id(&private_workflow.candidate_label);
        let mut private_workflow = private_workflow;
        private_workflow.candidate_id = private_candidate_id;
        store
            .save_workflow_intake(private_workflow.clone())
            .unwrap();

        let activity = Arc::new(
            ActivityWatchRuntime::start(
                &temp.path().join("activity"),
                temp.path().join("empty-resources"),
            )
            .unwrap(),
        );
        activity
            .seed_test_activity("private-activity-marker")
            .unwrap();
        let profile = activity.test_profile_root();
        let queue = profile.join("data/activitywatch/aw-client/queued");
        let logs = profile.join("home/Library/Logs/activitywatch");
        let diagnostic = profile.join("diagnostics/private.stderr.log");
        std::fs::create_dir_all(&queue).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(queue.join("private.queue"), "private-queue-marker").unwrap();
        std::fs::write(logs.join("private.log"), "private-log-marker").unwrap();
        std::fs::write(&diagnostic, "private-diagnostic-marker").unwrap();

        let capture_gate = Arc::new(CaptureGate::new());
        let tick_gate = Arc::clone(&capture_gate);
        let tick_store = Arc::clone(&store);
        let tick_activity = Arc::clone(&activity);
        let late_writes = Arc::new(AtomicUsize::new(0));
        let late_restarts = Arc::new(AtomicUsize::new(0));
        let tick_late_writes = Arc::clone(&late_writes);
        let tick_late_restarts = Arc::clone(&late_restarts);
        let (started_sender, started_receiver) = mpsc::channel();
        let tick = std::thread::spawn(move || {
            let operation = tick_gate.operation().unwrap();
            started_sender.send(()).unwrap();
            while operation.ensure_current().is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if operation.ensure_current().is_ok() {
                tick_late_restarts.fetch_add(1, Ordering::Release);
                let _ = tick_activity.start_watchers(false);
                tick_late_writes.fetch_add(1, Ordering::Release);
                let _ = tick_store.create_checkin(&private_checkin);
                let _ = tick_store.save_workflow_intake(private_workflow);
            }
        });
        started_receiver.recv().unwrap();

        delete_all_data_inner(&store, &activity, &capture_gate).unwrap();
        tick.join().unwrap();

        assert_eq!(late_writes.load(Ordering::Acquire), 0);
        assert_eq!(late_restarts.load(Ordering::Acquire), 0);
        assert!(store.checkins().unwrap().is_empty());
        assert!(store.list_workflow_intakes().unwrap().is_empty());
        assert!(activity.test_activity_is_empty().unwrap());
        assert!(activity.test_watchers_are_stopped());
        assert!(!queue.exists());
        assert!(!logs.exists());
        assert!(!diagnostic.exists());
        for (path, marker) in [
            (store_path.clone(), b"private-checkin-marker".as_slice()),
            (store_path, b"private-workflow-marker".as_slice()),
            (
                activity.test_database_path(),
                b"private-activity-marker".as_slice(),
            ),
        ] {
            let bytes = std::fs::read(path).unwrap();
            assert!(!bytes.windows(marker.len()).any(|window| window == marker));
        }
    }

    #[test]
    fn later_successful_delete_invalidates_an_earlier_failed_rollback() {
        let temp = TempDir::new().unwrap();
        let store = Arc::new(LocalStore::open(&temp.path().join("enso-time.sqlite")).unwrap());
        let mut settings = SettingsV1::default();
        settings.onboarding_completed = true;
        store.save_settings(&settings).unwrap();
        let activity = Arc::new(
            ActivityWatchRuntime::start(
                &temp.path().join("activity"),
                temp.path().join("empty-resources"),
            )
            .unwrap(),
        );
        let capture_gate = Arc::new(CaptureGate::new());
        let second_completed = Arc::new(AtomicBool::new(false));
        let post_second_restarts = Arc::new(AtomicUsize::new(0));
        let post_second_writes = Arc::new(AtomicUsize::new(0));
        let (first_has_gate_sender, first_has_gate_receiver) = mpsc::channel();
        let (allow_failure_sender, allow_failure_receiver) = mpsc::channel();
        let (second_done_sender, second_done_receiver) = mpsc::channel();

        let first_store = Arc::clone(&store);
        let first_activity = Arc::clone(&activity);
        let first_gate = Arc::clone(&capture_gate);
        let first_second_completed = Arc::clone(&second_completed);
        let first_post_restarts = Arc::clone(&post_second_restarts);
        let first_post_writes = Arc::clone(&post_second_writes);
        let first = std::thread::spawn(move || {
            run_exclusive_delete(
                &first_activity,
                &first_gate,
                || {
                    first_has_gate_sender.send(()).unwrap();
                    allow_failure_receiver.recv().unwrap();
                    (Err("forced first-delete failure".into()), ())
                },
                |_| {
                    // With the old ordering, the second delete could complete while
                    // this rollback was pending. Waiting briefly makes that unsafe
                    // ordering deterministic without allowing it in the fixed code.
                    let completed_during_rollback = second_done_receiver
                        .recv_timeout(std::time::Duration::from_secs(1))
                        .is_ok()
                        || first_second_completed.load(Ordering::Acquire);
                    if completed_during_rollback {
                        first_post_restarts.fetch_add(1, Ordering::Release);
                    }
                    let stale = CheckInV1 {
                        id: "stale-rollback".into(),
                        interval_start: "2026-08-21T12:00:00Z".into(),
                        interval_end: "2026-08-21T12:15:00Z".into(),
                        reason: "unknown".into(),
                        status: "pending".into(),
                        activity_label: Some("stale-rollback-marker".into()),
                        category: None,
                        project: None,
                        repetitive: None,
                        rules_clear: None,
                        created_at: "2026-08-21T12:15:00Z".into(),
                        answered_at: None,
                    };
                    first_store.create_checkin(&stale).unwrap();
                    if completed_during_rollback {
                        first_post_writes.fetch_add(1, Ordering::Release);
                    }
                },
            )
        });
        first_has_gate_receiver.recv().unwrap();

        let second_store = Arc::clone(&store);
        let second_activity = Arc::clone(&activity);
        let second_gate = Arc::clone(&capture_gate);
        let second_completed_flag = Arc::clone(&second_completed);
        let second = std::thread::spawn(move || {
            let result = delete_all_data_inner(&second_store, &second_activity, &second_gate);
            second_completed_flag.store(true, Ordering::Release);
            let _ = second_done_sender.send(());
            result
        });
        for _ in 0..1_000 {
            if capture_gate.exclusive_request_count() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(capture_gate.exclusive_request_count(), 2);
        allow_failure_sender.send(()).unwrap();

        assert!(first.join().unwrap().is_err());
        second.join().unwrap().unwrap();
        assert!(second_completed.load(Ordering::Acquire));
        assert_eq!(post_second_restarts.load(Ordering::Acquire), 0);
        assert_eq!(post_second_writes.load(Ordering::Acquire), 0);
        assert!(store.checkins().unwrap().is_empty());
        assert!(activity.test_watchers_are_stopped());
    }

    #[test]
    fn delayed_bootstrap_reloads_settings_after_confirmed_delete() {
        let temp = TempDir::new().unwrap();
        let store = Arc::new(LocalStore::open(&temp.path().join("enso-time.sqlite")).unwrap());
        let mut settings = SettingsV1::default();
        settings.onboarding_completed = true;
        store.save_settings(&settings).unwrap();
        let activity = Arc::new(
            ActivityWatchRuntime::start(
                &temp.path().join("activity"),
                temp.path().join("empty-resources"),
            )
            .unwrap(),
        );
        activity
            .seed_test_activity("delayed-bootstrap-private-marker")
            .unwrap();
        let queue = activity
            .test_profile_root()
            .join("data/activitywatch/aw-client/queued");
        std::fs::create_dir_all(&queue).unwrap();
        std::fs::write(queue.join("private.queue"), "private-bootstrap-queue").unwrap();
        let capture_gate = Arc::new(CaptureGate::new());
        let (release_sender, release_receiver) = mpsc::channel();

        let bootstrap_store = Arc::clone(&store);
        let bootstrap_activity = Arc::clone(&activity);
        let bootstrap_gate = Arc::clone(&capture_gate);
        let bootstrap = std::thread::spawn(move || {
            release_receiver.recv().unwrap();
            bootstrap_watchers_if_current(&bootstrap_store, &bootstrap_activity, &bootstrap_gate)
        });

        delete_all_data_inner(&store, &activity, &capture_gate).unwrap();
        release_sender.send(()).unwrap();
        bootstrap.join().unwrap().unwrap();

        assert!(!store.settings().unwrap().onboarding_completed);
        assert!(store.checkins().unwrap().is_empty());
        assert!(activity.test_activity_is_empty().unwrap());
        assert!(activity.test_watchers_are_stopped());
        assert_eq!(activity.capture_issue(), None);
        assert!(!queue.exists());
    }

    #[test]
    fn json_export_includes_saved_workflow_intakes() {
        let temp = TempDir::new().unwrap();
        let store = LocalStore::open(&temp.path().join("enso-time.sqlite")).unwrap();
        let workflow = WorkflowIntakeV1 {
            id: "workflow-export".into(),
            candidate_id: crate::models::automation_candidate_id("Preparar reporte"),
            candidate_label: "Preparar reporte".into(),
            trigger: "Cada viernes".into(),
            tools: vec!["Sheets".into()],
            steps: vec!["Extraer datos".into()],
            human_decisions: "Aprobar excepciones".into(),
            inputs: "Ventas".into(),
            desired_output: "Reporte aprobado".into(),
            frequency: "Semanal".into(),
            minutes_per_run: 45,
            pain_points: "Trabajo manual".into(),
            created_at: "2025-01-01T10:00:00Z".into(),
            updated_at: "2025-01-02T10:00:00Z".into(),
        };
        let capture_gate = CaptureGate::new();
        save_workflow_intake_inner(&store, &capture_gate, workflow).unwrap();
        let workflows = list_workflow_intakes_inner(&store, &capture_gate).unwrap();
        assert!(!store.settings().unwrap().onboarding_completed);
        let raw_timeline = TimelineBlockV1 {
            id: "timeline-private".into(),
            start: "2025-01-01T10:00:00Z".into(),
            end: "2025-01-01T10:15:00Z".into(),
            duration_seconds: 900,
            app: "Browser".into(),
            title: Some("private-raw-window-title".into()),
            activity_label: None,
            category: "admin".into(),
            confidence: 0.8,
            afk: false,
            source: "window".into(),
            check_in_id: None,
            classification_source: "builtin".into(),
            rule_id: None,
            correctable: true,
            context_domain: None,
            context_project: None,
            case_refs: Vec::new(),
        };
        let exported = json_export(
            &SettingsV1::default(),
            &[],
            &[raw_timeline],
            &workflows,
            &[],
            &[],
            &[],
            &Utc::now(),
        )
        .unwrap();
        let json: serde_json::Value = serde_json::from_str(&exported).unwrap();
        assert_eq!(json["schemaVersion"], 2);
        assert_eq!(json["workflows"][0]["id"], "workflow-export");
        assert_eq!(json["workflows"][0]["minutesPerRun"], 45);
        assert!(json["workflows"][0].get("candidate_id").is_none());
        assert!(json["timeline"][0].get("title").is_none());
        assert!(!exported.contains("private-raw-window-title"));
        assert!(json["deletionBoundary"].as_str().unwrap().contains("fuera"));
    }

    #[test]
    fn private_export_files_are_create_new_and_owner_only() {
        let directory = TempDir::new().unwrap();
        let export_dir = directory.path().join("exports");
        create_private_directory(&export_dir).unwrap();
        let path = export_dir.join("blueprint.json");
        write_private_new_file(&path, b"private-export").unwrap();
        assert!(write_private_new_file(&path, b"overwrite").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"private-export");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&export_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
