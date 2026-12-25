use crate::{ollama, vault::Vaults};
use serde::Deserialize;
use std::{io, path::Path};

#[derive(Deserialize)]
pub struct Settings {
    pub backend: String,
    pub sqlite_name: Option<String>,
    #[serde(default = "postgres_schema")]
    pub postgres_schema: String,
    pub postgres_url: Option<String>,
    #[serde(default = "default_search_language")]
    pub search_language: String,
    #[serde(default)]
    pub(crate) qdrant_url: String,
    #[serde(default)]
    pub(crate) qdrant_collection: String,
    pub(crate) qdrant_api_key: Option<String>,
}

#[derive(Deserialize)]
pub struct Config {
    #[serde(default)]
    pub memory_auto_accept: bool,
    #[serde(default = "automatic_indexing")]
    pub auto_index: bool,
    #[serde(default)]
    pub watch_mode: WatchMode,
    #[serde(default = "poll_interval")]
    pub poll_interval_seconds: u64,
    pub ollama: ollama::Settings,
    pub index: Settings,
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum WatchMode {
    #[default]
    Auto,
    Poll,
    Native,
}

fn poll_interval() -> u64 {
    10
}

fn postgres_schema() -> String {
    "memok".into()
}

fn default_search_language() -> String {
    "russian".into()
}

fn automatic_indexing() -> bool {
    true
}

#[derive(Deserialize)]
struct FileSettings {
    #[serde(flatten)]
    vaults: Vaults,
    #[serde(flatten)]
    config: Config,
}

pub fn parse(text: &str) -> io::Result<(Vaults, Option<Config>)> {
    // Files without an index still support the basic vault tools.
    let raw: toml::Table = toml::from_str(text).map_err(io::Error::other)?;
    if !raw.contains_key("index") {
        return Ok((raw.try_into().map_err(io::Error::other)?, None));
    }
    let file: FileSettings = raw.try_into().map_err(io::Error::other)?;
    Ok((file.vaults, Some(file.config)))
}

pub fn indexed(text: &str) -> io::Result<(Config, Vaults)> {
    let file: FileSettings = toml::from_str(text).map_err(io::Error::other)?;
    Ok((file.config, file.vaults))
}

pub fn load(path: &Path) -> io::Result<(Config, Vaults)> {
    indexed(&std::fs::read_to_string(path)?)
}

#[test]
fn optional_index_preserves_vault_settings_and_rejects_invalid_profiles() {
    let text = "vaults=['/one']\nexcluded_directories=['Archive']";
    let (vaults, config) = parse(text).unwrap();
    assert!(config.is_none());
    assert!(!vaults.should_rescan(Path::new("/one/Archive/test.md")));
    assert!(parse(&format!("{text}\n[index]\nbackend='postgres'")).is_err());
    let full = format!("{text}\n[ollama]\nurl='unused'\nmodel='demo'\n[index]\nbackend='postgres'");
    let (vaults, config) = parse(&full).unwrap();
    assert_eq!(config.unwrap().index.backend, "postgres");
    assert_eq!(vaults.roots(), [Path::new("/one")]);
    assert!(!vaults.should_rescan(Path::new("/one/Archive/test.md")));
}

impl Config {
    pub fn validate_model(&self) -> io::Result<()> {
        let model = &self.ollama.model;
        if model == "none" && !self.text_only() {
            return Err(io::Error::other(
                "Model none requires SQLite. Choose an embedding model for this backend.",
            ));
        }
        if model.starts_with("local:") {
            crate::local_model::resolve(model)?;
        }
        Ok(())
    }
    pub fn text_only(&self) -> bool {
        self.index.backend == "sqlite" && self.ollama.model == "none"
    }
    pub fn dimension(&self) -> io::Result<usize> {
        if self.text_only() {
            Ok(0)
        } else {
            ollama::Ollama::new(&self.ollama).dimension()
        }
    }
}
