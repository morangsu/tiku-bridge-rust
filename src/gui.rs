use crate::config::{is_deepseek_endpoint, is_loopback_host, ocs_config, validate_config, Config};
use crate::core::{self, api_key_configured, AppState};
use eframe::egui;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab { Status, Review, Replies, Config }

fn open_in_file_manager(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

pub struct ServerHandle {
    running: bool,
    port: u16,
    shutdown: Option<oneshot::Sender<()>>,
    join: Option<JoinHandle<()>>,
    error: Option<String>,
}

pub struct TikuApp {
    runtime: Arc<Runtime>,
    state: Arc<AppState>,
    config_path: PathBuf,
    data_dir: PathBuf,
    tab: Tab,
    config_edit: Config,
    status_msg: String,
    server: ServerHandle,
    selected_review: Option<String>,
    review_input: String,
    only_pending: bool,
    key_input: String,
    vision_key_input: String,
    passphrase_input: String,
    use_passphrase: bool,
    unlock_input: String,
    unlock_prompt_open: bool,
    unlock_prompt_focus: bool,
    unlock_error: String,
}

fn fmt_uptime(sec: u64) -> String {
    let h = sec / 3600;
    let m = (sec % 3600) / 60;
    let s = sec % 60;
    if h > 0 { format!("{}h{}m", h, m) } else if m > 0 { format!("{}m{}s", m, s) } else { format!("{}s", s) }
}

/// 以管理员身份启动当前 exe 的 `--tpm-init` 辅助模式，等待其完成。
/// 仅首次在“普通用户不能创建 TPM 密钥”的机器上需要 UAC。
#[cfg(windows)]
fn run_tpm_init_elevated() -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = std::env::current_exe().map_err(|e| format!("获取 exe 路径失败: {e}"))?;
    let nonce = crate::secrets::random_token().map_err(|e| format!("生成临时文件名失败: {e}"))?;
    let result_path = std::env::temp_dir().join(format!(
        "tiku-tpm-init-{}-{}.txt",
        std::process::id(),
        &nonce[..32]
    ));
    let params = format!("--tpm-init --tpm-init-result \"{}\"", result_path.display());
    let wide = |s: &OsStr| -> Vec<u16> { s.encode_wide().chain(std::iter::once(0)).collect() };
    let exe_w = wide(exe.as_os_str());
    let params_w = wide(OsStr::new(&params));
    let verb_w = wide(OsStr::new("runas"));

    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(exe_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
        if com.is_ok() { unsafe { CoUninitialize(); } }
        let code = e.code().0 as u32;
        if (code & 0xFFFF) == ERROR_CANCELLED.0 {
            return Err("已取消管理员授权".to_string());
        }
        return Err(format!("UAC 启动失败: {e}"));
    }
    let mut exit_code = 0u32;
    unsafe {
        if !info.hProcess.is_invalid() {
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = GetExitCodeProcess(info.hProcess, &mut exit_code);
            let _ = CloseHandle(info.hProcess);
        }
    }
    if com.is_ok() { unsafe { CoUninitialize(); } }

    let text = std::fs::read_to_string(&result_path).unwrap_or_default();
    let _ = std::fs::remove_file(&result_path);
    if exit_code == 0 && text.starts_with("OK") {
        Ok(())
    } else {
        let detail = text.strip_prefix("ERR:").unwrap_or(&text).trim();
        if detail.is_empty() {
            Err(format!("管理员初始化失败（退出码 {}）", exit_code))
        } else {
            Err(detail.to_string())
        }
    }
}

#[cfg(not(windows))]
fn run_tpm_init_elevated() -> Result<(), String> { Err("仅支持 Windows".to_string()) }

fn setup_fonts(ctx: &egui::Context) {
    let candidates = ["C:\\Windows\\Fonts\\simhei.ttf", "C:\\Windows\\Fonts\\Deng.ttf", "C:\\Windows\\Fonts\\msyh.ttc"];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("cjk".to_string(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "cjk".to_string());
            fonts.families.entry(egui::FontFamily::Monospace).or_default().insert(0, "cjk".to_string());
            ctx.set_fonts(fonts);
            return;
        }
    }
}

impl TikuApp {
    pub fn new(cc: &eframe::CreationContext<'_>, runtime: Arc<Runtime>, state: Arc<AppState>, config_path: PathBuf, data_dir: PathBuf, config: Config) -> Self {
        let fonts_start = std::time::Instant::now();
        setup_fonts(&cc.egui_ctx);
        state.log_event("info", "setup-fonts", serde_json::json!({"ms": fonts_start.elapsed().as_millis() as u64}));
        let start_tab = match std::env::var("TIKU_START_TAB").ok().as_deref() {
            Some("config") => Tab::Config,
            Some("review") => Tab::Review,
            _ => Tab::Status,
        };
        let port = config.port;
        let secret_status = state.secret_status();
        let need_passphrase = secret_status.exists && secret_status.passphrase && !secret_status.unlocked;
        let mut app = Self {
            runtime,
            state,
            config_path,
            data_dir,
            tab: start_tab,
            config_edit: config,
            status_msg: if need_passphrase { "密钥已锁定：请输入启动口令解锁（未解锁前服务不会启动）".to_string() } else { String::new() },
            server: ServerHandle { running: false, port, shutdown: None, join: None, error: None },
            selected_review: None,
            review_input: String::new(),
            only_pending: true,
            key_input: String::new(),
            vision_key_input: String::new(),
            passphrase_input: String::new(),
            use_passphrase: secret_status.passphrase,
            unlock_input: String::new(),
            unlock_prompt_open: need_passphrase,
            unlock_prompt_focus: need_passphrase,
            unlock_error: String::new(),
        };
        if !need_passphrase {
            app.start_server();
        }
        app
    }

    fn secret_locked(&self) -> bool {
        let st = self.state.secret_status();
        st.exists && st.passphrase && !st.unlocked
    }

    fn try_unlock(&mut self, start_server_after: bool) {
        let pw = self.unlock_input.clone();
        if pw.is_empty() {
            self.unlock_error = "请输入启动口令".to_string();
            return;
        }
        match self.state.unlock_secrets(Some(&pw)) {
            Ok(_) => {
                self.unlock_input.clear();
                self.unlock_error.clear();
                self.status_msg = "已解锁密钥".to_string();
                if start_server_after && !self.server.running {
                    self.start_server();
                }
            }
            Err(e) => {
                self.unlock_error = e.clone();
                self.status_msg = format!("解锁失败: {e}");
            }
        }
    }

    fn show_unlock_prompt(&mut self) {
        self.unlock_input.clear();
        self.unlock_error.clear();
        self.unlock_prompt_open = true;
        self.unlock_prompt_focus = true;
    }

    fn start_server(&mut self) {
        if self.server.running { return; }
        if self.secret_locked() {
            self.server.error = Some("密钥未解锁：请先输入启动口令，未解锁前不会启动本地服务".to_string());
            self.status_msg = "密钥未解锁：请先输入启动口令".to_string();
            return;
        }
        let bind_start = std::time::Instant::now();
        let config = { let d = self.state.data.lock().unwrap(); d.config.clone() };
        let host = if config.host.trim().is_empty() { "127.0.0.1".to_string() } else { config.host.clone() };
        if !is_loopback_host(&host) && !config.allow_remote_bind {
            self.server.error = Some(format!("监听地址 {} 不是回环地址；如确需对外监听，请在配置页勾选「允许非回环监听」并保存", host));
            self.status_msg = "拒绝绑定非回环地址".to_string();
            return;
        }
        let addr_str = format!("{}:{}", host, config.port);
        let addr: SocketAddr = match addr_str.parse() {
            Ok(a) => a,
            Err(e) => { self.server.error = Some(format!("地址无效 {}: {}", addr_str, e)); return; }
        };
        let listener = match self.runtime.block_on(async { tokio::net::TcpListener::bind(addr).await }) {
            Ok(l) => l,
            Err(e) => { self.server.error = Some(format!("端口 {} 绑定失败: {}", config.port, e)); self.server.running = false; return; }
        };
        let (tx, rx) = oneshot::channel::<()>();
        let state = self.state.clone();
        let join = self.runtime.spawn(async move {
            let app = crate::server::router(state);
            let _ = axum::serve(listener, app).with_graceful_shutdown(async move { let _ = rx.await; }).await;
        });
        self.server.running = true;
        self.server.port = config.port;
        self.server.shutdown = Some(tx);
        self.server.join = Some(join);
        self.server.error = None;
        self.state.log_event("info", "server-start", serde_json::json!({"port": config.port, "bindMs": bind_start.elapsed().as_millis() as u64}));
        self.status_msg = format!("服务已启动: http://{}:{}", host, config.port);
    }

    fn stop_server(&mut self) {
        if let Some(tx) = self.server.shutdown.take() { let _ = tx.send(()); }
        self.server.running = false;
        self.server.join = None;
        self.runtime.block_on(async { tokio::time::sleep(Duration::from_millis(150)).await; });
        self.state.log_event("info", "server-stop", serde_json::json!({}));
        self.status_msg = "服务已停止".to_string();
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Tiku-Bridge");
            ui.separator();
            if self.secret_locked() {
                ui.colored_label(egui::Color32::from_rgb(224, 176, 80), "密钥未解锁");
                if ui.button("解锁密钥").clicked() { self.show_unlock_prompt(); }
            } else if self.server.running {
                ui.colored_label(egui::Color32::from_rgb(78, 201, 160), format!("服务运行中 :{}", self.server.port));
                if ui.button("停止").clicked() { self.stop_server(); }
            } else {
                ui.colored_label(egui::Color32::from_rgb(224, 108, 108), "服务已停止");
                if ui.button("启动").clicked() { self.start_server(); }
            }
            if ui.button("复制 OCS 配置").clicked() {
                let port = { let d = self.state.data.lock().unwrap(); d.config.port };
                let token = self.state.api_token();
                if token.is_empty() {
                    self.status_msg = "API 令牌为空（无法生成 api-token），请检查目录写入权限".to_string();
                } else {
                    ui.ctx().copy_text(ocs_config(port, &token));
                    self.status_msg = "已复制 OCS 配置到剪贴板（含本机 API 令牌，请勿公开分享）".to_string();
                }
            }
            if let Some(err) = &self.server.error {
                ui.colored_label(egui::Color32::from_rgb(224, 108, 108), err);
            }
        });
    }

    fn unlock_modal(&mut self, ctx: &egui::Context) {
        let mut submit = false;
        let mut later = false;
        egui::Modal::new(egui::Id::unique("unlock_modal")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading("解锁本机密钥");
            ui.label("已启用启动口令。输入口令后才会加载 API Key 并启动本地服务。");
            let resp = ui.add(egui::TextEdit::singleline(&mut self.unlock_input).password(true).hint_text("启动口令").desired_width(f32::INFINITY));
            if self.unlock_prompt_focus {
                resp.request_focus();
                self.unlock_prompt_focus = false;
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            if !self.unlock_error.is_empty() {
                ui.colored_label(egui::Color32::from_rgb(224, 108, 108), &self.unlock_error);
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(!self.unlock_input.is_empty(), egui::Button::new("解锁")).clicked() { submit = true; }
                if ui.button("稍后").clicked() { later = true; }
            });
            ui.small("未解锁前本地 HTTP 服务不会启动。也可设置环境变量 TIKU_PASSPHRASE 后重启。");
        });
        if submit {
            self.try_unlock(true);
            if self.unlock_error.is_empty() {
                self.unlock_prompt_open = false;
                self.unlock_prompt_focus = false;
            }
        } else if later {
            self.unlock_prompt_open = false;
            self.status_msg = "密钥尚未解锁：可在顶部「解锁密钥」或配置页解锁".to_string();
        }
    }

    fn status_tab(&mut self, ui: &mut egui::Ui) {
        let (config, stats, cache_len, pending, total_review, logs, uptime_sec) = {
            let d = self.state.data.lock().unwrap();
            let pending = d.review.items.values().filter(|x| x.manual_answer.is_none() && !x.resolved).count();
            (d.config.clone(), d.stats.clone(), d.cache.len(), pending, d.review.items.len(), d.logs.iter().cloned().collect::<Vec<_>>(), d.started_at.elapsed().as_secs())
        };
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(format!("模型: {}", config.api.model));
                let sstatus = self.state.secret_status();
                let key_state = if api_key_configured(&config) {
                    "已配置"
                } else if sstatus.exists && sstatus.passphrase && !sstatus.unlocked {
                    "已保存但未解锁（需要启动口令）"
                } else {
                    "未配置"
                };
                ui.label(format!("Key: {}", key_state));
                ui.label(format!("缓存: {}", if config.cache.enabled { format!("{} 条", cache_len) } else { "关闭".to_string() }));
                ui.label(format!("复核: {} 待处理 / {} 总计", pending, total_review));
            });
            ui.vertical(|ui| {
                ui.label(format!("查询: {}", stats.queries));
                ui.label(format!("成功: {}（API {} / 缓存 {} / 人工 {}）", stats.hits, stats.api_hits, stats.cached, stats.manual));
                ui.label(format!("失败: {}", stats.failures));
                ui.label(format!("Tokens: {} / {}", stats.tokens_in, stats.tokens_out));
                ui.label(format!("运行时长: {}", fmt_uptime(uptime_sec)));
                let avg = if stats.api_hits > 0 { stats.total_latency_ms / stats.api_hits } else { 0 };
                ui.label(format!("平均延迟: {} ms", avg));
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("清空缓存").clicked() {
                match core::clear_cache(&self.state) { Ok(_) => self.status_msg = "缓存已清空".to_string(), Err(e) => self.status_msg = format!("清空失败: {}", e) }
            }
            let log_path = self.data_dir.join(&config.log.file);
            if ui.button("打开日志目录").clicked() {
                if let Some(dir) = log_path.parent() { open_in_file_manager(dir); }
            }
            if ui.button("清空日志").clicked() {
                match self.state.clear_logs() {
                    Ok(_) => self.status_msg = "日志已清空（含轮转备份）".to_string(),
                    Err(e) => self.status_msg = e,
                }
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("最近日志");
            ui.small(format!("文件: {}（超过上限自动轮转）", self.data_dir.join(&config.log.file).display()));
        });
        egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
            for entry in &logs {
                let extra = if entry.extra.is_empty() { String::new() } else { format!(" {}", serde_json::to_string(&entry.extra).unwrap_or_default()) };
                ui.monospace(format!("[{}] {} {} {}", entry.ts, entry.level, entry.msg, extra));
            }
        });
    }

    fn replies_tab(&mut self, ui: &mut egui::Ui) {
        let (replies, enabled, max_replies) = {
            let d = self.state.data.lock().unwrap();
            (d.replies.iter().cloned().collect::<Vec<_>>(), d.config.log.record_replies, d.config.log.max_replies)
        };
        ui.horizontal(|ui| {
            ui.heading("最近 API 回复");
            if ui.button("清空回复").clicked() {
                self.state.clear_replies();
                self.status_msg = "最近回复已清空".to_string();
            }
        });
        ui.small(format!("仅保存在内存中（最多 {} 条），退出程序后清空；缓存命中不会产生新记录，请求失败请查看复核/日志。原始回复可能包含题目与答案，请勿公开分享。", max_replies));
        if !enabled {
            ui.colored_label(egui::Color32::from_rgb(224, 176, 80), "该功能当前已关闭：请在配置页「日志」区勾选「记录最近 API 回复（仅内存）」并保存。");
            return;
        }
        if replies.is_empty() {
            ui.label("暂无 API 回复。");
            return;
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            for r in replies.iter().rev() {
                ui.separator();
                ui.add(egui::Label::new(egui::RichText::new(format!(
                    "[{}] {} · {} · finish={} · thinking={} · reasoningTokens={} · {} ms · {} tokens · images={}",
                    r.ts, r.model, r.qtype, r.finish_reason, r.thinking, r.reasoning_tokens, r.latency_ms, r.total_tokens, r.images
                )).monospace()).wrap());
                ui.add(egui::Label::new(format!("题目：{}", r.title)).wrap());
                ui.add(egui::Label::new(egui::RichText::new(format!(
                    "解析答案：{}",
                    r.parsed_answer.as_deref().unwrap_or("（未解析/格式错误）")
                )).monospace()).wrap().selectable(true));
                ui.label("API content（完整）:");
                let content_text = if r.content.is_empty() { "（空）" } else { r.content.as_str() };
                ui.add(egui::Label::new(egui::RichText::new(content_text).monospace()).wrap().selectable(true));
                if !r.reasoning_content.is_empty() {
                    ui.label("reasoning_content（思考过程）:");
                    ui.add(egui::Label::new(egui::RichText::new(r.reasoning_content.as_str()).monospace()).wrap().selectable(true));
                }
            }
        });
    }

    fn review_tab(&mut self, ui: &mut egui::Ui) {
        let items = {
            let d = self.state.data.lock().unwrap();
            let mut v: Vec<_> = d.review.items.values().cloned().collect();
            v.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            v
        };
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.only_pending, "只看待处理");
            ui.label(format!("共 {} 条", items.len()));
        });
        ui.separator();
        egui::Panel::left("review_list").resizable(true).default_size(260.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                for it in &items {
                    if self.only_pending && (it.manual_answer.is_some() || it.resolved) { continue; }
                    let label = format!("{} [{}]", it.title.chars().take(28).collect::<String>(), it.qtype);
                    let selected = self.selected_review.as_deref() == Some(it.hash.as_str());
                    if ui.selectable_label(selected, label).clicked() {
                        self.selected_review = Some(it.hash.clone());
                        self.review_input = it.manual_answer.clone().unwrap_or_default();
                    }
                }
            });
        });
        egui::CentralPanel::default().show(ui, |ui| {
            let selected = self.selected_review.clone();
            if let Some(hash) = selected {
                if let Some(it) = items.iter().find(|x| x.hash == hash) {
                    ui.heading(it.title.chars().take(60).collect::<String>());
                    ui.label(format!("类型: {}  原因: {}", it.qtype, it.reason.clone().unwrap_or_default()));
                    if !it.options.is_empty() {
                        ui.label("选项（点击可填入输入框）:");
                        ui.horizontal_wrapped(|ui| {
                            for (i, opt) in it.options.iter().enumerate() {
                                let letter = (b'A' + i as u8) as char;
                                if ui.button(format!("{}. {}", letter, opt)).clicked() {
                                    self.review_input = opt.clone();
                                }
                            }
                        });
                    }
                    ui.label("人工答案（字母/选项文本；填空可填 JSON 数组）:");
                    ui.add(egui::TextEdit::multiline(&mut self.review_input).desired_rows(4).desired_width(f32::INFINITY));
                    ui.horizontal(|ui| {
                        if ui.button("保存人工答案").clicked() {
                            match core::manual_save(&self.state, &hash, &self.review_input) {
                                Ok(a) => { self.status_msg = format!("已保存: {}", a); }
                                Err(e) => { self.status_msg = format!("保存失败: {}", e); }
                            }
                        }
                        if ui.button("清除人工答案").clicked() {
                            match core::manual_clear(&self.state, &hash) {
                                Ok(_) => { self.status_msg = "已清除".to_string(); self.review_input.clear(); }
                                Err(e) => self.status_msg = format!("失败: {}", e),
                            }
                        }
                        if ui.button("删除记录").clicked() {
                            match core::review_delete(&self.state, &hash) {
                                Ok(_) => { self.selected_review = None; self.status_msg = "已删除".to_string(); }
                                Err(e) => self.status_msg = format!("失败: {}", e),
                            }
                        }
                    });
                }
            } else {
                ui.label("从左侧选择一条复核记录");
            }
        });
    }

    fn save_config_edit(&mut self) {
        if let Err(e) = validate_config(&self.config_edit) {
            self.status_msg = format!("配置未保存: {e}");
            return;
        }
        let (old_port, old_host) = {
            let d = self.state.data.lock().unwrap();
            (d.config.port, d.config.host.clone())
        };
        match self.state.save_config(&self.config_edit) {
            Ok(_) => {
                // config.json 不保存密钥；更新内存配置时必须保留已解锁的 key，避免保存配置后请求全部失败。
                let (api_key, vision_key) = {
                    let d = self.state.data.lock().unwrap();
                    (d.config.api.api_key.clone(), d.config.vision.api_key.clone())
                };
                let mut next = self.config_edit.clone();
                next.api.api_key = api_key;
                next.vision.api_key = vision_key;
                let record_replies = next.log.record_replies;
                let max_replies = next.log.max_replies.clamp(1, 500);
                {
                    let mut d = self.state.data.lock().unwrap();
                    d.config = next;
                    if !record_replies {
                        d.replies.clear();
                    } else {
                        while d.replies.len() > max_replies { d.replies.pop_front(); }
                    }
                }
                if !record_replies && self.tab == Tab::Replies { self.tab = Tab::Status; }
                let sem = Arc::new(tokio::sync::Semaphore::new(self.config_edit.concurrency.max(1)));
                *self.state.semaphore.lock().unwrap() = sem;
                if (old_port != self.config_edit.port || old_host != self.config_edit.host) && self.server.running {
                    self.stop_server();
                    self.start_server();
                }
                self.status_msg = "配置已保存".to_string();
            }
            Err(e) => self.status_msg = format!("保存失败: {e}"),
        }
    }

    fn config_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("配置");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("保存配置").clicked() { self.save_config_edit(); }
                });
            });
            ui.small("常规设置保存到 config.json；API Key / 启动口令单独加密保存到 secrets.bin。保存配置不会清除已解锁的密钥。");
            ui.add_space(4.0);
            ui.separator();

            ui.heading("服务与并发");
            egui::Grid::new("server_grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("监听地址"); ui.text_edit_singleline(&mut self.config_edit.host); ui.end_row();
                ui.label("端口"); ui.add(egui::DragValue::new(&mut self.config_edit.port).range(1024..=65535)); ui.end_row();
                ui.label("并发"); ui.add(egui::DragValue::new(&mut self.config_edit.concurrency).range(1..=32)); ui.end_row();
                ui.label("远程监听"); ui.checkbox(&mut self.config_edit.allow_remote_bind, "允许非回环地址监听（高风险）"); ui.end_row();
                ui.label("缓存"); ui.checkbox(&mut self.config_edit.cache.enabled, "启用缓存"); ui.end_row();
                ui.label("复核"); ui.checkbox(&mut self.config_edit.review.enabled, "启用复核记录"); ui.end_row();
            });
            ui.small("默认并发 3；过高可能触发 API 限流。默认只允许回环地址（127.0.0.1 / localhost / ::1）；非回环地址必须显式勾选「允许非回环地址监听」，仍会要求 /query 携带 API 令牌。");
            ui.small("本机 HTTP 接口没有浏览器 CORS 头，且 /query 需要 API 令牌；令牌保存在同目录 api-token 文件，不写入 config.json。");
            ui.add_space(6.0);
            ui.separator();

            ui.heading("文本模型（API）");
            egui::Grid::new("api_grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("baseURL"); ui.text_edit_singleline(&mut self.config_edit.api.base_url); ui.end_row();
                ui.label("model"); ui.text_edit_singleline(&mut self.config_edit.api.model); ui.end_row();
                ui.label("apiKeyEnv"); ui.text_edit_singleline(&mut self.config_edit.api.api_key_env); ui.end_row();
                ui.label("HTTPS"); ui.checkbox(&mut self.config_edit.allow_insecure_http, "允许非回环明文 HTTP（不推荐）"); ui.end_row();
                ui.label("timeoutMs"); ui.add(egui::DragValue::new(&mut self.config_edit.api.timeout_ms).range(1000..=60000)); ui.end_row();
                ui.label("maxTokens"); ui.add(egui::DragValue::new(&mut self.config_edit.api.max_tokens).range(64..=32768)); ui.end_row();
                ui.label("temperature"); ui.add(egui::DragValue::new(&mut self.config_edit.api.temperature).range(0.0..=1.0).speed(0.05)); ui.end_row();
                ui.label("思考模式");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.config_edit.api.thinking_mode, "auto".to_string(), "自动");
                    ui.selectable_value(&mut self.config_edit.api.thinking_mode, "enabled".to_string(), "开启");
                    ui.selectable_value(&mut self.config_edit.api.thinking_mode, "disabled".to_string(), "关闭");
                });
                ui.end_row();
                ui.label("思考强度");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.config_edit.api.reasoning_effort, "low".to_string(), "low");
                    ui.selectable_value(&mut self.config_edit.api.reasoning_effort, "high".to_string(), "high");
                    ui.selectable_value(&mut self.config_edit.api.reasoning_effort, "max".to_string(), "max");
                });
                ui.end_row();
            });
            let env_set = !self.config_edit.api.api_key_env.is_empty() && std::env::var(&self.config_edit.api.api_key_env).map(|v| !v.trim().is_empty()).unwrap_or(false);
            if env_set { ui.colored_label(egui::Color32::from_rgb(224, 176, 80), "环境变量已设置，会优先于本机密钥"); }
            if is_deepseek_endpoint(&self.config_edit.api.base_url)
                && matches!(self.config_edit.api.model.trim().to_lowercase().as_str(), "deepseek-chat" | "deepseek-reasoner")
            {
                ui.colored_label(egui::Color32::from_rgb(224, 108, 108), "当前模型 ID 已被 DeepSeek 官方停用，请改为 deepseek-flash 或 deepseek-v4-pro。");
            }
            ui.small("DeepSeek 官方当前模型：deepseek-flash（默认，支持思考与视觉）/ deepseek-v4-pro（更强，仅文本）。");
            ui.small("思考模式「自动」只对 DeepSeek 官方地址发送 thinking / reasoning_effort；使用第三方兼容地址时可手动开启。high 更准但更慢，思考模式下 temperature 不生效。");
            ui.small("baseURL 非本机地址时强制 HTTPS；apiKeyEnv 只接受 DEEPSEEK_* 或 TIKU_* 变量名，避免把其他环境变量当作密钥发送。");
            ui.small("API Key 不写入 config.json；在下方「密钥（本机加密）」区保存。");
            ui.add_space(6.0);
            ui.separator();

            ui.heading("本机 API 令牌");
            ui.horizontal(|ui| {
                ui.label("状态: 已启用（随机 32 字节，TPM/DPAPI 加密保存在 api-token.bin）");
                if ui.button("重新生成 API 令牌").on_hover_text("重新生成后旧 OCS 配置会立即失效，需要重新点击「复制 OCS 配置」").clicked() {
                    match self.state.regenerate_api_token() {
                        Ok(_) => self.status_msg = "API 令牌已重新生成；请重新复制 OCS 配置".to_string(),
                        Err(e) => self.status_msg = format!("重新生成失败: {e}"),
                    }
                }
            });
            ui.small(format!("令牌文件: {}", crate::core::api_token_path(&self.config_path).display()));
            ui.small("令牌文件换机或换 Windows 用户后无法解密，会自动重新生成，需要重新复制 OCS 配置；旧明文 api-token 会在首次启动时自动加密迁移并删除。");
            ui.small("OCS 配置由顶部「复制 OCS 配置」生成并自动包含令牌；请勿把含令牌的配置发给他人。");
            ui.add_space(6.0);
            ui.separator();

            ui.heading("密钥（本机加密）");
            let sstatus = self.state.secret_status();
            let scheme_label = match sstatus.scheme.as_str() {
                "tpm-rsa-oaep-sha256" => "TPM 硬件加密",
                "dpapi-user" => "DPAPI 降级（本机用户）",
                "" => "-",
                other => other,
            };
            let key_state = if !sstatus.exists { "未配置" } else if sstatus.unlocked { "已配置并解锁" } else { "已配置但未解锁" };
            ui.label(format!("状态: {} | 方案: {} | 启动口令: {}", key_state, scheme_label, if sstatus.passphrase { "已启用" } else { "未启用" }));
            if let Some(err) = &sstatus.error {
                let color = if sstatus.exists && sstatus.passphrase && !sstatus.unlocked { egui::Color32::from_rgb(224, 176, 80) } else { egui::Color32::from_rgb(224, 108, 108) };
                ui.colored_label(color, format!("提示: {err}"));
            }
            if sstatus.exists && sstatus.passphrase && !sstatus.unlocked {
                ui.horizontal(|ui| {
                    ui.label("启动口令");
                    ui.add(egui::TextEdit::singleline(&mut self.unlock_input).password(true).hint_text("输入后解锁"));
                    if ui.button("解锁").clicked() { self.try_unlock(true); }
                });
                if !self.unlock_error.is_empty() {
                    ui.colored_label(egui::Color32::from_rgb(224, 108, 108), &self.unlock_error);
                }
            }
            if let Some(err) = &sstatus.tpm_error {
                ui.colored_label(egui::Color32::from_rgb(224, 176, 80), format!("TPM 未使用（已降级 DPAPI）: {err}"));
                if err.contains("80090030") {
                    ui.small("0x80090030 = NTE_DEVICE_NOT_READY：Windows 的 TPM 加密提供程序当前未就绪。请直接从资源管理器双击 exe 运行，并用管理员 PowerShell 检查 Get-Tpm / RestartPending。");
                } else if err.contains("80090010") {
                    ui.small("0x80090010 = NTE_PERM：TPM 密钥尚未初始化。点下方「初始化 TPM（管理员）」授权一次；成功后重新保存密钥。");
                }
            }
            ui.label("保存新的密钥（输入框留空表示沿用已解锁的密钥）：");
            egui::Grid::new("key_grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("API Key"); ui.add(egui::TextEdit::singleline(&mut self.key_input).password(true).hint_text("留空表示不修改")); ui.end_row();
                ui.label("Vision Key"); ui.add(egui::TextEdit::singleline(&mut self.vision_key_input).password(true).hint_text("可选，留空表示不修改")); ui.end_row();
                ui.label("启动口令"); ui.checkbox(&mut self.use_passphrase, "启用"); ui.end_row();
                ui.label("设置口令"); ui.add_enabled(self.use_passphrase, egui::TextEdit::singleline(&mut self.passphrase_input).password(true).hint_text("启用后每次启动需输入")); ui.end_row();
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button("保存密钥（本机加密）").clicked() {
                    let sstatus2 = self.state.secret_status();
                    let (mem_api, mem_vis) = if sstatus2.exists && sstatus2.unlocked {
                        let d = self.state.data.lock().unwrap();
                        (d.config.api.api_key.clone(), d.config.vision.api_key.clone())
                    } else { (String::new(), String::new()) };
                    if self.key_input.trim().is_empty() && mem_api.trim().is_empty() {
                        self.status_msg = "请先输入 API Key（或先解锁已有密钥）".to_string();
                    } else if self.use_passphrase && self.passphrase_input.is_empty() {
                        self.status_msg = "已勾选启用启动口令，请输入口令".to_string();
                    } else {
                        let api = if !self.key_input.is_empty() { self.key_input.clone() } else { mem_api };
                        let vis = if !self.vision_key_input.is_empty() { self.vision_key_input.clone() } else { mem_vis };
                        let pass = if self.use_passphrase { Some(self.passphrase_input.as_str()) } else { None };
                        match self.state.save_secrets(&api, &vis, pass) {
                            Ok(outcome) => {
                                self.status_msg = match &outcome.tpm_error {
                                    Some(err) if err.contains("0x80090010") => format!("密钥已保存（{}）；TPM 密钥尚未初始化，已降级 DPAPI。请点「初始化 TPM（管理员）」后重新保存。", outcome.scheme),
                                    Some(err) => format!("密钥已保存（{}）；TPM 不可用，已降级 DPAPI: {err}", outcome.scheme),
                                    None => format!("密钥已加密保存（{}）", outcome.scheme),
                                };
                                self.use_passphrase = self.state.secret_status().passphrase;
                                self.key_input.clear(); self.vision_key_input.clear(); self.passphrase_input.clear();
                                self.unlock_error.clear();
                            }
                            Err(e) => self.status_msg = format!("保存密钥失败: {e}"),
                        }
                    }
                }
                if ui.button("重置密钥").clicked() {
                    match self.state.reset_secrets() {
                        Ok(_) => {
                            self.use_passphrase = false;
                            self.passphrase_input.clear();
                            self.key_input.clear();
                            self.vision_key_input.clear();
                            self.unlock_input.clear();
                            self.unlock_error.clear();
                            self.status_msg = "已重置本机密钥".to_string();
                        }
                        Err(e) => self.status_msg = format!("重置失败: {e}"),
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button("测试 TPM").clicked() {
                    match crate::secrets::tpm_selftest() {
                        Ok(_) => self.status_msg = "TPM 自检成功：当前可用的 TPM 硬件加密".to_string(),
                        Err(e) if e.contains("0x80090010") => self.status_msg = format!("TPM 密钥尚未初始化（{}）；请点「初始化 TPM（管理员）」", e),
                        Err(e) => self.status_msg = format!("TPM 自检失败: {e}"),
                    }
                }
                if ui.button("初始化 TPM（管理员）").on_hover_text("首次创建 TPM 密钥需要管理员权限一次；之后普通启动即可使用").clicked() {
                    match crate::secrets::tpm_selftest() {
                        Ok(_) => self.status_msg = "TPM 已可用，无需初始化".to_string(),
                        Err(e) if !e.contains("0x80090010") => self.status_msg = format!("当前不是权限不足，无需管理员初始化: {e}"),
                        Err(_) => match run_tpm_init_elevated() {
                            Ok(()) => match crate::secrets::tpm_selftest() {
                                Ok(_) => self.status_msg = "TPM 密钥初始化成功，当前可用；请再点一次「保存密钥（本机加密）」把密钥切换到 TPM".to_string(),
                                Err(e2) => self.status_msg = format!("管理员初始化成功，但普通权限仍无法使用 TPM: {e2}"),
                            },
                            Err(e) => self.status_msg = format!("TPM 初始化失败: {e}"),
                        },
                    }
                }
            });
            ui.add_space(6.0);
            ui.separator();

            ui.heading("视觉模型（Vision，可选）");
            egui::Grid::new("vision_grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("baseURL"); ui.text_edit_singleline(&mut self.config_edit.vision.base_url); ui.end_row();
                ui.label("model"); ui.text_edit_singleline(&mut self.config_edit.vision.model); ui.end_row();
                ui.label("apiKeyEnv"); ui.text_edit_singleline(&mut self.config_edit.vision.api_key_env); ui.end_row();
                ui.label("timeoutMs"); ui.add(egui::DragValue::new(&mut self.config_edit.vision.timeout_ms).range(1000..=60000)); ui.end_row();
                ui.label("maxTokens"); ui.add(egui::DragValue::new(&mut self.config_edit.vision.max_tokens).range(64..=32768)); ui.end_row();
                ui.label("temperature"); ui.add(egui::DragValue::new(&mut self.config_edit.vision.temperature).range(0.0..=1.0).speed(0.05)); ui.end_row();
                ui.label("思考模式");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.config_edit.vision.thinking_mode, "auto".to_string(), "自动");
                    ui.selectable_value(&mut self.config_edit.vision.thinking_mode, "enabled".to_string(), "开启");
                    ui.selectable_value(&mut self.config_edit.vision.thinking_mode, "disabled".to_string(), "关闭");
                });
                ui.end_row();
                ui.label("思考强度");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.config_edit.vision.reasoning_effort, "low".to_string(), "low");
                    ui.selectable_value(&mut self.config_edit.vision.reasoning_effort, "high".to_string(), "high");
                    ui.selectable_value(&mut self.config_edit.vision.reasoning_effort, "max".to_string(), "max");
                });
                ui.end_row();
            });
            ui.small("图片题在配置了 Vision 的 model 或 baseURL 时优先使用视觉模型；留空则用文本模型（deepseek-flash 支持图片）。Vision Key 留空时回退到文本模型密钥。");
            ui.add_space(6.0);
            ui.separator();

            ui.heading("日志");
            egui::Grid::new("log_grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("文件名"); ui.text_edit_singleline(&mut self.config_edit.log.file); ui.end_row();
                ui.label("题干预览字符"); ui.add(egui::DragValue::new(&mut self.config_edit.log.preview_chars).range(20..=2000)); ui.end_row();
                ui.label("界面保留行数"); ui.add(egui::DragValue::new(&mut self.config_edit.log.max_lines).range(50..=5000)); ui.end_row();
                ui.label("单文件上限");
                let mut mb = (self.config_edit.log.max_bytes / (1024 * 1024)).max(1);
                if ui.add(egui::DragValue::new(&mut mb).range(1..=100).suffix(" MB")).changed() {
                    self.config_edit.log.max_bytes = mb * 1024 * 1024;
                }
                ui.end_row();
                ui.label("轮转保留份数"); ui.add(egui::DragValue::new(&mut self.config_edit.log.keep_files).range(1..=10)); ui.end_row();
                ui.label("最近 API 回复"); ui.checkbox(&mut self.config_edit.log.record_replies, "记录（仅内存）"); ui.end_row();
                ui.label("保留回复条数"); ui.add_enabled(self.config_edit.log.record_replies, egui::DragValue::new(&mut self.config_edit.log.max_replies).range(1..=500)); ui.end_row();
            });
            ui.small("日志超过单文件上限后自动轮转为 bridge.log.1、.2…，只保留指定份数；界面保留行数只影响启动加载与显示，不会删除旧日志。");
            ui.small("题干预览字符只控制日志里的题干预览；答案/raw/错误仍使用各自固定上限。启用「记录最近 API 回复」后顶部出现「最近回复」页，内容仅保存在内存，退出即清空。");
            ui.label(format!("当前日志文件: {}", self.data_dir.join(&self.config_edit.log.file).display()));
            ui.add_space(6.0);
            ui.separator();

            ui.heading("数据与文件");
            ui.label(format!("配置文件: {}", self.config_path.display()));
            ui.label(format!("数据目录: {}", self.data_dir.display()));
            ui.small("API Key 与启动口令不写入 config.json。修改数据目录相关配置后请重启程序生效。");
            ui.small("data/ 下的缓存、复核、日志包含题目与答案明文，属于本机敏感数据；请勿公开分享或同步到公共位置，可在状态页清空。");
            ui.add_space(4.0);
            if ui.button("保存配置").clicked() { self.save_config_edit(); }
        });
    }
}

impl TikuApp {
    pub fn draw(&mut self, ui: &mut egui::Ui) {
        if let Some(join) = &self.server.join {
            if join.is_finished() { self.server.running = false; self.server.join = None; }
        }
        egui::Panel::top("top_panel").show(ui, |ui| { self.top_bar(ui); });
        egui::Panel::bottom("bottom_panel").show(ui, |ui| { ui.label(&self.status_msg); });
        egui::CentralPanel::default().show(ui, |ui| {
            let show_replies = self.state.data.lock().unwrap().config.log.record_replies;
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Status, "状态");
                ui.selectable_value(&mut self.tab, Tab::Review, "复核");
                if show_replies { ui.selectable_value(&mut self.tab, Tab::Replies, "最近回复"); }
                ui.selectable_value(&mut self.tab, Tab::Config, "配置");
            });
            ui.separator();
            match self.tab {
                Tab::Status => self.status_tab(ui),
                Tab::Review => self.review_tab(ui),
                Tab::Replies => self.replies_tab(ui),
                Tab::Config => self.config_tab(ui),
            }
        });
        if self.unlock_prompt_open {
            let ctx = ui.ctx().clone();
            self.unlock_modal(&ctx);
        }
        ui.ctx().request_repaint_after(Duration::from_millis(1000));
    }
}

impl eframe::App for TikuApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{ApiReply, ReviewItem};

    #[test]
    fn render_all_tabs() {
        let cfg = Config::default();
        let tmp = std::env::temp_dir().join(format!("tiku-gui-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let state = Arc::new(AppState::new(cfg.clone(), tmp.join("config.json"), tmp.clone()));
        {
            let mut d = state.data.lock().unwrap();
            d.review.items.insert("h1".into(), ReviewItem {
                hash: "h1".into(),
                title: "测试问答题".into(),
                options: vec!["甲".into(), "乙".into()],
                qtype: "single".into(),
                images_count: 0,
                reason: Some("unparsed-answer".into()),
                resolved: false,
                manual_answer: None,
                auto_answer: None,
                created_at: String::new(),
                updated_at: "2026".into(),
            });
            d.replies.push_back(ApiReply {
                ts: "2026-12-24T00:00:00+08:00".into(),
                title: "测试题".into(),
                qtype: "single".into(),
                model: "deepseek-flash".into(),
                finish_reason: "stop".into(),
                thinking: true,
                reasoning_tokens: 2,
                latency_ms: 10,
                total_tokens: 20,
                images: 0,
                parsed_answer: Some("甲".into()),
                content: "{\"a\":\"A\"}".into(),
                reasoning_content: "内部思考".into(),
            });
        }
        let runtime = Arc::new(Runtime::new().unwrap());
        let mut app = TikuApp {
            runtime,
            state,
            config_path: tmp.join("config.json"),
            data_dir: tmp.clone(),
            tab: Tab::Status,
            config_edit: cfg,
            status_msg: String::new(),
            server: ServerHandle { running: false, port: 8321, shutdown: None, join: None, error: None },
            selected_review: None,
            review_input: String::new(),
            only_pending: true,
            key_input: String::new(),
            vision_key_input: String::new(),
            passphrase_input: String::new(),
            use_passphrase: false,
            unlock_input: String::new(),
            unlock_prompt_open: false,
            unlock_prompt_focus: false,
            unlock_error: String::new(),
        };
        for tab in [Tab::Status, Tab::Review, Tab::Replies, Tab::Config] {
            app.tab = tab;
            let ctx = egui::Context::default();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| { app.draw(ui); });
            out.drop_without_applying_deltas();
        }
        app.tab = Tab::Review;
        app.selected_review = Some("h1".into());
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| { app.draw(ui); });
        out.drop_without_applying_deltas();
        app.unlock_prompt_open = true;
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| { app.draw(ui); });
        out.drop_without_applying_deltas();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn save_config_preserves_unlocked_keys() {
        let cfg = Config::default();
        let tmp = std::env::temp_dir().join(format!("tiku-gui-save-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::create_dir_all(&tmp);
        let state = Arc::new(AppState::new(cfg.clone(), tmp.join("config.json"), tmp.clone()));
        {
            let mut d = state.data.lock().unwrap();
            d.config.api.api_key = "test-api-key".into();
            d.config.vision.api_key = "test-vision-key".into();
        }
        let runtime = Arc::new(Runtime::new().unwrap());
        let mut app = TikuApp {
            runtime,
            state: state.clone(),
            config_path: tmp.join("config.json"),
            data_dir: tmp.clone(),
            tab: Tab::Config,
            config_edit: cfg,
            status_msg: String::new(),
            server: ServerHandle { running: false, port: 8321, shutdown: None, join: None, error: None },
            selected_review: None,
            review_input: String::new(),
            only_pending: true,
            key_input: String::new(),
            vision_key_input: String::new(),
            passphrase_input: String::new(),
            use_passphrase: false,
            unlock_input: String::new(),
            unlock_prompt_open: false,
            unlock_prompt_focus: false,
            unlock_error: String::new(),
        };
        app.config_edit.concurrency = 5;
        app.save_config_edit();
        let d = state.data.lock().unwrap();
        assert_eq!(d.config.api.api_key, "test-api-key");
        assert_eq!(d.config.vision.api_key, "test-vision-key");
        assert_eq!(d.config.concurrency, 5);
        drop(d);
        let raw = std::fs::read_to_string(tmp.join("config.json")).unwrap();
        assert!(!raw.contains("test-api-key"));
        assert!(!raw.contains("test-vision-key"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
