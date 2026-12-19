//! Screenshots kept on this computer when `deepCapture.screenshotStorage` is
//! `local`. Each capture is two files in `<app data>/screenshots`: the JPEG and
//! a JSON sidecar with its metadata and redacted OCR text. The sidecar is
//! written last, so a capture interrupted halfway never shows up in the list
//! and the next purge removes the orphaned image.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const SCREENSHOT_DIR: &str = "screenshots";
const IMAGE_EXTENSION: &str = "jpg";
const METADATA_EXTENSION: &str = "json";
/// Stored value of the pause switch in the local key-value store.
pub const PAUSED_KEY: &str = "screenshot_capture_paused";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotV1 {
    pub id: String,
    pub captured_at: String,
    pub app: String,
    /// Full OCR text after `redact_sensitive_text`. The image itself is not redacted.
    pub ocr_text: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotStatusV1 {
    pub mode: String,
    pub enabled: bool,
    pub paused: bool,
    /// macOS Screen Recording permission: `granted`, `required` or `unsupported`.
    /// Without `granted` nothing is captured, whatever the settings say.
    pub permission: String,
    /// Why nothing is captured right now even with permission and captures on:
    /// `none`, `outside-schedule` or `tracking-paused`.
    pub waiting: String,
    pub retention_days: u16,
    pub count: usize,
    pub total_bytes: u64,
}

pub fn directory(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(SCREENSHOT_DIR)
}

fn valid_id(id: &str) -> Result<Uuid, String> {
    Uuid::parse_str(id).map_err(|_| "La captura no existe".to_string())
}

fn image_path(dir: &Path, id: &Uuid) -> PathBuf {
    dir.join(format!("{id}.{IMAGE_EXTENSION}"))
}

fn metadata_path(dir: &Path, id: &Uuid) -> PathBuf {
    dir.join(format!("{id}.{METADATA_EXTENSION}"))
}

pub fn save(
    dir: &Path,
    captured_at: DateTime<Utc>,
    app: &str,
    ocr_text: &str,
    image: &[u8],
) -> Result<ScreenshotV1, String> {
    fs::create_dir_all(dir)
        .map_err(|error| format!("No se pudo crear la carpeta de capturas: {error}"))?;
    let id = Uuid::new_v4();
    fs::write(image_path(dir, &id), image)
        .map_err(|error| format!("No se pudo guardar la captura: {error}"))?;
    let screenshot = ScreenshotV1 {
        id: id.to_string(),
        captured_at: captured_at.to_rfc3339(),
        app: app.to_string(),
        ocr_text: crate::intelligence::redact_sensitive_text(ocr_text),
        bytes: image.len() as u64,
    };
    let metadata = serde_json::to_vec(&screenshot).map_err(|error| error.to_string())?;
    fs::write(metadata_path(dir, &id), metadata)
        .map_err(|error| format!("No se pudo guardar la captura: {error}"))?;
    Ok(screenshot)
}

/// Newest first. Unreadable sidecars are skipped rather than failing the list.
pub fn list(dir: &Path) -> Result<Vec<ScreenshotV1>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("No se pudo leer la carpeta de capturas: {error}")),
    };
    let mut screenshots: Vec<ScreenshotV1> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext == METADATA_EXTENSION)
        })
        .filter_map(|path| fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<ScreenshotV1>(&bytes).ok())
        .filter(|screenshot| valid_id(&screenshot.id).is_ok())
        .collect();
    screenshots.sort_by(|left, right| right.captured_at.cmp(&left.captured_at));
    Ok(screenshots)
}

pub fn read_image(dir: &Path, id: &str) -> Result<Vec<u8>, String> {
    let id = valid_id(id)?;
    if !metadata_path(dir, &id).exists() {
        return Err("La captura no existe".into());
    }
    fs::read(image_path(dir, &id)).map_err(|_| "La captura no existe".to_string())
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("No se pudo borrar la captura: {error}")),
    }
}

pub fn delete(dir: &Path, id: &str) -> Result<(), String> {
    let id = valid_id(id)?;
    // Sidecar first: once it is gone the capture no longer lists, even if the
    // image removal fails and is left for the next purge.
    remove_if_present(&metadata_path(dir, &id))?;
    remove_if_present(&image_path(dir, &id))
}

/// Removes every file this module owns, including orphaned images.
pub fn delete_all(dir: &Path) -> Result<usize, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(format!("No se pudo leer la carpeta de capturas: {error}")),
    };
    let mut removed = 0;
    for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
        if owned_file_id(&path).is_some() {
            remove_if_present(&path)?;
            if path
                .extension()
                .is_some_and(|ext| ext == METADATA_EXTENSION)
            {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// `<uuid>.jpg` or `<uuid>.json`: anything else in the folder is left alone.
fn owned_file_id(path: &Path) -> Option<Uuid> {
    let extension = path.extension()?.to_str()?;
    if extension != IMAGE_EXTENSION && extension != METADATA_EXTENSION {
        return None;
    }
    Uuid::parse_str(path.file_stem()?.to_str()?).ok()
}

/// Deletes captures older than `retention_days` and images whose sidecar is
/// missing. Returns how many captures were removed.
pub fn purge(dir: &Path, now: DateTime<Utc>, retention_days: u16) -> Result<usize, String> {
    let cutoff = now - Duration::days(i64::from(retention_days));
    let captures: Vec<ScreenshotV1> = list(dir)?;
    let mut removed = 0;
    for screenshot in &captures {
        let expired = DateTime::parse_from_rfc3339(&screenshot.captured_at)
            .map(|captured| captured.with_timezone(&Utc) < cutoff)
            .unwrap_or(true);
        if expired {
            delete(dir, &screenshot.id)?;
            removed += 1;
        }
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(removed);
    };
    for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
        let is_image = path.extension().is_some_and(|ext| ext == IMAGE_EXTENSION);
        if let (true, Some(id)) = (is_image, owned_file_id(&path)) {
            if !metadata_path(dir, &id).exists() {
                remove_if_present(&path)?;
            }
        }
    }
    Ok(removed)
}

/// Mirrors the gates in `scheduler_tick`: a paused tracker or a time outside the
/// work schedule skips captures even when they are on and allowed.
pub fn capture_waiting(running: bool, inside_schedule: bool) -> &'static str {
    if !running {
        "tracking-paused"
    } else if !inside_schedule {
        "outside-schedule"
    } else {
        "none"
    }
}

pub fn status(
    dir: &Path,
    settings: &crate::models::SettingsV1,
    paused: bool,
    permission: &str,
    waiting: &str,
) -> Result<ScreenshotStatusV1, String> {
    let screenshots = list(dir)?;
    Ok(ScreenshotStatusV1 {
        mode: settings.deep_capture.screenshot_storage.clone(),
        enabled: settings.deep_capture.screenshots.enabled,
        paused,
        permission: permission.to_string(),
        waiting: waiting.to_string(),
        retention_days: settings.deep_capture.screenshot_retention_days,
        count: screenshots.len(),
        total_bytes: screenshots.iter().map(|screenshot| screenshot.bytes).sum(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SettingsV1;

    fn at(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn saves_lists_reads_and_deletes_a_capture() {
        let temp = tempfile::tempdir().unwrap();
        let dir = directory(temp.path());
        let saved = save(
            &dir,
            at("2026-03-02T15:00:00Z"),
            "Editor",
            "Plan de rutas",
            b"jpeg",
        )
        .unwrap();

        assert_eq!(list(&dir).unwrap(), vec![saved.clone()]);
        assert_eq!(read_image(&dir, &saved.id).unwrap(), b"jpeg");
        assert_eq!(saved.bytes, 4);

        delete(&dir, &saved.id).unwrap();
        assert!(list(&dir).unwrap().is_empty());
        assert!(read_image(&dir, &saved.id).is_err());
    }

    #[test]
    fn redacts_the_ocr_text_but_keeps_the_rest() {
        let temp = tempfile::tempdir().unwrap();
        let dir = directory(temp.path());
        let saved = save(
            &dir,
            at("2026-03-02T15:00:00Z"),
            "Correo",
            "Escribir a ana@example.com sobre la ruta norte",
            b"jpeg",
        )
        .unwrap();

        assert!(!saved.ocr_text.contains("ana@example.com"));
        assert!(saved.ocr_text.contains("[REDACTED]"));
        assert!(saved.ocr_text.contains("ruta norte"));
    }

    #[test]
    fn lists_newest_first_and_missing_folder_is_empty() {
        let temp = tempfile::tempdir().unwrap();
        let dir = directory(temp.path());
        assert!(list(&dir).unwrap().is_empty());
        let older = save(&dir, at("2026-03-01T10:00:00Z"), "A", "", b"1").unwrap();
        let newer = save(&dir, at("2026-03-02T10:00:00Z"), "B", "", b"2").unwrap();

        let ids: Vec<String> = list(&dir)
            .unwrap()
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(ids, vec![newer.id, older.id]);
    }

    #[test]
    fn purge_removes_expired_captures_and_orphaned_images() {
        let temp = tempfile::tempdir().unwrap();
        let dir = directory(temp.path());
        let now = at("2026-03-10T12:00:00Z");
        let old = save(&dir, at("2026-03-01T12:00:00Z"), "A", "", b"old").unwrap();
        let recent = save(&dir, at("2026-03-08T12:00:00Z"), "B", "", b"new").unwrap();
        let orphan = dir.join(format!("{}.jpg", Uuid::new_v4()));
        fs::write(&orphan, b"half-written").unwrap();
        let foreign = dir.join("notes.txt");
        fs::write(&foreign, b"not ours").unwrap();

        assert_eq!(purge(&dir, now, 7).unwrap(), 1);

        let remaining: Vec<String> = list(&dir)
            .unwrap()
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(remaining, vec![recent.id]);
        assert!(read_image(&dir, &old.id).is_err());
        assert!(!orphan.exists());
        assert!(foreign.exists(), "files the module does not own stay");
    }

    #[test]
    fn delete_all_leaves_foreign_files() {
        let temp = tempfile::tempdir().unwrap();
        let dir = directory(temp.path());
        save(&dir, at("2026-03-01T12:00:00Z"), "A", "", b"1").unwrap();
        save(&dir, at("2026-03-02T12:00:00Z"), "B", "", b"2").unwrap();
        let foreign = dir.join("notes.txt");
        fs::write(&foreign, b"not ours").unwrap();

        assert_eq!(delete_all(&dir).unwrap(), 2);
        assert!(list(&dir).unwrap().is_empty());
        assert!(foreign.exists());
    }

    #[test]
    fn rejects_ids_that_are_not_capture_ids() {
        let temp = tempfile::tempdir().unwrap();
        let dir = directory(temp.path());
        fs::create_dir_all(&dir).unwrap();
        fs::write(temp.path().join("secret.json"), b"{}").unwrap();

        assert!(read_image(&dir, "../secret").is_err());
        assert!(delete(&dir, "../secret").is_err());
        assert!(temp.path().join("secret.json").exists());
    }

    #[test]
    fn status_counts_captures_and_reports_the_policy() {
        let temp = tempfile::tempdir().unwrap();
        let dir = directory(temp.path());
        save(&dir, at("2026-03-01T12:00:00Z"), "A", "", b"abc").unwrap();
        let mut settings = SettingsV1::default();
        settings.deep_capture.screenshots.enabled = true;
        settings.deep_capture.screenshot_storage = "local".into();

        let status = status(&dir, &settings, true, "required", "outside-schedule").unwrap();

        assert_eq!(status.mode, "local");
        assert!(status.enabled && status.paused);
        assert_eq!(status.permission, "required");
        assert_eq!(status.waiting, "outside-schedule");
        assert_eq!(
            (status.count, status.total_bytes, status.retention_days),
            (1, 3, 7)
        );
    }

    #[test]
    fn capture_waiting_follows_the_scheduler_gates() {
        assert_eq!(capture_waiting(true, true), "none");
        assert_eq!(capture_waiting(true, false), "outside-schedule");
        assert_eq!(capture_waiting(false, true), "tracking-paused");
        assert_eq!(capture_waiting(false, false), "tracking-paused");
    }

    #[test]
    fn settings_default_to_memory_and_old_payloads_still_load() {
        let defaults = SettingsV1::default();
        assert_eq!(defaults.deep_capture.screenshot_storage, "memory");
        assert_eq!(defaults.deep_capture.screenshot_retention_days, 7);

        let mut value = serde_json::to_value(&defaults).unwrap();
        let deep = value["deepCapture"].as_object_mut().unwrap();
        deep.remove("screenshotStorage");
        deep.remove("screenshotRetentionDays");
        let loaded: SettingsV1 = serde_json::from_value(value).unwrap();
        assert_eq!(loaded.deep_capture.screenshot_storage, "memory");
        assert_eq!(loaded.deep_capture.screenshot_retention_days, 7);
        assert!(loaded.validate().is_ok());
    }

    #[test]
    fn cloud_and_unknown_modes_and_retentions_are_refused() {
        let mut settings = SettingsV1::default();
        settings.deep_capture.screenshot_storage = "cloud".into();
        assert!(settings.validate().unwrap_err().contains("nube"));
        settings.deep_capture.screenshot_storage = "s3".into();
        assert!(settings.validate().is_err());
        settings.deep_capture.screenshot_storage = "local".into();
        assert!(settings.validate().is_ok());
        settings.deep_capture.screenshot_retention_days = 90;
        assert!(settings.validate().is_err());
    }
}
