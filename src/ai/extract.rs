//! Text extraction backends for the RAG file tools:
//!   * `pdf_text`  — pull text out of a PDF with `pdfsink-rs` (pure Rust).
//!   * `image_text`— OCR an image with `ocrs` (pure-Rust text detection +
//!                   recognition), so even a non-multimodal chat model can
//!                   "read" the picture.
//!
//! Both are **blocking, CPU-heavy** — call them from `tokio::task::spawn_blocking`.
//! The OCR engine (≈12 MB of models) is loaded once and cached.

use crate::config;
use crate::log_info;
use ocrs::{ImageSource, OcrEngine, OcrEngineParams};
use pdfsink_rs::PdfDocument;
use rten::Model;
use std::sync::{Mutex, OnceLock};

/// Extract readable text from a PDF file on disk, page by page. Errors if the
/// file can't be parsed or contains no extractable text (e.g. a pure scan).
pub fn pdf_text(path: &str) -> Result<String, String> {
    let pdf = PdfDocument::open(path).map_err(|e| format!("gagal membuka PDF: {}", e))?;
    let mut out = String::new();
    for (i, page) in pdf.pages().iter().enumerate() {
        let text = page.extract_text();
        let text = text.trim();
        if !text.is_empty() {
            out.push_str(&format!("--- Halaman {} ---\n{}\n\n", i + 1, text));
        }
    }
    let out = out.trim();
    if out.is_empty() {
        Err("PDF tidak memuat teks yang bisa diekstrak (mungkin hasil scan/gambar).".into())
    } else {
        log_info!("[extract] pdf {} -> {} chars", path, out.len());
        Ok(out.to_string())
    }
}

/// OCR an image (raw encoded bytes: png/jpg/webp/…) into text.
pub fn image_text(bytes: &[u8]) -> Result<String, String> {
    let engine = ocr_engine()?;
    let img = image::load_from_memory(bytes)
        .map_err(|e| format!("gagal decode gambar: {}", e))?
        .into_rgb8();
    let source = ImageSource::from_bytes(img.as_raw(), img.dimensions())
        .map_err(|e| format!("gagal menyiapkan gambar: {}", e))?;

    let guard = engine
        .lock()
        .map_err(|_| "OCR engine tidak tersedia".to_string())?;
    let input = guard
        .prepare_input(source)
        .map_err(|e| format!("OCR gagal (preprocess): {}", e))?;
    let text = guard
        .get_text(&input)
        .map_err(|e| format!("OCR gagal: {}", e))?;
    drop(guard);

    let text = text.trim();
    if text.is_empty() {
        Err("Tidak ada teks yang terbaca di gambar.".into())
    } else {
        log_info!("[extract] ocr -> {} chars", text.len());
        Ok(text.to_string())
    }
}

/// Lazily build and cache the OCR engine from the configured `.rten` models. A
/// `Mutex` serialises the (CPU-bound) inference calls; the models are only
/// loaded once. A build failure (e.g. missing model files) is cached and
/// returned so the tool can report it gracefully instead of retrying forever.
fn ocr_engine() -> Result<&'static Mutex<OcrEngine>, String> {
    static OCR: OnceLock<Result<Mutex<OcrEngine>, String>> = OnceLock::new();
    OCR.get_or_init(build_ocr_engine)
        .as_ref()
        .map_err(|e| e.clone())
}

#[cfg(test)]
mod smoke {
    // Run with fixtures:
    //   PDF_TEST=/tmp/sample.pdf OCR_TEST_IMAGE=/tmp/ocr-sample.jpg \
    //   cargo test --bin api-hmps ai::extract::smoke -- --ignored --nocapture
    #[test]
    #[ignore]
    fn pdf_and_image() {
        crate::config::init();
        if let Ok(p) = std::env::var("PDF_TEST") {
            let t = super::pdf_text(&p).expect("pdf_text");
            println!("PDF -> {} chars:\n{}", t.len(), &t[..t.len().min(200)]);
            assert!(!t.is_empty());
        }
        if let Ok(p) = std::env::var("OCR_TEST_IMAGE") {
            let bytes = std::fs::read(&p).expect("read image");
            let t = super::image_text(&bytes).expect("image_text");
            println!("OCR -> {} chars:\n{}", t.len(), &t[..t.len().min(200)]);
            assert!(!t.is_empty());
        }
    }
}

fn build_ocr_engine() -> Result<Mutex<OcrEngine>, String> {
    let det_path = config::ocr_detection_model();
    let rec_path = config::ocr_recognition_model();
    let detection_model = Model::load_file(det_path)
        .map_err(|e| format!("gagal memuat model deteksi teks '{}': {}", det_path, e))?;
    let recognition_model = Model::load_file(rec_path)
        .map_err(|e| format!("gagal memuat model pengenalan teks '{}': {}", rec_path, e))?;
    let engine = OcrEngine::new(OcrEngineParams {
        detection_model: Some(detection_model),
        recognition_model: Some(recognition_model),
        ..Default::default()
    })
    .map_err(|e| format!("gagal inisialisasi OCR engine: {}", e))?;
    log_info!("[extract] OCR engine loaded ({} / {})", det_path, rec_path);
    Ok(Mutex::new(engine))
}
