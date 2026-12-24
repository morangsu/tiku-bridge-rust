use crate::answer::{build_prompt, build_system_prompt, parse_answer, sha1_hex};
use crate::config::{env_key_name_allowed, is_deepseek_endpoint, normalized_reasoning_effort, normalized_thinking_mode, validate_api_base_url, ApiConfig, Config};
use crate::secrets::{self, StoredSecrets};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;

pub const CACHE_VERSION: u32 = 4;
/// 上游 API 响应体上限，防止恶意/异常服务返回超大内容耗尽内存。
const MAX_UPSTREAM_BODY_BYTES: usize = 4 * 1024 * 1024;

async fn read_body_limited(mut resp: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length() {
        if len > limit as u64 { return Err(format!("response-too-large: content-length={len} 超过上限 {limit}")); }
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("read-response: {e}"))? {
        if out.len().saturating_add(chunk.len()) > limit {
            return Err(format!("response-too-large: 超过上限 {limit} 字节"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub queries: u64,
    pub hits: u64,
    pub failures: u64,
    pub cached: u64,
    pub manual: u64,
    pub api_hits: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub total_latency_ms: u64,
    pub last_latency_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CacheEntry {
    pub a: String,
    #[serde(default)]
    pub created_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CacheFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub entries: HashMap<String, CacheEntry>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReviewItem {
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(rename = "type", default)]
    pub qtype: String,
    #[serde(rename = "imagesCount", default)]
    pub images_count: usize,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub resolved: bool,
    #[serde(rename = "manualAnswer", default)]
    pub manual_answer: Option<String>,
    #[serde(rename = "autoAnswer", default)]
    pub auto_answer: Option<String>,
    #[serde(rename = "createdAt", default)]
    pub created_at: String,
    #[serde(rename = "updatedAt", default)]
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReviewStore {
    #[serde(default)]
    pub items: HashMap<String, ReviewItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEntry {
    pub ts: String,
    pub level: String,
    pub msg: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// 最近一次 API 调用的完整回复。仅保存在内存中，不写入磁盘。
#[derive(Clone, Debug)]
pub struct ApiReply {
    pub ts: String,
    pub title: String,
    pub qtype: String,
    pub model: String,
    pub finish_reason: String,
    pub thinking: bool,
    pub reasoning_tokens: u64,
    pub latency_ms: u64,
    pub total_tokens: u64,
    pub images: usize,
    pub parsed_answer: Option<String>,
    /// DeepSeek/OpenAI 的 choices[0].message.content 原文。
    pub content: String,
    /// 思考模式的 reasoning_content；非思考模式为空。
    pub reasoning_content: String,
}

pub struct AppData {
    pub config: Config,
    pub stats: Stats,
    pub cache: HashMap<String, CacheEntry>,
    pub review: ReviewStore,
    pub logs: VecDeque<LogEntry>,
    pub replies: VecDeque<ApiReply>,
    /// 本地 HTTP API 访问令牌；由 api-token 文件加载/生成，不写入 config.json。
    pub api_token: String,
    pub started_at: Instant,
}

#[derive(Clone, Debug, Default)]
pub struct SecretStatus {
    pub exists: bool,
    pub scheme: String,
    pub passphrase: bool,
    pub unlocked: bool,
    pub error: Option<String>,
    /// 最近一次保存时 TPM 失败的具体原因；secrets.bin 中也会保留。
    pub tpm_error: Option<String>,
}

pub struct AppState {
    pub data: Arc<Mutex<AppData>>,
    pub config_path: PathBuf,
    pub data_dir: PathBuf,
    pub secrets_path: PathBuf,
    pub secret_status: Mutex<SecretStatus>,
    /// 从旧 config.json 取出、等待在解锁后迁入 secrets.bin 的明文 key。
    pub legacy_keys: Mutex<(String, String)>,
    pub http: reqwest::Client,
    pub semaphore: Arc<Mutex<Arc<Semaphore>>>,
}

impl AppState {
    pub fn new(config: Config, config_path: PathBuf, data_dir: PathBuf) -> Self {
        let cache_file = data_dir.join(&config.cache.file);
        let review_file = data_dir.join(&config.review.file);
        let log_file = data_dir.join(&config.log.file);
        let cache = if config.cache.enabled {
            match fs::read_to_string(&cache_file).ok().and_then(|s| serde_json::from_str::<CacheFile>(&s).ok()) {
                Some(cf) if cf.version == CACHE_VERSION => cf.entries,
                Some(_) => HashMap::new(),
                None => HashMap::new(),
            }
        } else { HashMap::new() };
        let review = if config.review.enabled {
            fs::read_to_string(&review_file).ok().and_then(|s| serde_json::from_str::<ReviewStore>(&s).ok()).unwrap_or_default()
        } else { ReviewStore::default() };
        let mut logs: VecDeque<LogEntry> = VecDeque::new();
        if let Ok(s) = fs::read_to_string(&log_file) {
            let max = config.log.max_lines.max(50);
            let all: Vec<&str> = s.lines().collect();
            for line in all.iter().rev().take(max).collect::<Vec<_>>().into_iter().rev() {
                if let Ok(entry) = serde_json::from_str::<LogEntry>(line) {
                    logs.push_back(entry);
                } else if !line.trim().is_empty() {
                    logs.push_back(LogEntry { ts: String::new(), level: "info".to_string(), msg: line.to_string(), extra: Map::new() });
                }
            }
        }
        let http = reqwest::Client::builder().build().unwrap_or_else(|_| reqwest::Client::new());
        let concurrency = config.concurrency.max(1);
        let secrets_path = secrets::secrets_path(&config_path);
        let (api_token, token_error, token_migrated) = load_or_create_api_token(&config_path);
        let status = match secrets::read_meta(&secrets_path) {
            Some(m) => SecretStatus { exists: true, scheme: m.scheme, passphrase: m.passphrase, unlocked: false, error: None, tpm_error: m.tpm_error },
            None => SecretStatus::default(),
        };
        let state = Self {
            data: Arc::new(Mutex::new(AppData { config, stats: Stats::default(), cache, review, logs, replies: VecDeque::new(), api_token, started_at: Instant::now() })),
            config_path,
            data_dir,
            secrets_path,
            secret_status: Mutex::new(status),
            legacy_keys: Mutex::new((String::new(), String::new())),
            http,
            semaphore: Arc::new(Mutex::new(Arc::new(Semaphore::new(concurrency)))),
        };
        if let Some(err) = token_error {
            state.log_event("warn", "api-token-warning", json!({"error": err}));
        }
        if token_migrated {
            state.log_event("info", "api-token-migrated", json!({"from": "plaintext", "to": "api-token.bin"}));
        }
        state
    }

    pub fn api_token(&self) -> String {
        self.data.lock().unwrap().api_token.clone()
    }

    /// 常量时间比较，避免通过响应时间猜测 token。
    pub fn token_matches(&self, supplied: &str) -> bool {
        let expected = self.api_token();
        let a = expected.as_bytes();
        let b = supplied.as_bytes();
        if a.is_empty() || a.len() != b.len() { return false; }
        let mut diff = 0u8;
        for (x, y) in a.iter().zip(b.iter()) { diff |= x ^ y; }
        diff == 0
    }

    /// 重新生成 API 访问令牌并写回 api-token 文件；旧 OCS 配置需重新复制。
    pub fn regenerate_api_token(&self) -> Result<String, String> {
        let token = secrets::random_token()?;
        let path = api_token_path(&self.config_path);
        persist_api_token(&path, &token)?;
        self.data.lock().unwrap().api_token = token.clone();
        self.log_event("info", "api-token-regenerated", json!({}));
        Ok(token)
    }

    pub fn save_config(&self, cfg: &Config) -> Result<(), String> {
        // 密钥永不写入 config.json：写盘前清空。
        let mut c = cfg.clone();
        c.api.api_key.clear();
        c.vision.api_key.clear();
        crate::config::save_config(&self.config_path, &c)
    }

    fn apply_secret_to_memory(&self, data: &StoredSecrets) {
        let mut d = self.data.lock().unwrap();
        d.config.api.api_key = data.api_key.clone();
        d.config.vision.api_key = data.vision_api_key.clone();
    }

    pub fn secret_status(&self) -> SecretStatus {
        self.secret_status.lock().unwrap().clone()
    }

    /// 尝试用口令/无口令解锁 secrets.bin。成功则把密钥合并进内存配置。
    pub fn unlock_secrets(&self, passphrase: Option<&str>) -> Result<(), String> {
        match secrets::load(&self.secrets_path, passphrase) {
            Ok(mut data) => {
                let legacy = self.legacy_keys.lock().unwrap().clone();
                let mut migrated = false;
                if data.api_key.trim().is_empty() && !legacy.0.trim().is_empty() {
                    data.api_key = legacy.0.clone();
                    migrated = true;
                }
                if data.vision_api_key.trim().is_empty() && !legacy.1.trim().is_empty() {
                    data.vision_api_key = legacy.1.clone();
                    migrated = true;
                }
                if migrated {
                    // 旧 config.json 的明文 key 只有在 secrets.bin 缺少对应项时才迁入；
                    // 保存失败则不把状态标记为已解锁，避免用户误以为迁移成功。
                    let outcome = secrets::save(&self.secrets_path, &data, passphrase)
                        .map_err(|e| format!("迁移旧明文 key 失败: {e}"))?;
                    self.log_event("info", "legacy-key-migrated", json!({"scheme": outcome.scheme}));
                }
                *self.legacy_keys.lock().unwrap() = (String::new(), String::new());
                self.apply_secret_to_memory(&data);
                let scheme = {
                    let mut st = self.secret_status.lock().unwrap();
                    st.exists = true;
                    st.unlocked = true;
                    st.error = None;
                    st.scheme.clone()
                };
                self.log_event("info", "secrets-unlocked", json!({"scheme": scheme}));
                Ok(())
            }
            Err(e) => {
                let mut st = self.secret_status.lock().unwrap();
                st.unlocked = false;
                st.error = Some(e.to_string());
                Err(e.to_string())
            }
        }
    }

    /// 保存密钥（可带可选启动口令）。返回实际使用的加密方案。
    pub fn save_secrets(&self, api_key: &str, vision_key: &str, passphrase: Option<&str>) -> Result<secrets::SaveOutcome, String> {
        let data = StoredSecrets { api_key: api_key.trim().to_string(), vision_api_key: vision_key.trim().to_string() };
        let outcome = secrets::save(&self.secrets_path, &data, passphrase)?;
        *self.legacy_keys.lock().unwrap() = (String::new(), String::new());
        self.apply_secret_to_memory(&data);
        let meta = secrets::read_meta(&self.secrets_path);
        {
            let mut st = self.secret_status.lock().unwrap();
            st.exists = true;
            st.unlocked = true;
            st.scheme = outcome.scheme.clone();
            st.passphrase = passphrase.is_some() || meta.map(|m| m.passphrase).unwrap_or(false);
            st.error = None;
            st.tpm_error = outcome.tpm_error.clone();
        }
        if let Some(err) = &outcome.tpm_error {
            self.log_event("warn", "secrets-tpm-fallback", json!({"error": err}));
        }
        self.log_event("info", "secrets-saved", json!({"scheme": outcome.scheme}));
        Ok(outcome)
    }

    pub fn reset_secrets(&self) -> Result<(), String> {
        secrets::delete(&self.secrets_path)?;
        { let mut d = self.data.lock().unwrap(); d.config.api.api_key.clear(); d.config.vision.api_key.clear(); }
        *self.legacy_keys.lock().unwrap() = (String::new(), String::new());
        *self.secret_status.lock().unwrap() = SecretStatus::default();
        Ok(())
    }

    /// 启动时尝试自动解锁；必要时把旧 config.json 明文 key 迁移进 secrets.bin。
    pub fn auto_unlock(&self) {
        if self.secrets_path.exists() {
            // secrets.bin 已存在时，不再允许旧 config.json 的明文 key 参与请求：
            // 先把它从内存/磁盘移走，留在内存里等待解锁后迁入 secrets.bin。
            let (legacy_api, legacy_vis) = {
                let mut d = self.data.lock().unwrap();
                (std::mem::take(&mut d.config.api.api_key), std::mem::take(&mut d.config.vision.api_key))
            };
            if !legacy_api.trim().is_empty() || !legacy_vis.trim().is_empty() {
                *self.legacy_keys.lock().unwrap() = (legacy_api, legacy_vis);
                let cfg = { self.data.lock().unwrap().config.clone() };
                match self.save_config(&cfg) {
                    Ok(_) => self.log_event("warn", "legacy-key-cleared", json!({"source": "config.json"})),
                    Err(e) => self.log_event("warn", "legacy-key-clear-failed", json!({"error": e})),
                }
            }
            let meta = secrets::read_meta(&self.secrets_path);
            let need_pw = meta.as_ref().map(|m| m.passphrase).unwrap_or(false);
            if need_pw {
                let pw = std::env::var("TIKU_PASSPHRASE").ok();
                if let Some(pw) = pw.filter(|p| !p.is_empty()) {
                    if let Err(e) = self.unlock_secrets(Some(&pw)) {
                        self.log_event("warn", "secrets-unlock-failed", json!({"error": e}));
                    }
                } else {
                    {
                        let mut st = self.secret_status.lock().unwrap();
                        st.unlocked = false;
                        st.error = Some("需要启动口令（GUI 输入或设置环境变量 TIKU_PASSPHRASE）".to_string());
                    }
                    self.log_event("warn", "secrets-locked", json!({"reason": "passphrase-required"}));
                }
            } else {
                if let Err(e) = self.unlock_secrets(None) {
                    self.log_event("warn", "secrets-unlock-failed", json!({"error": e}));
                }
            }
            return;
        }
        // 旧版迁移：config.json 里有明文 key
        let legacy = { let d = self.data.lock().unwrap(); (d.config.api.api_key.clone(), d.config.vision.api_key.clone()) };
        if !legacy.0.trim().is_empty() || !legacy.1.trim().is_empty() {
            match self.save_secrets(&legacy.0, &legacy.1, None) {
                Ok(_) => {
                    let _ = self.save_config(&{ let d = self.data.lock().unwrap(); d.config.clone() });
                    self.log_event("info", "secrets-migrated", json!({"from": "config.json", "scheme": self.secret_status().scheme}));
                }
                Err(e) => self.log_event("warn", "secrets-migrate-failed", json!({"error": e})),
            }
        }
    }

    pub fn save_cache(&self, data: &AppData) -> Result<(), String> {
        if !data.config.cache.enabled { return Ok(()); }
        let file = self.data_dir.join(&data.config.cache.file);
        if let Some(parent) = file.parent() { let _ = fs::create_dir_all(parent); }
        let cf = CacheFile { version: CACHE_VERSION, entries: data.cache.clone() };
        let s = serde_json::to_string(&cf).map_err(|e| e.to_string())?;
        fs::write(&file, s).map_err(|e| e.to_string())
    }

    pub fn save_review(&self, data: &AppData) -> Result<(), String> {
        if !data.config.review.enabled { return Ok(()); }
        let file = self.data_dir.join(&data.config.review.file);
        if let Some(parent) = file.parent() { let _ = fs::create_dir_all(parent); }
        let s = serde_json::to_string_pretty(&data.review).map_err(|e| e.to_string())?;
        fs::write(&file, s).map_err(|e| e.to_string())
    }

    pub fn log_event(&self, level: &str, msg: &str, extra: Value) {
        let extra_map = match extra {
            Value::Object(m) => m,
            Value::Null => Map::new(),
            other => { let mut m = Map::new(); m.insert("value".to_string(), other); m }
        };
        let entry = LogEntry { ts: log_timestamp(), level: level.to_string(), msg: msg.to_string(), extra: extra_map };
        let mut data = self.data.lock().unwrap();
        data.logs.push_back(entry.clone());
        let max = data.config.log.max_lines.max(50);
        while data.logs.len() > max { data.logs.pop_front(); }
        let log_file = self.data_dir.join(&data.config.log.file);
        if let Some(parent) = log_file.parent() { let _ = fs::create_dir_all(parent); }
        rotate_log_if_needed(&log_file, data.config.log.max_bytes, data.config.log.keep_files);
        if let Ok(line) = serde_json::to_string(&entry) {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_file) {
                let _ = writeln!(f, "{}", line);
            }
        }
    }

    pub fn record_api_reply(&self, reply: ApiReply) {
        let mut data = self.data.lock().unwrap();
        if !data.config.log.record_replies { return; }
        let max = data.config.log.max_replies.clamp(1, 500);
        data.replies.push_back(reply);
        while data.replies.len() > max { data.replies.pop_front(); }
    }

    pub fn clear_replies(&self) {
        self.data.lock().unwrap().replies.clear();
    }

    pub fn clear_logs(&self) -> Result<(), String> {
        let mut data = self.data.lock().unwrap();
        data.logs.clear();
        let log_file = self.data_dir.join(&data.config.log.file);
        if let Some(parent) = log_file.parent() { let _ = fs::create_dir_all(parent); }
        fs::write(&log_file, "").map_err(|e| format!("清空日志失败: {e}"))?;
        let keep = data.config.log.keep_files.clamp(1, 20);
        for i in 1..=keep {
            let _ = fs::remove_file(rotated_log_path(&log_file, i));
        }
        Ok(())
    }
}

pub fn rotated_log_path(log_file: &Path, index: usize) -> PathBuf {
    let mut name = log_file.file_name().map(|s| s.to_os_string()).unwrap_or_default();
    name.push(format!(".{index}"));
    log_file.with_file_name(name)
}

/// 在追加下一条日志前检查大小；达到上限时把 bridge.log 轮转为 .1，旧备份依次后移。
fn rotate_log_if_needed(log_file: &Path, max_bytes: u64, keep_files: usize) {
    if max_bytes == 0 { return; }
    let len = fs::metadata(log_file).map(|m| m.len()).unwrap_or(0);
    if len < max_bytes { return; }
    let keep = keep_files.clamp(1, 20);
    let _ = fs::remove_file(rotated_log_path(log_file, keep));
    for i in (1..keep).rev() {
        let src = rotated_log_path(log_file, i);
        let dst = rotated_log_path(log_file, i + 1);
        if src.exists() {
            let _ = fs::remove_file(&dst);
            let _ = fs::rename(&src, &dst);
        }
    }
    let _ = fs::rename(log_file, rotated_log_path(log_file, 1));
}

pub fn api_token_path(config_path: &Path) -> PathBuf {
    config_path.parent().map(|p| p.join("api-token.bin")).unwrap_or_else(|| PathBuf::from("api-token.bin"))
}

pub fn legacy_api_token_path(config_path: &Path) -> PathBuf {
    config_path.parent().map(|p| p.join("api-token")).unwrap_or_else(|| PathBuf::from("api-token"))
}

fn valid_api_token(token: &str) -> bool {
    token.len() >= 32 && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn persist_api_token(path: &Path, token: &str) -> Result<(), String> {
    secrets::save_token(path, token).map(|_| ()).map_err(|e| format!("保存加密 API 令牌失败: {e}"))
}

/// 令牌用 TPM/DPAPI 加密保存在 config.json 同目录的 api-token.bin，不写入 config.json。
/// 返回 (token, 警告, 是否由旧明文迁移)。旧明文 api-token 只在加密写入并校验成功后删除。
fn load_or_create_api_token(config_path: &Path) -> (String, Option<String>, bool) {
    let path = api_token_path(config_path);
    let mut warn: Option<String> = None;
    if path.exists() {
        match secrets::load_token(&path) {
            Ok(t) if valid_api_token(t.trim()) => return (t.trim().to_string(), None, false),
            Ok(_) => warn = Some("加密 API 令牌内容无效，已重新生成".to_string()),
            Err(e) => warn = Some(format!("读取加密 API 令牌失败，已重新生成: {e}")),
        }
    }
    let legacy_path = legacy_api_token_path(config_path);
    if let Ok(s) = fs::read_to_string(&legacy_path) {
        let t = s.trim().to_string();
        if valid_api_token(&t) {
            match persist_api_token(&path, &t) {
                Ok(()) => match secrets::load_token(&path) {
                    Ok(back) if back == t => {
                        let _ = fs::remove_file(&legacy_path);
                        return (t, None, true);
                    }
                    _ => {}
                },
                Err(_) => {}
            }
            // 迁移失败时保留明文文件继续可用，避免旧 OCS 配置立即失效。
            return (t, Some("旧明文 api-token 加密迁移失败，暂继续使用明文文件".to_string()), false);
        }
    }
    match secrets::random_token() {
        Ok(token) => match persist_api_token(&path, &token) {
            Ok(()) => (token, warn, false),
            Err(e) => {
                if warn.is_none() { warn = Some(e); }
                (token, warn, false)
            }
        },
        Err(e) => (String::new(), Some(format!("生成 API token 失败: {e}")), false),
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

pub fn now_iso() -> String { Utc::now().to_rfc3339() }

fn log_timestamp() -> String {
    // 日志统一使用北京时间（UTC+8，无夏令时），不依赖系统时区设置。
    let offset = chrono::FixedOffset::east_opt(8 * 3600).expect("UTC+8 is a valid fixed offset");
    Utc::now().with_timezone(&offset).to_rfc3339()
}

fn preview(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n { out.push('…'); }
    out
}

fn redact(msg: &str, key: &str) -> String {
    if key.is_empty() { msg.to_string() } else { msg.replace(key, "***") }
}

fn key_from_fields(api_key: &str, api_key_env: &str) -> String {
    if !api_key_env.is_empty() && env_key_name_allowed(api_key_env) {
        if let Ok(v) = std::env::var(api_key_env) {
            if !v.trim().is_empty() { return v; }
        }
    }
    api_key.trim().to_string()
}

fn get_api_key(api: &ApiConfig, fallback: Option<&ApiConfig>) -> String {
    let k = key_from_fields(&api.api_key, &api.api_key_env);
    if !k.is_empty() { return k; }
    if let Some(fb) = fallback {
        let k = key_from_fields(&fb.api_key, &fb.api_key_env);
        if !k.is_empty() { return k; }
    }
    String::new()
}

fn vision_api_key(v: &crate::config::VisionConfig, fallback: &ApiConfig) -> String {
    let k = key_from_fields(&v.api_key, &v.api_key_env);
    if !k.is_empty() { return k; }
    get_api_key(fallback, None)
}

pub fn api_key_configured(config: &Config) -> bool {
    !get_api_key(&config.api, None).is_empty()
}

#[derive(Clone, Debug)]
struct Provider {
    base_url: String,
    model: String,
    api_key: String,
    timeout_ms: u64,
    max_tokens: u32,
    temperature: f32,
    /// Some(true)=思考开启，Some(false)=显式关闭，None=不发送 DeepSeek 专有字段（兼容其他服务）。
    thinking: Option<bool>,
    reasoning_effort: String,
}

fn thinking_request(mode: &str, base_url: &str) -> Option<bool> {
    match normalized_thinking_mode(mode) {
        "enabled" => Some(true),
        "disabled" => if is_deepseek_endpoint(base_url) { Some(false) } else { None },
        _ => if is_deepseek_endpoint(base_url) { Some(true) } else { None },
    }
}

fn provider_for(config: &Config, images: &[String]) -> Provider {
    let use_vision = !images.is_empty() && (!config.vision.model.is_empty() || !config.vision.base_url.is_empty());
    if use_vision {
        let base_url = if config.vision.base_url.trim().is_empty() { config.api.base_url.clone() } else { config.vision.base_url.clone() };
        let model = if config.vision.model.trim().is_empty() { config.api.model.clone() } else { config.vision.model.clone() };
        let thinking_mode = if config.vision.thinking_mode.trim().is_empty() { &config.api.thinking_mode } else { &config.vision.thinking_mode };
        let effort = if config.vision.reasoning_effort.trim().is_empty() { &config.api.reasoning_effort } else { &config.vision.reasoning_effort };
        let thinking = thinking_request(thinking_mode, &base_url);
        Provider {
            base_url,
            model,
            api_key: vision_api_key(&config.vision, &config.api),
            timeout_ms: if config.vision.timeout_ms > 0 { config.vision.timeout_ms } else { config.api.timeout_ms },
            max_tokens: if config.vision.max_tokens > 0 { config.vision.max_tokens } else { config.api.max_tokens },
            temperature: if config.vision.temperature != 0.0 { config.vision.temperature } else { config.api.temperature },
            thinking,
            reasoning_effort: normalized_reasoning_effort(effort).to_string(),
        }
    } else {
        Provider {
            base_url: config.api.base_url.clone(),
            model: config.api.model.clone(),
            api_key: get_api_key(&config.api, None),
            timeout_ms: config.api.timeout_ms,
            max_tokens: config.api.max_tokens,
            temperature: config.api.temperature,
            thinking: thinking_request(&config.api.thinking_mode, &config.api.base_url),
            reasoning_effort: normalized_reasoning_effort(&config.api.reasoning_effort).to_string(),
        }
    }
}

struct LlmResult {
    text: String,
    reasoning_content: String,
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    model: String,
    finish_reason: String,
    reasoning_tokens: u64,
    thinking: bool,
    latency_ms: u64,
}

async fn call_llm(state: &AppState, title: &str, options: &[String], qtype: &str, images: &[String], config: &Config) -> Result<LlmResult, String> {
    let p = provider_for(config, images);
    if p.api_key.is_empty() { return Err("missing-api-key".to_string()); }
    if p.model.is_empty() { return Err("missing-model".to_string()); }
    validate_api_base_url(&p.base_url, config.allow_insecure_http)?;
    let base = p.base_url.trim_end_matches('/');
    let url = if base.ends_with("/chat/completions") { base.to_string() } else { format!("{}/chat/completions", base) };
    let prompt = build_prompt(title, options, qtype, !images.is_empty());
    let content = if images.is_empty() {
        Value::String(prompt)
    } else {
        let mut arr = vec![json!({"type": "text", "text": prompt})];
        for img in images { arr.push(json!({"type": "image_url", "image_url": {"url": img}})); }
        Value::Array(arr)
    };
    let mut body = json!({
        "model": p.model,
        "messages": [
            {"role": "system", "content": build_system_prompt()},
            {"role": "user", "content": content}
        ],
        "temperature": p.temperature,
        "max_tokens": p.max_tokens,
        "stream": false
    });
    match p.thinking {
        Some(true) => {
            body["thinking"] = json!({"type": "enabled"});
            body["reasoning_effort"] = json!(p.reasoning_effort);
        }
        Some(false) => {
            body["thinking"] = json!({"type": "disabled"});
        }
        None => {}
    }
    let started = Instant::now();
    let resp = state.http.post(&url)
        .header("Authorization", format!("Bearer {}", p.api_key))
        .header("Content-Type", "application/json")
        .timeout(Duration::from_millis(p.timeout_ms.max(1000)))
        .json(&body)
        .send()
        .await;
    let resp = match resp {
        Ok(r) => r,
        Err(e) => {
            let m = if e.is_timeout() { "timeout".to_string() } else { e.to_string() };
            return Err(redact(&m, &p.api_key));
        }
    };
    let status = resp.status();
    let text = match read_body_limited(resp, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) => return Err(redact(&e, &p.api_key)),
    };
    let json: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = json.get("error").and_then(|e| e.get("message")).and_then(|v| v.as_str())
            .or_else(|| json.get("message").and_then(|v| v.as_str()))
            .map(|s| s.to_string()).unwrap_or_else(|| text.clone());
        let msg: String = msg.chars().take(300).collect();
        return Err(redact(&format!("api-{}: {}", status.as_u16(), msg), &p.api_key));
    }
    let choice = json.get("choices").and_then(|c| c.get(0));
    let message = choice.and_then(|c| c.get("message"));
    let finish_reason = choice.and_then(|c| c.get("finish_reason")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let content_text = message.and_then(|m| m.get("content")).and_then(|v| v.as_str()).unwrap_or("");
    let reasoning_content = message.and_then(|m| m.get("reasoning_content"))
        .and_then(|v| v.as_str()).unwrap_or("").to_string();
    let response_model = json.get("model").and_then(|v| v.as_str()).unwrap_or(&p.model).to_string();
    if finish_reason == "length" {
        return Err(format!("truncated-response: maxTokens={}，请提高 maxTokens 或降低思考强度", p.max_tokens));
    }
    if content_text.trim().is_empty() {
        let reasoning_only = message.and_then(|m| m.get("reasoning_content"))
            .and_then(|v| v.as_str()).map(|s| !s.trim().is_empty()).unwrap_or(false);
        return Err(if reasoning_only {
            "empty-response: reasoning-only（请提高 maxTokens 或降低思考强度）".to_string()
        } else if finish_reason.is_empty() {
            "empty-response".to_string()
        } else {
            format!("empty-response: finish={finish_reason}")
        });
    }
    let usage = json.get("usage").cloned().unwrap_or(Value::Null);
    let prompt_tokens = usage.get("prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let completion_tokens = usage.get("completion_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let total_tokens = usage.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(prompt_tokens + completion_tokens);
    let reasoning_tokens = usage.pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(|v| v.as_u64())
        .or_else(|| usage.get("reasoning_tokens").and_then(|v| v.as_u64()))
        .unwrap_or(0);
    Ok(LlmResult {
        text: content_text.to_string(),
        reasoning_content,
        prompt_tokens,
        completion_tokens,
        total_tokens,
        model: response_model,
        finish_reason,
        reasoning_tokens,
        thinking: p.thinking == Some(true),
        latency_ms: started.elapsed().as_millis() as u64,
    })
}

fn cache_key(title: &str, options: &[String], qtype: &str, images: &[String], provider: &Provider) -> String {
    let imgs: Vec<String> = images.iter().map(|u| sha1_hex(u)).collect();
    let payload = json!({
        "v": CACHE_VERSION,
        "title": title,
        "options": options,
        "type": qtype,
        "images": imgs,
        "baseURL": provider.base_url,
        "model": provider.model,
        "thinking": provider.thinking,
        "reasoningEffort": provider.reasoning_effort
    });
    sha1_hex(&payload.to_string())
}

fn upsert_review(data: &mut AppData, hash: &str, title: &str, options: &[String], qtype: &str, images_count: usize, reason: &str) {
    if !data.config.review.enabled { return; }
    let now = now_iso();
    let item = data.review.items.entry(hash.to_string()).or_insert_with(|| ReviewItem {
        hash: hash.to_string(),
        title: title.to_string(),
        options: options.to_vec(),
        qtype: qtype.to_string(),
        images_count,
        reason: None,
        resolved: false,
        manual_answer: None,
        auto_answer: None,
        created_at: now.clone(),
        updated_at: now.clone(),
    });
    item.title = title.to_string();
    item.options = options.to_vec();
    item.qtype = qtype.to_string();
    item.images_count = images_count;
    item.reason = Some(reason.to_string());
    item.resolved = false;
    item.updated_at = now;
}

pub async fn handle_query(state: &AppState, title: String, options: Vec<String>, qtype: String, images: Vec<String>) -> Value {
    let title = title.trim().to_string();
    if title.is_empty() { return json!({"code": 0, "reason": "empty-title"}); }
    let hash = sha1_hex(&format!("{}\n{}\n{}", title, options.join("\n"), qtype));
    {
        let mut data = state.data.lock().unwrap();
        data.stats.queries += 1;
        let manual = data.review.items.get(&hash).and_then(|item| item.manual_answer.clone());
        if let Some(a) = manual {
            data.stats.manual += 1;
            data.stats.hits += 1;
            return json!({"code": 1, "q": title, "a": a});
        }
    }
    let config = { let data = state.data.lock().unwrap(); data.config.clone() };
    let provider = provider_for(&config, &images);
    let ckey = cache_key(&title, &options, &qtype, &images, &provider);
    {
        let mut data = state.data.lock().unwrap();
        if config.cache.enabled {
            let entry = data.cache.get(&ckey).cloned();
            if let Some(entry) = entry {
                let expired = config.cache.ttl_ms > 0 && entry.created_at > 0 && now_ms().saturating_sub(entry.created_at) > config.cache.ttl_ms;
                if !expired {
                    data.stats.cached += 1;
                    data.stats.hits += 1;
                    return json!({"code": 1, "q": title, "a": entry.a});
                }
            }
        }
    }
    let sem = { state.semaphore.lock().unwrap().clone() };
    let _permit = match sem.acquire().await { Ok(p) => p, Err(e) => return json!({"code": 0, "q": title, "reason": format!("semaphore: {e}")}) };
    let result = call_llm(state, &title, &options, &qtype, &images, &config).await;
    match result {
        Ok(llm) => {
            let parsed = parse_answer(&qtype, &options, &llm.text, &title);
            if config.log.record_replies {
                state.record_api_reply(ApiReply {
                    ts: now_iso(),
                    title: title.clone(),
                    qtype: qtype.clone(),
                    model: llm.model.clone(),
                    finish_reason: llm.finish_reason.clone(),
                    thinking: llm.thinking,
                    reasoning_tokens: llm.reasoning_tokens,
                    latency_ms: llm.latency_ms,
                    total_tokens: llm.total_tokens,
                    images: images.len(),
                    parsed_answer: parsed.clone(),
                    content: llm.text.clone(),
                    reasoning_content: llm.reasoning_content.clone(),
                });
            }
            let preview_chars = config.log.preview_chars.clamp(20, 2000);
            match parsed {
            Some(a) => {
                {
                    let mut data = state.data.lock().unwrap();
                    data.stats.api_hits += 1;
                    data.stats.hits += 1;
                    data.stats.tokens_in += llm.prompt_tokens;
                    data.stats.tokens_out += llm.completion_tokens;
                    data.stats.total_latency_ms += llm.latency_ms;
                    data.stats.last_latency_ms = llm.latency_ms;
                    if config.cache.enabled {
                        data.cache.insert(ckey.clone(), CacheEntry { a: a.clone(), created_at: now_ms() });
                        let max = config.cache.max_entries.max(100);
                        while data.cache.len() > max {
                            if let Some(k) = data.cache.keys().next().cloned() { data.cache.remove(&k); } else { break; }
                        }
                    }
                    if let Some(item) = data.review.items.get_mut(&hash) {
                        if item.manual_answer.is_none() {
                            item.resolved = true;
                            item.auto_answer = Some(a.clone());
                            item.reason = None;
                            item.updated_at = now_iso();
                        }
                    }
                    let _ = state.save_cache(&data);
                    let _ = state.save_review(&data);
                }
                state.log_event("info", "hit", json!({"title": preview(&title, preview_chars), "type": qtype, "answer": preview(&a, 120), "model": llm.model, "finish": llm.finish_reason, "thinking": llm.thinking, "reasoningTokens": llm.reasoning_tokens, "latencyMs": llm.latency_ms, "tokens": llm.total_tokens, "images": images.len()}));
                json!({"code": 1, "q": title, "a": a})
            }
            None => {
                {
                    let mut data = state.data.lock().unwrap();
                    data.stats.failures += 1;
                    upsert_review(&mut data, &hash, &title, &options, &qtype, images.len(), "unparsed-answer");
                    let _ = state.save_review(&data);
                }
                state.log_event("warn", "unparsed", json!({"title": preview(&title, preview_chars), "type": qtype, "raw": preview(&llm.text, 300), "model": llm.model}));
                json!({"code": 0, "q": title, "reason": "unparsed-answer"})
            }
            }
        }
        Err(reason) => {
            {
                let mut data = state.data.lock().unwrap();
                data.stats.failures += 1;
                upsert_review(&mut data, &hash, &title, &options, &qtype, images.len(), &reason);
                let _ = state.save_review(&data);
            }
            let preview_chars = config.log.preview_chars.clamp(20, 2000);
            state.log_event("error", "fail", json!({"title": preview(&title, preview_chars), "type": qtype, "reason": preview(&reason, 200)}));
            json!({"code": 0, "q": title, "reason": reason})
        }
    }
}

pub fn manual_save(state: &AppState, hash: &str, answer: &str) -> Result<String, String> {
    let (item, a) = {
        let data = state.data.lock().unwrap();
        let item = data.review.items.get(hash).cloned().ok_or_else(|| "review item not found".to_string())?;
        let a = parse_answer(&item.qtype, &item.options, answer, &item.title).ok_or_else(|| "答案无法解析或无法匹配选项".to_string())?;
        (item, a)
    };
    {
        let mut data = state.data.lock().unwrap();
        if let Some(it) = data.review.items.get_mut(hash) {
            it.manual_answer = Some(a.clone());
            it.resolved = true;
            it.reason = None;
            it.updated_at = now_iso();
        }
        let _ = state.save_review(&data);
    }
    let preview_chars = { state.data.lock().unwrap().config.log.preview_chars.clamp(20, 2000) };
    state.log_event("info", "manual", json!({"title": preview(&item.title, preview_chars), "answer": preview(&a, 120)}));
    Ok(a)
}

pub fn manual_clear(state: &AppState, hash: &str) -> Result<(), String> {
    let mut data = state.data.lock().unwrap();
    if let Some(it) = data.review.items.get_mut(hash) {
        it.manual_answer = None;
        it.resolved = false;
        it.updated_at = now_iso();
    }
    state.save_review(&data)
}

pub fn review_delete(state: &AppState, hash: &str) -> Result<(), String> {
    let mut data = state.data.lock().unwrap();
    data.review.items.remove(hash);
    state.save_review(&data)
}

pub fn clear_cache(state: &AppState) -> Result<(), String> {
    let mut data = state.data.lock().unwrap();
    data.cache.clear();
    state.save_cache(&data)
}

#[cfg(test)]
mod log_time_tests {
    use super::*;

    #[test]
    fn log_timestamp_uses_beijing_time() {
        let ts = log_timestamp();
        let parsed = chrono::DateTime::parse_from_rfc3339(&ts).expect("valid RFC 3339 timestamp");
        assert_eq!(parsed.offset().local_minus_utc(), 8 * 3600);
        assert!(ts.ends_with("+08:00"));
        let drift = (Utc::now() - parsed.with_timezone(&Utc)).num_seconds().abs();
        assert!(drift <= 5, "timestamp should be close to current UTC time, drift={drift}s");
    }

    #[test]
    fn official_deepseek_default_enables_thinking() {
        let p = provider_for(&Config::default(), &[]);
        assert_eq!(p.model, "deepseek-flash");
        assert_eq!(p.thinking, Some(true));
        assert_eq!(p.reasoning_effort, "high");
    }

    #[test]
    fn custom_provider_omits_deepseek_fields_by_default() {
        let mut cfg = Config::default();
        cfg.api.base_url = "https://example.com/v1".to_string();
        cfg.api.model = "some-model".to_string();
        let p = provider_for(&cfg, &[]);
        assert_eq!(p.thinking, None);
    }

    #[test]
    fn explicit_thinking_controls_override_auto() {
        let mut cfg = Config::default();
        cfg.api.thinking_mode = "disabled".to_string();
        assert_eq!(provider_for(&cfg, &[]).thinking, Some(false));

        cfg.api.base_url = "https://example.com/v1".to_string();
        cfg.api.thinking_mode = "enabled".to_string();
        cfg.api.reasoning_effort = "max".to_string();
        let p = provider_for(&cfg, &[]);
        assert_eq!(p.thinking, Some(true));
        assert_eq!(p.reasoning_effort, "max");
    }

    #[test]
    fn cache_key_includes_thinking_settings() {
        let cfg = Config::default();
        let p1 = provider_for(&cfg, &[]);
        let k1 = cache_key("题干", &vec!["甲".to_string()], "single", &[], &p1);
        let mut cfg2 = cfg.clone();
        cfg2.api.reasoning_effort = "low".to_string();
        let p2 = provider_for(&cfg2, &[]);
        let k2 = cache_key("题干", &vec!["甲".to_string()], "single", &[], &p2);
        assert_ne!(k1, k2);
        let mut cfg3 = cfg.clone();
        cfg3.api.thinking_mode = "disabled".to_string();
        let p3 = provider_for(&cfg3, &[]);
        let k3 = cache_key("题干", &vec!["甲".to_string()], "single", &[], &p3);
        assert_ne!(k1, k3);
    }

    #[test]
    fn rotates_log_files_and_keeps_limit() {
        let dir = std::env::temp_dir().join(format!("tiku-log-rotate-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("bridge.log");
        fs::write(&log, "x".repeat(200)).unwrap();
        rotate_log_if_needed(&log, 100, 2);
        assert!(!log.exists());
        assert!(rotated_log_path(&log, 1).exists());
        assert!(!rotated_log_path(&log, 2).exists());

        fs::write(&log, "y".repeat(200)).unwrap();
        rotate_log_if_needed(&log, 100, 2);
        assert_eq!(fs::read_to_string(rotated_log_path(&log, 1)).unwrap(), "y".repeat(200));
        assert_eq!(fs::read_to_string(rotated_log_path(&log, 2)).unwrap(), "x".repeat(200));

        fs::write(&log, "z".repeat(200)).unwrap();
        rotate_log_if_needed(&log, 100, 2);
        assert_eq!(fs::read_to_string(rotated_log_path(&log, 1)).unwrap(), "z".repeat(200));
        assert_eq!(fs::read_to_string(rotated_log_path(&log, 2)).unwrap(), "y".repeat(200));
        assert!(!log.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_logs_clears_memory_and_rotated_files() {
        let dir = std::env::temp_dir().join(format!("tiku-log-clear-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let state = AppState::new(Config::default(), dir.join("config.json"), dir.clone());
        state.log_event("info", "test", json!({}));
        let log = dir.join("bridge.log");
        assert!(log.exists());
        fs::write(rotated_log_path(&log, 1), "old").unwrap();
        state.clear_logs().unwrap();
        assert!(state.data.lock().unwrap().logs.is_empty());
        assert_eq!(fs::read_to_string(&log).unwrap(), "");
        assert!(!rotated_log_path(&log, 1).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_replies_are_capped_in_memory() {
        let dir = std::env::temp_dir().join(format!("tiku-replies-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::default();
        cfg.log.max_replies = 2;
        let state = AppState::new(cfg, dir.join("config.json"), dir.clone());
        for i in 0..3 {
            state.record_api_reply(ApiReply {
                ts: i.to_string(),
                title: format!("q{i}"),
                qtype: "single".into(),
                model: "deepseek-flash".into(),
                finish_reason: "stop".into(),
                thinking: true,
                reasoning_tokens: 1,
                latency_ms: 1,
                total_tokens: 2,
                images: 0,
                parsed_answer: Some("甲".into()),
                content: format!("c{i}"),
                reasoning_content: String::new(),
            });
        }
        let d = state.data.lock().unwrap();
        assert_eq!(d.replies.len(), 2);
        assert_eq!(d.replies.front().unwrap().title, "q1");
        assert_eq!(d.replies.back().unwrap().title, "q2");
        drop(d);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn api_token_is_generated_persisted_and_regenerated() {
        let dir = std::env::temp_dir().join(format!("tiku-token-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.json");
        let state = AppState::new(Config::default(), config_path.clone(), dir.clone());
        let token = state.api_token();
        assert!(token.len() >= 32);
        assert!(state.token_matches(&token));
        assert!(!state.token_matches(""));
        assert!(!state.token_matches("wrong"));
        assert!(api_token_path(&config_path).exists());
        let saved = fs::read_to_string(api_token_path(&config_path)).unwrap();
        assert!(!saved.contains(&token), "token file must be encrypted");
        assert_eq!(secrets::load_token(&api_token_path(&config_path)).unwrap(), token);

        let token2 = state.regenerate_api_token().unwrap();
        assert_ne!(token, token2);
        assert!(state.token_matches(&token2));
        assert!(!state.token_matches(&token));
        assert_eq!(secrets::load_token(&api_token_path(&config_path)).unwrap(), token2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_plaintext_token_is_encrypted_and_removed() {
        let dir = std::env::temp_dir().join(format!("tiku-token-migrate-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.json");
        let legacy = "b".repeat(64);
        fs::write(legacy_api_token_path(&config_path), &legacy).unwrap();
        let state = AppState::new(Config::default(), config_path.clone(), dir.clone());
        assert_eq!(state.api_token(), legacy);
        assert!(!legacy_api_token_path(&config_path).exists(), "plaintext token must be removed after migration");
        let raw = fs::read_to_string(api_token_path(&config_path)).unwrap();
        assert!(!raw.contains(&legacy));
        assert_eq!(secrets::load_token(&api_token_path(&config_path)).unwrap(), legacy);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_secrets_keeps_encrypted_api_token() {
        let dir = std::env::temp_dir().join(format!("tiku-token-reset-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.json");
        let state = AppState::new(Config::default(), config_path.clone(), dir.clone());
        let token = state.api_token();
        state.save_secrets("secret-key", "", None).unwrap();
        state.reset_secrets().unwrap();
        assert_eq!(state.api_token(), token);
        assert_eq!(secrets::load_token(&api_token_path(&config_path)).unwrap(), token);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_plaintext_key_is_removed_when_secrets_exist() {
        let dir = std::env::temp_dir().join(format!("tiku-legacy-clear-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.json");
        let state = AppState::new(Config::default(), config_path.clone(), dir.clone());
        state.save_secrets("secret-key", "", None).unwrap();
        let mut cfg = Config::default();
        cfg.api.api_key = "plain-key".to_string();
        crate::config::save_config(&config_path, &cfg).unwrap();
        let state2 = AppState::new(cfg, config_path.clone(), dir.clone());
        state2.auto_unlock();
        let disk = fs::read_to_string(&config_path).unwrap();
        assert!(!disk.contains("plain-key"), "legacy plaintext key must be removed from config.json");
        let d = state2.data.lock().unwrap();
        assert_eq!(d.config.api.api_key, "secret-key");
        drop(d);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_plaintext_key_migrates_into_empty_secret() {
        let dir = std::env::temp_dir().join(format!("tiku-legacy-migrate-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.json");
        let state = AppState::new(Config::default(), config_path.clone(), dir.clone());
        state.save_secrets("", "", None).unwrap();
        let mut cfg = Config::default();
        cfg.api.api_key = "plain-key".to_string();
        crate::config::save_config(&config_path, &cfg).unwrap();
        let state2 = AppState::new(cfg, config_path.clone(), dir.clone());
        state2.auto_unlock();
        let d = state2.data.lock().unwrap();
        assert_eq!(d.config.api.api_key, "plain-key");
        drop(d);
        let disk = fs::read_to_string(&config_path).unwrap();
        assert!(!disk.contains("plain-key"));
        let loaded = crate::secrets::load(&state2.secrets_path, None).unwrap();
        assert_eq!(loaded.api_key, "plain-key");
        let _ = fs::remove_dir_all(&dir);
    }
}
