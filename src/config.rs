use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub port: u16,
    pub host: String,
    pub data_dir: String,
    /// 默认只允许 HTTPS 或回环 HTTP；显式开启后允许把 API Key 发往非回环 HTTP 地址（不安全）。
    pub allow_insecure_http: bool,
    /// 默认拒绝非回环监听；显式开启后才允许 0.0.0.0/局域网地址。
    pub allow_remote_bind: bool,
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
            allow_insecure_http: false,
            allow_remote_bind: false,
            api: ApiConfig::default(),
            vision: VisionConfig::default(),
            concurrency: 3,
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
    /// "auto" = 只对 DeepSeek 官方地址发送思考参数；"enabled"/"disabled" = 强制开关。
    pub thinking_mode: String,
    pub reasoning_effort: String,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.deepseek.com".to_string(),
            model: "deepseek-flash".to_string(),
            api_key: String::new(),
            api_key_env: "DEEPSEEK_API_KEY".to_string(),
            timeout_ms: 55000,
            max_tokens: 8192,
            temperature: 0.0,
            thinking_mode: "auto".to_string(),
            reasoning_effort: "high".to_string(),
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
    pub thinking_mode: String,
    pub reasoning_effort: String,
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            api_key_env: String::new(),
            timeout_ms: 55000,
            max_tokens: 8192,
            temperature: 0.0,
            thinking_mode: "auto".to_string(),
            reasoning_effort: "high".to_string(),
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
    /// 单个日志文件的上限（字节）；超过后自动轮转。
    pub max_bytes: u64,
    /// 轮转备份保留份数（bridge.log.1 ... .N）。
    pub keep_files: usize,
    /// 是否在内存中保留最近 API 回复（不落盘）。
    pub record_replies: bool,
    /// 内存中最多保留多少条 API 回复。
    pub max_replies: usize,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            file: "bridge.log".to_string(),
            preview_chars: 80,
            max_lines: 500,
            max_bytes: 5 * 1024 * 1024,
            keep_files: 3,
            record_replies: true,
            max_replies: 50,
        }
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
            Ok(c) => normalize_config(c),
            Err(e) => { eprintln!("config parse error {}: {}", path.display(), e); Config::default() }
        },
        Err(_) => Config::default(),
    }
}

/// 判断 baseURL 是否指向 DeepSeek 官方服务。只有官方地址才会在自动模式下发送 DeepSeek 专有的
/// thinking / reasoning_effort 字段，避免破坏其他 OpenAI 兼容服务的请求。
pub fn is_deepseek_endpoint(base_url: &str) -> bool {
    let lower = base_url.trim().to_lowercase();
    let without_scheme = lower.split_once("://").map(|(_, rest)| rest).unwrap_or(&lower);
    let host = without_scheme
        .split('/')
        .next()
        .unwrap_or("")
        .split('@')
        .last()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    host == "api.deepseek.com" || host.ends_with(".deepseek.com")
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').to_lowercase();
    if h.is_empty() || h == "localhost" {
        return true;
    }
    h.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

fn host_from_url(url: &str) -> String {
    let lower = url.trim().to_lowercase();
    let without_scheme = lower.split_once("://").map(|(_, rest)| rest).unwrap_or(&lower);
    let authority = without_scheme
        .split('/')
        .next()
        .unwrap_or("")
        .split('@')
        .last()
        .unwrap_or("");
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some(end) = rest.find(']') { return authority[..end + 2].to_string(); }
    }
    authority
        .split(':')
        .next()
        .unwrap_or("")
        .to_string()
}

/// 非回环地址必须使用 HTTPS，避免 API Key 以明文发送。
pub fn validate_api_base_url(base_url: &str, allow_insecure_http: bool) -> Result<(), String> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() { return Ok(()); }
    let lower = trimmed.to_lowercase();
    if lower.starts_with("https://") { return Ok(()); }
    if lower.starts_with("http://") {
        if allow_insecure_http || is_loopback_host(&host_from_url(trimmed)) { return Ok(()); }
        return Err(format!("baseURL 使用明文 HTTP 且不是本机地址（{trimmed}）；请改用 HTTPS，或在配置中显式允许不安全 HTTP"));
    }
    Err(format!("baseURL 必须以 https:// 开头（本机调试可用 http://127.0.0.1）: {trimmed}"))
}

/// 环境变量名只允许 DEEPSEEK_* / TIKU_* 前缀，防止把任意环境变量当作 Bearer token 发往外部。
pub fn env_key_name_allowed(name: &str) -> bool {
    let n = name.trim();
    if n.is_empty() { return true; }
    let upper = n.to_uppercase();
    (upper.starts_with("DEEPSEEK_") || upper.starts_with("TIKU_"))
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn validate_config(cfg: &Config) -> Result<(), String> {
    validate_api_base_url(&cfg.api.base_url, cfg.allow_insecure_http)?;
    if !cfg.vision.base_url.trim().is_empty() {
        validate_api_base_url(&cfg.vision.base_url, cfg.allow_insecure_http)?;
    }
    if !env_key_name_allowed(&cfg.api.api_key_env) {
        return Err(format!("apiKeyEnv 只允许 DEEPSEEK_* 或 TIKU_* 变量名: {}", cfg.api.api_key_env));
    }
    if !env_key_name_allowed(&cfg.vision.api_key_env) {
        return Err(format!("vision.apiKeyEnv 只允许 DEEPSEEK_* 或 TIKU_* 变量名: {}", cfg.vision.api_key_env));
    }
    Ok(())
}

pub fn normalized_thinking_mode(mode: &str) -> &'static str {
    match mode.trim().to_lowercase().as_str() {
        "enabled" | "on" | "true" => "enabled",
        "disabled" | "off" | "false" => "disabled",
        _ => "auto",
    }
}

pub fn normalized_reasoning_effort(effort: &str) -> &'static str {
    match effort.trim().to_lowercase().as_str() {
        "low" | "minimal" => "low",
        "max" | "ultra" => "max",
        _ => "high",
    }
}

/// 兼容旧配置：把已停用的模型 ID 迁到当前 DeepSeek 模型，并给思考模式补足 token/超时预算。
fn normalize_config(mut cfg: Config) -> Config {
    cfg.api.thinking_mode = normalized_thinking_mode(&cfg.api.thinking_mode).to_string();
    cfg.api.reasoning_effort = normalized_reasoning_effort(&cfg.api.reasoning_effort).to_string();
    cfg.vision.thinking_mode = normalized_thinking_mode(&cfg.vision.thinking_mode).to_string();
    cfg.vision.reasoning_effort = normalized_reasoning_effort(&cfg.vision.reasoning_effort).to_string();
    cfg.log.preview_chars = cfg.log.preview_chars.clamp(20, 2000);
    cfg.log.max_lines = cfg.log.max_lines.clamp(50, 5000);
    cfg.log.max_bytes = cfg.log.max_bytes.clamp(64 * 1024, 100 * 1024 * 1024);
    cfg.log.keep_files = cfg.log.keep_files.clamp(1, 20);
    cfg.log.max_replies = cfg.log.max_replies.clamp(1, 500);

    let model = cfg.api.model.trim().to_lowercase();
    let official = is_deepseek_endpoint(&cfg.api.base_url);
    // deepseek-chat / deepseek-reasoner 已于 2026-07-24 停止服务；官方接口改用 deepseek-flash。
    if official && (model == "deepseek-chat" || model == "deepseek-reasoner") {
        cfg.api.model = "deepseek-flash".to_string();
        if model == "deepseek-reasoner" {
            cfg.api.thinking_mode = "enabled".to_string();
        }
    }
    if official && (cfg.api.model.eq_ignore_ascii_case("deepseek-flash")
        || cfg.api.model.eq_ignore_ascii_case("deepseek-v4-pro"))
    {
        // 旧默认 maxTokens=512 在思考模式下容易把输出截断；旧默认超时 45s 对 high 思考也偏短。
        if cfg.api.max_tokens <= 512 {
            cfg.api.max_tokens = 8192;
        }
        if cfg.api.thinking_mode != "disabled" && cfg.api.timeout_ms == 45000 {
            cfg.api.timeout_ms = 55000;
        }
    }
    cfg
}

pub fn save_config(path: &Path, cfg: &Config) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create config dir: {e}"))?;
    }
    let s = serde_json::to_string_pretty(cfg).map_err(|e| format!("serialize config: {e}"))?;
    fs::write(path, s).map_err(|e| format!("write config: {e}"))
}

pub fn ocs_config(port: u16, token: &str) -> String {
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
            "token": token,
            "images": { "handler": "return (env) => env.images" }
        },
        "handler": "return (res) => res.code===1 ? [res.q, res.a] : undefined"
    }]);
    serde_json::to_string_pretty(&v).unwrap_or_else(|_| "[]".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_use_current_deepseek_model_and_thinking() {
        let cfg = Config::default();
        assert_eq!(cfg.api.base_url, "https://api.deepseek.com");
        assert_eq!(cfg.api.model, "deepseek-flash");
        assert_eq!(cfg.api.thinking_mode, "auto");
        assert_eq!(cfg.api.reasoning_effort, "high");
        assert_eq!(cfg.api.max_tokens, 8192);
        assert_eq!(cfg.api.timeout_ms, 55000);
        assert_eq!(cfg.concurrency, 3);
        assert!(!cfg.allow_insecure_http);
        assert!(!cfg.allow_remote_bind);
        assert_eq!(cfg.log.preview_chars, 80);
        assert_eq!(cfg.log.max_lines, 500);
        assert_eq!(cfg.log.max_bytes, 5 * 1024 * 1024);
        assert_eq!(cfg.log.keep_files, 3);
        assert!(cfg.log.record_replies);
        assert_eq!(cfg.log.max_replies, 50);
    }

    #[test]
    fn migrates_legacy_deepseek_models() {
        let mut cfg = Config::default();
        cfg.api.model = "deepseek-chat".to_string();
        cfg.api.max_tokens = 512;
        cfg.api.timeout_ms = 45000;
        let cfg = normalize_config(cfg);
        assert_eq!(cfg.api.model, "deepseek-flash");
        assert_eq!(cfg.api.thinking_mode, "auto");
        assert_eq!(cfg.api.max_tokens, 8192);
        assert_eq!(cfg.api.timeout_ms, 55000);
    }

    #[test]
    fn legacy_reasoner_enables_thinking() {
        let mut cfg = Config::default();
        cfg.api.model = "deepseek-reasoner".to_string();
        let cfg = normalize_config(cfg);
        assert_eq!(cfg.api.model, "deepseek-flash");
        assert_eq!(cfg.api.thinking_mode, "enabled");
    }

    #[test]
    fn leaves_custom_endpoint_model_unchanged() {
        let mut cfg = Config::default();
        cfg.api.base_url = "https://example.com/v1".to_string();
        cfg.api.model = "deepseek-chat".to_string();
        cfg.api.max_tokens = 512;
        let cfg = normalize_config(cfg);
        assert_eq!(cfg.api.model, "deepseek-chat");
        assert_eq!(cfg.api.max_tokens, 512);
    }

    #[test]
    fn detects_deepseek_hosts() {
        assert!(is_deepseek_endpoint("https://api.deepseek.com"));
        assert!(is_deepseek_endpoint("https://api.deepseek.com/v1"));
        assert!(is_deepseek_endpoint("https://API.DEEPSEEK.COM:443/chat/completions"));
        assert!(!is_deepseek_endpoint("https://api.deepseek.com.example.org"));
        assert!(!is_deepseek_endpoint("https://example.com/api.deepseek.com"));
    }

    #[test]
    fn old_log_config_gets_new_defaults() {
        let cfg: LogConfig = serde_json::from_str(
            r#"{"file":"bridge.log","previewChars":80,"maxLines":500}"#,
        ).unwrap();
        assert_eq!(cfg.max_bytes, 5 * 1024 * 1024);
        assert_eq!(cfg.keep_files, 3);
        assert!(cfg.record_replies);
        assert_eq!(cfg.max_replies, 50);
    }

    #[test]
    fn recognizes_loopback_hosts() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.1.2.3"));
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("localhost"));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("192.168.1.10"));
        assert!(!is_loopback_host("example.com"));
    }

    #[test]
    fn validates_base_urls_and_env_names() {
        assert!(validate_api_base_url("https://api.deepseek.com", false).is_ok());
        assert!(validate_api_base_url("http://127.0.0.1:9000/v1", false).is_ok());
        assert!(validate_api_base_url("http://192.168.1.2:9000/v1", false).is_err());
        assert!(validate_api_base_url("http://192.168.1.2:9000/v1", true).is_ok());
        assert!(validate_api_base_url("ftp://example.com", false).is_err());
        assert!(validate_api_base_url("", false).is_ok());

        assert!(env_key_name_allowed(""));
        assert!(env_key_name_allowed("DEEPSEEK_API_KEY"));
        assert!(env_key_name_allowed("TIKU_VISION_KEY"));
        assert!(!env_key_name_allowed("AWS_SECRET_ACCESS_KEY"));
        assert!(!env_key_name_allowed("DEEPSEEK_API_KEY;rm"));

        let mut cfg = Config::default();
        assert!(validate_config(&cfg).is_ok());
        cfg.api.api_key_env = "AWS_SECRET_ACCESS_KEY".to_string();
        assert!(validate_config(&cfg).is_err());
    }

    #[test]
    fn ocs_config_contains_token() {
        let s = ocs_config(8321, "test-token-value");
        assert!(s.contains("\"token\": \"test-token-value\""));
        assert!(s.contains("http://127.0.0.1:8321/query"));
    }
}
