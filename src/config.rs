use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub port: u16,
    pub host: String,
    pub data_dir: String,
    pub api: ApiConfig,
    pub vision: VisionConfig,
    pub concurrency: usize,
    pub cache: CacheConfig,
    pub review: ReviewConfig,
    pub log: LogConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            port: 8321,
            host: "127.0.0.1".to_string(),
            data_dir: "data".to_string(),
            api: ApiConfig::default(),
            vision: VisionConfig::default(),
            concurrency: 4,
            cache: CacheConfig::default(),
            review: ReviewConfig::default(),
            log: LogConfig::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ApiConfig {
    #[serde(rename = "baseURL")]
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub api_key_env: String,
    pub timeout_ms: u64,
    pub max_tokens: u32,
    pub temperature: f32,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.deepseek.com".to_string(),
            model: "deepseek-chat".to_string(),
            api_key: String::new(),
            api_key_env: "DEEPSEEK_API_KEY".to_string(),
            timeout_ms: 45000,
            max_tokens: 512,
            temperature: 0.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VisionConfig {
    #[serde(rename = "baseURL")]
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub api_key_env: String,
    pub timeout_ms: u64,
    pub max_tokens: u32,
    pub temperature: f32,
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            api_key_env: String::new(),
            timeout_ms: 45000,
            max_tokens: 512,
            temperature: 0.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CacheConfig {
    pub enabled: bool,
    pub file: String,
    pub ttl_ms: u64,
    pub max_entries: usize,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self { enabled: true, file: "cache.json".to_string(), ttl_ms: 0, max_entries: 5000 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReviewConfig {
    pub enabled: bool,
    pub file: String,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self { enabled: true, file: "review.json".to_string() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LogConfig {
    pub file: String,
    pub preview_chars: usize,
    pub max_lines: usize,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self { file: "bridge.log".to_string(), preview_chars: 80, max_lines: 500 }
    }
}

pub fn root_dir() -> PathBuf {
    if let Ok(p) = std::env::var("TIKU_BRIDGE_ROOT") {
        if !p.trim().is_empty() { return PathBuf::from(p); }
    }
    let exe_dir = std::env::current_exe().ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    if exe_dir.join("config.json").exists() { return exe_dir; }
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("config.json").exists() { return cwd; }
    }
    exe_dir
}

pub fn config_path(root: &Path) -> PathBuf {
    if let Ok(p) = std::env::var("TIKU_BRIDGE_CONFIG") {
        if !p.trim().is_empty() { return PathBuf::from(p); }
    }
    root.join("config.json")
}

pub fn data_dir(root: &Path, cfg: &Config) -> PathBuf {
    let p = PathBuf::from(&cfg.data_dir);
    if p.is_absolute() { p } else { root.join(p) }
}

pub fn load_config(path: &Path) -> Config {
    match fs::read_to_string(path) {
        Ok(s) => match serde_json::from_str::<Config>(&s) {
            Ok(c) => c,
            Err(e) => { eprintln!("config parse error {}: {}", path.display(), e); Config::default() }
        },
        Err(_) => Config::default(),
    }
}

pub fn save_config(path: &Path, cfg: &Config) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create config dir: {e}"))?;
    }
    let s = serde_json::to_string_pretty(cfg).map_err(|e| format!("serialize config: {e}"))?;
    fs::write(path, s).map_err(|e| format!("write config: {e}"))
}

pub fn ocs_config(port: u16) -> String {
    let base = format!("http://127.0.0.1:{}", port);
    let v = serde_json::json!([{
        "name": "本地AI桥接",
        "homepage": base.clone(),
        "url": format!("{}/query", base),
        "method": "post",
        "type": "GM_xmlhttpRequest",
        "contentType": "json",
        "data": {
            "title": concat!("$", "{title}"),
            "options": concat!("$", "{options}"),
            "type": concat!("$", "{type}"),
            "images": { "handler": "return (env) => env.images" }
        },
        "handler": "return (res) => res.code===1 ? [res.q, res.a] : undefined"
    }]);
    serde_json::to_string_pretty(&v).unwrap_or_else(|_| "[]".to_string())
}