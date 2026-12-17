use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenOcrStatusV1 {
    pub supported: bool,
    pub permission: String,
    pub last_observation_at: Option<String>,
    pub last_error: Option<String>,
}

/// One pass over the front screen. `full_text` and `jpeg` are filled only when
/// the caller keeps captures locally; otherwise only the terms survive.
#[derive(Debug, Default)]
pub struct ScreenCapture {
    pub app: String,
    pub terms: Vec<String>,
    pub full_text: String,
    pub jpeg: Option<Vec<u8>>,
}

#[cfg_attr(test, allow(dead_code))] // only the macOS capture path reads it
pub const MAX_TERMS: usize = 30;

#[cfg(all(target_os = "macos", not(test)))]
mod platform {
    use objc2::rc::autoreleasepool;
    use objc2::runtime::AnyObject;
    use objc2::{AnyThread, ClassType};
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImageCompressionFactor};
    use objc2_core_graphics::CGImage;
    #[allow(deprecated)]
    use objc2_core_graphics::{
        CGDisplayCreateImage, CGMainDisplayID, CGPreflightScreenCaptureAccess,
        CGRequestScreenCaptureAccess,
    };
    use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
    use objc2_vision::{
        VNImageOption, VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedTextObservation,
        VNRequest, VNRequestTextRecognitionLevel,
    };
    use std::collections::BTreeSet;

    pub fn supported() -> bool {
        true
    }

    pub fn permission() -> &'static str {
        if CGPreflightScreenCaptureAccess() {
            "granted"
        } else {
            "required"
        }
    }

    pub fn request_permission() -> bool {
        CGRequestScreenCaptureAccess()
    }

    /// JPEG quality for locally kept captures: legible text at a fraction of PNG size.
    const JPEG_QUALITY: f64 = 0.6;

    pub fn capture_front_screen(
        excluded_apps: &[String],
        keep_image: bool,
    ) -> Result<super::ScreenCapture, String> {
        let active = crate::macos_capture::current_window(false).app;
        if crate::process_context::is_excluded_app(&active, excluded_apps) {
            return Err("excluded-app".into());
        }
        if !CGPreflightScreenCaptureAccess() {
            return Err("screen-recording-permission-required".into());
        }

        autoreleasepool(|_| {
            #[allow(deprecated)]
            let image = CGDisplayCreateImage(CGMainDisplayID())
                .ok_or_else(|| "No se pudo capturar la pantalla principal".to_string())?;
            // Fast recognition and background processing keep the periodic task bounded.
            // Unless the user keeps captures locally, `image` stays in memory and is
            // released as soon as Vision returns.
            let request = VNRecognizeTextRequest::new();
            request.setRecognitionLevel(VNRequestTextRecognitionLevel::Fast);
            request.setUsesLanguageCorrection(false);
            request.setAutomaticallyDetectsLanguage(true);
            let base_request: &VNRequest = request.as_super().as_super();
            unsafe { base_request.setPreferBackgroundProcessing(true) };

            let requests = NSArray::from_slice(&[base_request]);
            let options: objc2::rc::Retained<NSDictionary<VNImageOption, AnyObject>> =
                NSDictionary::new();
            let handler = unsafe {
                VNImageRequestHandler::initWithCGImage_options(
                    VNImageRequestHandler::alloc(),
                    &image,
                    &options,
                )
            };
            handler
                .performRequests_error(&requests)
                .map_err(|error| format!("Vision OCR: {error}"))?;

            let mut terms = BTreeSet::new();
            let mut lines = Vec::new();
            if let Some(results) = unsafe { base_request.results() } {
                for observation in results.iter() {
                    let Some(text_observation) =
                        observation.downcast_ref::<VNRecognizedTextObservation>()
                    else {
                        continue;
                    };
                    let candidates = text_observation.topCandidates(1);
                    let Some(candidate) = candidates.firstObject() else {
                        continue;
                    };
                    let line = candidate.string().to_string();
                    collect_terms(&line, &mut terms);
                    if keep_image {
                        lines.push(line);
                    } else if terms.len() >= super::MAX_TERMS {
                        break;
                    }
                }
            }
            let jpeg = if keep_image {
                Some(encode_jpeg(&image)?)
            } else {
                None
            };
            Ok(super::ScreenCapture {
                app: active,
                terms: terms.into_iter().take(super::MAX_TERMS).collect(),
                full_text: lines.join("\n"),
                jpeg,
            })
        })
    }

    fn encode_jpeg(image: &CGImage) -> Result<Vec<u8>, String> {
        let representation = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), image);
        let quality = NSNumber::new_f64(JPEG_QUALITY);
        let quality_object: &AnyObject = &quality;
        let key: &NSString = unsafe { NSImageCompressionFactor };
        let properties = NSDictionary::from_slices(&[key], &[quality_object]);
        let data = unsafe {
            representation
                .representationUsingType_properties(NSBitmapImageFileType::JPEG, &properties)
        }
        .ok_or_else(|| "No se pudo convertir la captura a JPEG".to_string())?;
        Ok(data.to_vec())
    }

    fn collect_terms(value: &str, terms: &mut BTreeSet<String>) {
        for token in value
            .split(|character: char| {
                !character.is_alphanumeric() && character != '-' && character != '_'
            })
            .map(str::trim)
            .filter(|token| (3..=40).contains(&token.chars().count()))
        {
            if token.chars().any(char::is_numeric) && token.chars().count() > 12 {
                continue;
            }
            terms.insert(token.to_lowercase());
            if terms.len() >= super::MAX_TERMS {
                return;
            }
        }
    }
}

#[cfg(not(all(target_os = "macos", not(test))))]
mod platform {
    pub fn supported() -> bool {
        false
    }
    pub fn permission() -> &'static str {
        "unsupported"
    }
    pub fn request_permission() -> bool {
        false
    }
    pub fn capture_front_screen(
        _excluded_apps: &[String],
        _keep_image: bool,
    ) -> Result<super::ScreenCapture, String> {
        Err("El OCR de pantalla todavía no está disponible en este sistema".into())
    }
}

pub use platform::{capture_front_screen, permission, request_permission, supported};
