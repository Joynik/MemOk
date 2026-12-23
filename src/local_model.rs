use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};
use std::{io, sync::Mutex};

static MODEL: Mutex<Option<(String, TextEmbedding)>> = Mutex::new(None);

pub fn resolve(name: &str) -> io::Result<EmbeddingModel> {
    Ok(match name {
        "local:minilm" => EmbeddingModel::AllMiniLML6V2Q,
        "local:e5-small" => EmbeddingModel::MultilingualE5Small,
        _ => return Err(io::Error::other("Choose local:minilm or local:e5-small")),
    })
}

// Read model metadata without starting ONNX. Explicit setup checks still run inference.
pub fn dimension(name: &str) -> io::Result<usize> {
    TextEmbedding::get_model_info(&resolve(name)?)
        .map(|info| info.dim)
        .map_err(|e| io::Error::other(e.to_string()))
}

pub fn embed(name: &str, texts: &[String]) -> io::Result<Vec<Vec<f32>>> {
    let model = resolve(name)?;
    let mut slot = MODEL
        .lock()
        .map_err(|_| io::Error::other("Local embedding worker stopped"))?;
    if slot.as_ref().is_none_or(|(id, _)| id != name) {
        // Do not keep two resident models while switching profiles.
        *slot = None;
        let path = crate::config_path()?.with_file_name("models");
        let options = TextInitOptions::new(model)
            .with_cache_dir(path)
            .with_show_download_progress(false)
            .with_intra_threads(std::thread::available_parallelism().map_or(1, |n| n.get().min(4)));
        // CoreML compilation duplicates large model buffers on Apple Silicon.
        // Keep the same full-precision ONNX weights and avoid graph conversion.
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let options = options.with_auto_device(fastembed::AutoDevicePolicy::PreferCPU);
        let engine = TextEmbedding::try_new(options)
            .map_err(|e| io::Error::other(format!("Loading {name}: {e:#}")))?;
        *slot = Some((name.to_owned(), engine));
    }
    let (_, engine) = slot
        .as_mut()
        .ok_or_else(|| io::Error::other("Missing local model"))?;
    engine
        .embed(texts, Some(16))
        .map_err(|e| io::Error::other(e.to_string()))
}

#[test]
fn profile_dimensions_are_available_without_downloading_weights() {
    for model in ["local:e5-small", "local:minilm"] {
        assert_eq!(dimension(model).unwrap(), 384);
    }
    assert!(dimension("local:unknown").is_err());
}
