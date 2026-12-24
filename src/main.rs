// Release 版本使用 Windows GUI 子系统：双击 exe 不弹命令行窗口。
// Debug 构建保留控制台，便于 `cargo run` 看日志；`--headless` 在 release 下不再有控制台，请查看 data/bridge.log。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod answer;
mod config;
mod core;
mod gui;
mod secrets;
mod server;

use std::path::PathBuf;
use std::sync::Arc;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // 以管理员身份运行的静默辅助模式：只创建/打开 TPM 密钥，不启动 GUI/HTTP。
    if args.iter().any(|a| a == "--tpm-init") {
        let result = match secrets::tpm_init_key() {
            Ok(()) => "OK".to_string(),
            Err(e) => format!("ERR:{e}"),
        };
        if let Some(pos) = args.iter().position(|a| a == "--tpm-init-result") {
            if let Some(path) = args.get(pos + 1) {
                // 只允许在系统临时目录内新建结果文件；已存在（可能被预置为链接/重解析点）则拒绝写入。
                let path = PathBuf::from(path);
                let in_temp = match (path.parent(), std::env::temp_dir().canonicalize()) {
                    (Some(parent), Ok(temp)) => parent.canonicalize().map(|p| p == temp).unwrap_or(false),
                    _ => false,
                };
                if in_temp {
                    use std::io::Write;
                    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                        let _ = f.write_all(result.as_bytes());
                    }
                }
            }
        }
        std::process::exit(if result == "OK" { 0 } else { 1 });
    }
    let headless = args.iter().any(|a| a == "--headless");
    let mut root = config::root_dir();
    let config_path = if let Some(pos) = args.iter().position(|a| a == "--config") {
        if let Some(p) = args.get(pos + 1) {
            let p = PathBuf::from(p);
            if let Some(parent) = p.parent() {
                if !parent.as_os_str().is_empty() { root = parent.to_path_buf(); }
            }
            p
        } else {
            config::config_path(&root)
        }
    } else {
        config::config_path(&root)
    };
    let cfg = config::load_config(&config_path);
    let data_dir = config::data_dir(&root, &cfg);
    let state = Arc::new(core::AppState::new(cfg.clone(), config_path.clone(), data_dir.clone()));
    let unlock_start = std::time::Instant::now();
    state.auto_unlock();
    state.log_event("info", "auto-unlock", serde_json::json!({"ms": unlock_start.elapsed().as_millis() as u64}));
    if headless {
        let locked = {
            let st = state.secret_status();
            st.exists && st.passphrase && !st.unlocked
        };
        if locked {
            state.log_event("error", "secrets-locked-headless", serde_json::json!({"reason": "passphrase-required"}));
            eprintln!("密钥已锁定：无界面模式请设置 TIKU_PASSPHRASE，或在 GUI 解锁后再用 headless。");
            std::process::exit(1);
        }
        if !config::is_loopback_host(&cfg.host) && !cfg.allow_remote_bind {
            state.log_event("error", "bind-rejected", serde_json::json!({"host": cfg.host}));
            eprintln!("拒绝监听非回环地址 {}：如确需对外监听，请在配置中设置 allowRemoteBind=true。", cfg.host);
            std::process::exit(1);
        }
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        rt.block_on(async {
            let host = if cfg.host.trim().is_empty() { "127.0.0.1".to_string() } else { cfg.host.clone() };
            let addr = format!("{}:{}", host, cfg.port);
            let listener = match tokio::net::TcpListener::bind(&addr).await {
                Ok(l) => l,
                Err(e) => {
                    state.log_event("error", "bind-failed", serde_json::json!({"addr": addr, "error": e.to_string()}));
                    eprintln!("bind {} failed: {}", addr, e);
                    std::process::exit(1);
                }
            };
            println!("Tiku-Bridge Rust headless on http://{}", addr);
            state.log_event("info", "server-start", serde_json::json!({"port": cfg.port, "headless": true}));
            let app = server::router(state.clone());
            if let Err(e) = axum::serve(listener, app).await {
                state.log_event("error", "server-error", serde_json::json!({"error": e.to_string()}));
                eprintln!("server error: {}", e);
            }
        });
        return;
    }
    let runtime = Arc::new(tokio::runtime::Runtime::new().expect("runtime"));
    // 可选用 `TIKU_RENDERER=glow` 切换到 OpenGL 后端；默认 wgpu。
    let renderer = match std::env::var("TIKU_RENDERER").ok().as_deref() {
        Some("glow") => eframe::Renderer::Glow,
        _ => eframe::Renderer::Wgpu,
    };
    let renderer_label = if renderer == eframe::Renderer::Glow { "glow" } else { "wgpu-dx12" };
    state.log_event("info", "gui-start", serde_json::json!({"renderer": renderer_label}));
    let mut wgpu_options = eframe::WgpuConfiguration::default();
    wgpu_options.surface = eframe::SurfaceConfig::LOW_LATENCY;
    #[cfg(windows)]
    if std::env::var_os("WGPU_BACKEND").is_none() {
        // AMD 的 Vulkan 驱动在某些版本上会在首次加载和窗口拉伸时卡死数秒；
        // 默认强制走 DX12（Egui 上游也推荐 Windows 上用此规避方式）。
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
            setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
        }
    }
    let options = eframe::NativeOptions {
        renderer,
        wgpu_options,
        // 已内置 SimHei 字体；关闭系统字体扫描，减少启动时的后台磁盘/CPU 占用。
        system_font_fallback: false,
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 760.0]),
        ..Default::default()
    };
    let state2 = state.clone();
    let cfg2 = cfg.clone();
    let config_path2 = config_path.clone();
    let data_dir2 = data_dir.clone();
    if let Err(e) = eframe::run_native("Tiku-Bridge", options, Box::new(move |cc| {
        Ok(Box::new(gui::TikuApp::new(cc, runtime.clone(), state2.clone(), config_path2.clone(), data_dir2.clone(), cfg2.clone())))
    })) {
        state.log_event("error", "gui-error", serde_json::json!({"error": e.to_string()}));
        eprintln!("GUI error: {}", e);
    }
}
