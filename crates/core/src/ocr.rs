//! Reading text in images and scanned PDFs (OCR), in-process with the ocrs
//! engine (pure Rust). Its two small models (~12 MB) are downloaded on first
//! use into the models directory, with pinned hashes.

use std::path::PathBuf;
use std::sync::Arc;

use crate::memory::FileSpec;
use crate::{Core, Error, Result};

const DETECTION: FileSpec<'static> = FileSpec {
    file: "ocrs-text-detection.onnx",
    url: "https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.onnx",
    sha256: "a917b23dbd9524b465df7e922641b3ff2981623df4ded5a0234004ef2fee7cfe",
    size: 2_499_479,
};

const RECOGNITION: FileSpec<'static> = FileSpec {
    file: "ocrs-text-recognition.onnx",
    url: "https://ocrs-models.s3-accelerate.amazonaws.com/text-recognition.onnx",
    sha256: "86c145c2edb96c8caed5b1ebb8f44d706408922211451c309c625157dd6061c5",
    size: 9_713_177,
};

/// Longest side images are scaled down to before OCR (speed; text stays legible).
const MAX_SIDE: u32 = 2400;

#[derive(Default)]
pub(crate) struct OcrState {
    engine: tokio::sync::Mutex<Option<Arc<ocrs::OcrEngine>>>,
}

impl Core {
    fn ocr_paths(&self) -> (PathBuf, PathBuf) {
        let d = self.models_dir();
        (d.join(DETECTION.file), d.join(RECOGNITION.file))
    }

    /// The OCR engine, downloading its models the first time.
    async fn ocr_engine(&self) -> Result<Arc<ocrs::OcrEngine>> {
        let mut slot = self.inner.ocr.engine.lock().await;
        if let Some(e) = slot.as_ref() {
            return Ok(e.clone());
        }
        let (det, rec) = self.ocr_paths();
        for (spec, path) in [(&DETECTION, &det), (&RECOGNITION, &rec)] {
            if !path.is_file() {
                tracing::info!(file = spec.file, "downloading an OCR model");
                crate::download::fetch_verified(spec, path, |_| {}).await?;
            }
        }
        let engine =
            tokio::task::spawn_blocking(move || -> std::result::Result<ocrs::OcrEngine, String> {
                let detection = rten::Model::load_file(&det).map_err(|e| e.to_string())?;
                let recognition = rten::Model::load_file(&rec).map_err(|e| e.to_string())?;
                ocrs::OcrEngine::new(ocrs::OcrEngineParams {
                    detection_model: Some(detection),
                    recognition_model: Some(recognition),
                    ..Default::default()
                })
                .map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| Error::Internal(e.into()))?
            .map_err(|e| Error::invalid(format!("OCR engine: {e}")))?;
        let engine = Arc::new(engine);
        *slot = Some(engine.clone());
        Ok(engine)
    }

    /// Text in these images (pages separated by a heading when more than one).
    pub(crate) async fn ocr_images(&self, images: Vec<image::RgbImage>) -> Result<String> {
        let engine = self.ocr_engine().await?;
        tokio::task::spawn_blocking(move || {
            let many = images.len() > 1;
            let mut out = String::new();
            for (i, img) in images.into_iter().enumerate() {
                let text = ocr_one(&engine, img)?;
                if many {
                    out.push_str(&format!("## Page {}\n", i + 1));
                }
                out.push_str(text.trim());
                out.push_str("\n\n");
            }
            Ok::<_, Error>(out.trim().to_owned())
        })
        .await
        .map_err(|e| Error::Internal(e.into()))?
    }

    /// Text of a file, with OCR when it's an image or a scan.
    pub(crate) async fn extract_with_ocr(
        &self,
        name: &str,
        content_type: &str,
        data: Vec<u8>,
    ) -> std::result::Result<String, String> {
        let (n, t) = (name.to_owned(), content_type.to_owned());
        let extracted =
            tokio::task::spawn_blocking(move || crate::textract::extract(&n, &t, &data))
                .await
                .map_err(|e| e.to_string())??;
        match extracted {
            crate::textract::Extracted::Text(t) => Ok(t),
            crate::textract::Extracted::NeedsOcr(images) => {
                let text = self.ocr_images(images).await.map_err(|e| e.to_string())?;
                if text.trim().is_empty() {
                    Err("no text found in it (OCR)".into())
                } else {
                    Ok(format!(
                        "[Text read by OCR; may contain recognition errors]\n{text}"
                    ))
                }
            }
        }
    }
}

fn ocr_one(engine: &ocrs::OcrEngine, img: image::RgbImage) -> Result<String> {
    let img = if img.width().max(img.height()) > MAX_SIDE {
        image::DynamicImage::ImageRgb8(img)
            .resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle)
            .into_rgb8()
    } else {
        img
    };
    let src = ocrs::ImageSource::from_bytes(img.as_raw(), img.dimensions())
        .map_err(|e| Error::invalid(e.to_string()))?;
    let input = engine
        .prepare_input(src)
        .map_err(|e| Error::invalid(e.to_string()))?;
    engine
        .get_text(&input)
        .map_err(|e| Error::invalid(e.to_string()))
}

#[cfg(test)]
mod tests {
    use crate::CoreConfig;
    use crate::testutil;

    /// Downloads the OCR models once into target/test-models (~12 MB); skipped offline.
    #[tokio::test]
    async fn reads_a_scanned_invoice_image_and_pdf() {
        let models = format!("{}/../../target/test-models", env!("CARGO_MANIFEST_DIR"));
        let core = testutil::core_with(CoreConfig {
            models_dir: Some(models.into()),
            ..Default::default()
        })
        .await;
        let png = std::fs::read(format!(
            "{}/tests/fixtures/scanned-invoice.png",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let text = match core
            .extract_with_ocr("scan.png", "image/png", png.clone())
            .await
        {
            Ok(t) => t,
            Err(e) if e.contains("downloading") => {
                eprintln!("SKIPPED (OCR models unavailable): {e}");
                return;
            }
            Err(e) => panic!("{e}"),
        };
        assert!(text.starts_with("[Text read by OCR"), "{text}");
        assert!(text.contains("INVOICE 2027-0412"), "{text}");
        assert!(text.contains("1,284.50"), "{text}");
        let pdf = crate::textract::office_tests::scanned_pdf(&png);
        let text = core
            .extract_with_ocr("scan.pdf", "application/pdf", pdf)
            .await
            .unwrap();
        assert!(text.contains("Thank you for your business"), "{text}");
    }
}
