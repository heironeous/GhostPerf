mod agent_link;
mod app;
mod chart_data;
mod data;
mod export;
mod format;
pub mod icon;
mod live;
mod process_agg;
mod startup;
mod summary;
mod temps;
mod theme;
mod views;

pub fn run(args: impl IntoIterator<Item = String>) {
    let log_file = logging::init(&agent_config::log_dir(), "ui");
    log::info!(
        "starting (pid {}, log {})",
        std::process::id(),
        log_file.map_or_else(|| "unavailable".into(), |p| p.display().to_string())
    );

    let config = agent_config::AgentConfig::load_or_default(
        agent_config::AgentConfig::default_config_path(),
    )
    .unwrap_or_default();
    let db_path = config.resolved_db_path();
    let startup = startup::parse_args(args);
    log::info!("opening on {startup:?}");

    // Hold `ui.lock` and publish `ui.pid` so the tray (and duplicate Start Menu
    // launches) can tell whether a UI window is already open and focus it.
    // Explicit `--session <id>` launches still open even if another UI is up.
    let lock_path = agent_config::lock_file_path("ui");
    let pid_path = agent_config::pid_file_path("ui");
    let _instance_lock = match agent_config::acquire_instance_lock(&lock_path) {
        Ok(Some(lock)) => {
            if let Err(e) = agent_config::write_pid_file(&pid_path, std::process::id()) {
                log::warn!("failed to write {}: {e}", pid_path.display());
            }
            Some(lock)
        }
        Ok(None) => {
            if !matches!(startup, startup::Startup::Session(_)) {
                log::info!("another UI instance is already running; bringing it forward");
                if let Some(pid) = agent_config::read_pid_file(&pid_path) {
                    bring_to_front(pid);
                }
                return;
            }
            None
        }
        Err(e) => {
            log::warn!(
                "failed to open UI instance lock {}: {e}",
                lock_path.display()
            );
            None
        }
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1150.0, 820.0])
            .with_icon(icon::viewport_icon()),
        wgpu_options: wgpu_options(),
        ..Default::default()
    };

    let res = eframe::run_native(
        "GhostPerf",
        options,
        Box::new(move |cc| {
            icon::apply(cc);
            theme::apply(&cc.egui_ctx);
            let link = agent_link::AgentLink::start(cc.egui_ctx.clone());
            Ok(Box::new(app::GhostPerfApp::new(link, db_path, startup)))
        }),
    );
    if _instance_lock.is_some() {
        let _ = agent_config::remove_pid_file(&pid_path);
    }
    if let Err(e) = res {
        log::error!("fatal: {e}");
        std::process::exit(1);
    }
}

/// Brings an existing UI window to the front when a duplicate Start Menu or
/// desktop launch occurs on Windows.
#[cfg(target_os = "windows")]
fn bring_to_front(pid: u32) -> bool {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        SetForegroundWindow, ShowWindow, GW_OWNER, SW_RESTORE,
    };

    struct Search {
        pid: u32,
        found: Option<HWND>,
    }

    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut win_pid = 0u32;
        let is_main = unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
            win_pid == search.pid
                && IsWindowVisible(hwnd).as_bool()
                && GetWindow(hwnd, GW_OWNER).is_err()
        };
        if is_main {
            search.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut search = Search { pid, found: None };
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize)) };
    let Some(hwnd) = search.found else {
        return false;
    };
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

#[cfg(not(target_os = "windows"))]
fn bring_to_front(_pid: u32) -> bool {
    false
}

/// DX12 (GL as a fallback) on Windows instead of wgpu's default, which
/// tries Vulkan first. Some Intel iGPU Vulkan drivers (`igvk64.dll`
/// 30.0.101.1122, Intel UHD Graphics device 0x9B41) segfault while the surface is being
/// created. That native crash kills the process before any Rust panic hook can log it, so
/// the window just never appears. DX12 is the native API and is present on
/// every supported Windows. `WGPU_BACKEND` still overrides this, e.g. to
/// compare against Vulkan. The overlay does the same (`crates/overlay/src/lib.rs`).
fn wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};
    use eframe::wgpu;

    let mut config = WgpuConfiguration::default();
    if cfg!(windows) && wgpu::Backends::from_env().is_none() {
        if let WgpuSetup::CreateNew(create_new) = &mut config.wgpu_setup {
            create_new.instance_descriptor.backends = wgpu::Backends::DX12 | wgpu::Backends::GL;
        }
    }
    config
}
