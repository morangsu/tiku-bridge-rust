use crate::answer::{build_prompt, build_system_prompt, parse_answer, sha1_hex};
use crate::config::{is_deepseek_endpoint, normalized_reasoning_effort, normalized_thinking_mode, ApiConfig, Config};
use crate::secrets::{self, StoredSecrets};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;

pub const CACHE_VERSION: u32 = 4;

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

pub struct AppData {
    pub config: Config,
    pub stats: Stats,
    pub cache: HashMap<String, CacheEntry>,
    pub review: ReviewStore,
    pub logs: VecDeque<LogEntry>,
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
        let status = match secrets::read_meta(&secrets_path) {
            Some(m) => SecretStatus { exists: true, scheme: m.scheme, passphrase: m.passphrase, unlocked: false, error: None, tpm_error: m.tpm_error },
            None => SecretStatus::default(),
        };
        Self {
            data: Arc::new(Mutex::new(AppData { config, stats: Stats::default(), cache, review, logs, started_at: Instant::now() })),
            config_path,
            data_dir,
            secrets_path,
            secret_status: Mutex::new(status),
            http,
            semaphore: Arc::new(Mutex::new(Arc::new(Semaphore::new(concurrency)))),
        }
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
            Ok(data) => {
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
        *self.secret_status.lock().unwrap() = SecretStatus::default();
        Ok(())
    }

    /// 启动时尝试自动解锁；必要时把旧 config.json 明文 key 迁移进 secrets.bin。
    pub fn auto_unlock(&self) {
        if self.secrets_path.exists() {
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
        let log_file = {
            let mut data = self.data.lock().unwrap();
            data.logs.push_back(entry.clone());
            let max = data.config.log.max_lines.max(50);
            while data.logs.len() > max { data.logs.pop_front(); }
            self.data_dir.join(&data.config.log.file)
        };
        if let Ok(line) = serde_json::to_string(&entry) {
            if let Some(parent) = log_file.parent() { let _ = fs::create_dir_all(parent); }
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_file) {
                let _ = writeln!(f, "{}", line);
            }
        }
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
    if !api_key_env.is_empty() {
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
    let text = resp.text().await.unwrap_or_default();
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
        Ok(llm) => match parse_answer(&qtype, &options, &llm.text, &title) {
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
                state.log_event("info", "hit", json!({"title": preview(&title, 80), "type": qtype, "answer": preview(&a, 120), "model": llm.model, "finish": llm.finish_reason, "thinking": llm.thinking, "reasoningTokens": llm.reasoning_tokens, "latencyMs": llm.latency_ms, "tokens": llm.total_tokens, "images": images.len()}));
                json!({"code": 1, "q": title, "a": a})
            }
            None => {
                {
                    let mut data = state.data.lock().unwrap();
                    data.stats.failures += 1;
                    upsert_review(&mut data, &hash, &title, &options, &qtype, images.len(), "unparsed-answer");
                    let _ = state.save_review(&data);
                }
                state.log_event("warn", "unparsed", json!({"title": preview(&title, 80), "type": qtype, "raw": preview(&llm.text, 300), "model": llm.model}));
                json!({"code": 0, "q": title, "reason": "unparsed-answer"})
            }
        },
        Err(reason) => {
            {
                let mut data = state.data.lock().unwrap();
                data.stats.failures += 1;
                upsert_review(&mut data, &hash, &title, &options, &qtype, images.len(), &reason);
                let _ = state.save_review(&data);
            }
            state.log_event("error", "fail", json!({"title": preview(&title, 80), "type": qtype, "reason": preview(&reason, 200)}));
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
    state.log_event("info", "manual", json!({"title": preview(&item.title, 80), "answer": preview(&a, 120)}));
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
}
