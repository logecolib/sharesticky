mod commands;
mod platform;
mod storage;
mod sync;

use tauri::{
    menu::{MenuBuilder, MenuItemBuilder},
    tray::TrayIconBuilder,
    Emitter, Manager,
};

pub fn run() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();

    tauri::Builder::default()
        .setup(|app| {
            // Open the encrypted database before anything else touches storage.
            // Rust now owns SQLite (SQLCipher); the key lives in the OS keychain
            // for silent unlock. A missing key on first run is generated; an
            // existing plaintext db from the old tauri-plugin-sql era is imported.
            // A dev-only second instance (SHARESTICKY_INSTANCE=<name>) gets its
            // own data dir and keychain entries, so two peers can run on one
            // machine to test sharing. Unset in production - behaviour unchanged.
            let instance = std::env::var("SHARESTICKY_INSTANCE").ok();
            let suffix = |base: &str| match &instance {
                Some(s) => format!("{base}-{s}"),
                None => base.to_string(),
            };

            {
                use storage::vault::{ensure_data_key, KeychainStore, KeyStore};

                let base_dir = app.path().app_data_dir()?;
                let data_dir = match &instance {
                    Some(s) => base_dir.with_file_name(format!(
                        "{}-{s}",
                        base_dir.file_name().unwrap_or_default().to_string_lossy()
                    )),
                    None => base_dir,
                };
                std::fs::create_dir_all(&data_dir)?;
                let db_path = data_dir.join("sharesticky.db");

                let keystore = KeychainStore::new("com.sharesticky.app", &suffix("db-key"));
                let key_existed = keystore
                    .get()
                    .map_err(|e| format!("keychain read failed: {e}"))?
                    .is_some();
                let key = ensure_data_key(&keystore)
                    .map_err(|e| format!("could not obtain db key: {e}"))?;
                let conn = storage::migrate::run(&db_path, &key, key_existed)
                    .map_err(|e| format!("database open/migrate failed: {e}"))?;
                app.manage(storage::repo::SqliteRepo::new(conn));
                log::info!("Encrypted database ready at {}", db_path.display());
            }

            // Sharing transport: spawn the net-sidecar under our own identity and
            // route its inbound frames to the webview. iroh runs out-of-process
            // (see memory: project_iroh_sidecar); if it cannot start, sharing
            // degrades to a no-op and the rest of the app is unaffected.
            {
                use commands::sharing::NoopTransport;
                use platform::iroh_sidecar::IrohSidecarTransport;
                use platform::transport::{InboundSink, Transport};
                use std::sync::{Arc, Mutex, OnceLock};
                use storage::repo::SqliteRepo;
                use storage::vault::{ensure_data_key, KeychainStore};
                use sync::hub::SyncHub;
                use sync::routing::{Membership, Router};

                let id_store = KeychainStore::new("com.sharesticky.app", &suffix("iroh-identity"));
                let seed = ensure_data_key(&id_store)
                    .map_err(|e| format!("could not obtain identity key: {e}"))?;

                // Shared with the inbound sink, which admits a peer that presents
                // a note shared here, so our replies for that note reach it.
                let membership = Arc::new(Mutex::new(Membership::default()));

                // Network events go to the sync hub. The hub needs the router,
                // which needs the transport, which needs this sink - so the
                // sink finds the hub through a cell filled in below.
                let hub_cell: Arc<OnceLock<Arc<SyncHub>>> = Arc::new(OnceLock::new());
                let app_handle = app.handle().clone();
                let sink_hub = hub_cell.clone();
                let sink: InboundSink = Arc::new(move |event| {
                    if let Some(hub) = sink_hub.get() {
                        hub.on_net(&*app_handle.state::<SqliteRepo>(), event);
                    }
                });

                let transport: Arc<dyn Transport> =
                    match IrohSidecarTransport::spawn(&sidecar_path(), &seed, sink) {
                        Ok(t) => {
                            log::info!("Sharing ready; endpoint id {}", t.endpoint_id());
                            Arc::new(t)
                        }
                        Err(e) => {
                            log::warn!("Sharing disabled: {e}");
                            Arc::new(NoopTransport)
                        }
                    };
                let router = Arc::new(Router::new(transport, membership));
                let hub = Arc::new(SyncHub::new(
                    router.clone(),
                    Arc::new(commands::sharing::TauriWindows(app.handle().clone())),
                ));
                let _ = hub_cell.set(hub.clone());
                // Everyone each note was shared with, from before the restart.
                hub.restore(&*app.state::<SqliteRepo>());

                // Keep sessions with everyone we share a note with: redial
                // those we lost or never reached, with backoff (sync::redial).
                let ticker_hub = hub.clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    ticker_hub.redial(std::time::Instant::now());
                });
                app.manage(router);
                app.manage(hub);
            }

            // Build tray menu
            let new_sticky = MenuItemBuilder::with_id("new_sticky", "New Sticky").build(app)?;
            let show_manager =
                MenuItemBuilder::with_id("show_manager", "Show Manager").build(app)?;
            let quit = MenuItemBuilder::with_id("quit", "Quit").build(app)?;

            let menu = MenuBuilder::new(app)
                .item(&new_sticky)
                .item(&show_manager)
                .separator()
                .item(&quit)
                .build()?;

            // Build tray icon
            let _tray = TrayIconBuilder::new()
                .tooltip("ShareSticky")
                .icon(app.default_window_icon().cloned().unwrap())
                .menu(&menu)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "new_sticky" => {
                        // Emit event to frontend to create a new sticky via SQL plugin
                        let _ = app.emit("tray-new-sticky", ());
                    }
                    "show_manager" => {
                        if let Some(window) = app.get_webview_window("manager") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                    "quit" => {
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let tauri::tray::TrayIconEvent::Click {
                        button: tauri::tray::MouseButton::Left,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(window) = app.get_webview_window("manager") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                })
                .build(app)?;

            // Show manager window on startup
            if let Some(window) = app.get_webview_window("manager") {
                let _ = window.show();
            }

            // Phase 2: Initialize virtual desktop service (monitor disabled for testing)
            #[cfg(target_os = "windows")]
            {
                setup_desktop_monitor(app)?;
                // NOTE: monitor thread is started inside setup_desktop_monitor
                // but won't do anything harmful with plain windows
            }

            Ok(())
        })
        .on_menu_event(|app, event| {
            let id = event.id().0.to_string();
            // The id format is owned by commands::desktop_menu, which also
            // produces it - so the two halves cannot drift apart untested.
            {
                if let Some((sticky_id, desktop_id)) = commands::desktop_menu::parse_move_id(&id) {
                    log::info!("Move menu action: sticky={sticky_id} desktop={desktop_id}");
                    if let Err(e) = commands::desktop::perform_move(app, sticky_id, desktop_id) {
                        log::warn!("Move to {desktop_id} failed for sticky {sticky_id}: {e}");
                    }
                } else if let Some((sticky_id, desktop_id)) = commands::desktop_menu::parse_menu_id(&id) {
                    log::info!("Desktop menu action: sticky={sticky_id} desktop={desktop_id}");
                    let _ = app.emit("desktop-menu-action", serde_json::json!({
                        "sticky_id": sticky_id,
                        "desktop_id": desktop_id,
                    }));
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::storage::list_stickies,
            commands::storage::create_sticky,
            commands::storage::update_sticky,
            commands::storage::update_sticky_window_state,
            commands::storage::delete_sticky,
            commands::storage::get_sticky_doc,
            commands::storage::save_sticky_doc,
            commands::sticky::open_sticky_window,
            commands::sticky::close_sticky_window,
            commands::sticky::place_and_focus_sticky,
            commands::desktop::list_desktops,
            commands::desktop::get_current_desktop_id,
            commands::desktop::get_sticky_desktop_id,
            commands::desktop::move_sticky_to_desktop,
            commands::desktop::move_sticky_to,
            commands::desktop::set_sticky_desktops,
            commands::desktop::show_desktop_menu,
            commands::sharing::sharing_endpoint_id,
            commands::sharing::sharing_join,
            commands::sharing::send_sync_frame,
            commands::sharing::sync_window_closed,
            commands::sharing::receive_shared_sticky,
        ])
        .run(tauri::generate_context!())
        .expect("error while running ShareSticky");
}

/// Where the P2P transport sidecar binary lives.
///
/// `SHARESTICKY_SIDECAR` overrides it (used in packaged builds and tests);
/// then a sidecar sitting next to the app exe (shared Cargo target dir);
/// otherwise fall back to the dev build next to the app crate.
fn sidecar_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("SHARESTICKY_SIDECAR") {
        return std::path::PathBuf::from(p);
    }
    if let Some(sibling) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("sharesticky-net.exe")))
        .filter(|p| p.exists())
    {
        return sibling;
    }
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../net-sidecar/target/debug/sharesticky-net.exe")
}

/// Initialize the Windows virtual desktop service and spawn a background
/// monitor thread that moves pinned stickies to the active desktop.
#[cfg(target_os = "windows")]
fn setup_desktop_monitor(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    use platform::windows::{DesktopMonitorState, VirtualDesktopService};

    // Create VDS on the main thread (COM already initialized by Tauri/WebView2)
    let vds = VirtualDesktopService::new()
        .map_err(|e| format!("Desktop service init failed: {e}"))?;

    let monitor_state = DesktopMonitorState::new();

    // Register managed state so commands can access them
    app.manage(vds);
    app.manage(monitor_state);

    // Spawn the polling monitor thread
    let app_handle = app.handle().clone();
    std::thread::spawn(move || {
        desktop_monitor_loop(app_handle);
    });

    Ok(())
}

/// Background loop that polls every 500ms. Reads the current desktop from the
/// registry (fast, no temp windows). For "all desktops" stickies, moves them
/// to follow the user. Emits `desktop-changed` events.
#[cfg(target_os = "windows")]
fn desktop_monitor_loop(app: tauri::AppHandle) {
    use platform::availability::{AvailabilityTracker, Transition};
    use platform::placement::ALL_DESKTOPS;
    use platform::virtual_desktops::{current_desktop_with_fallback, reconcile, WindowHandle};
    use platform::windows::{DesktopMonitorState, VirtualDesktopService};

    // The manager window is treated as a sticky pinned to every desktop.
    let follows_everywhere: std::collections::HashSet<String> =
        std::iter::once(ALL_DESKTOPS.to_string()).collect();

    // Each thread needs its own COM init + VDS instance for MoveWindowToDesktop
    let vds = match VirtualDesktopService::new_with_com_init() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[desktop-monitor] Failed to init: {e}");
            return;
        }
    };

    let mut last_desktop_id = String::new();
    let mut availability = AvailabilityTracker::new();

    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));

        // The manager doubles as the reference window for the COM fallback: it
        // is one we own and it has been shown, which GetWindowDesktopId needs.
        let manager = app.get_webview_window("manager");
        let manager_window = manager
            .as_ref()
            .and_then(|m| m.hwnd().ok())
            .map(|h| WindowHandle(h.0 as isize));

        // Registry first, COM second. The registry keys are absent in some
        // environments where COM answers perfectly well.
        let resolved = current_desktop_with_fallback(&vds, manager_window);

        // Report only on transitions - this loop runs twice a second.
        if let Some(transition) = availability.observe(&resolved) {
            match transition {
                Transition::BecameUnavailable(why) => {
                    log::warn!("Virtual desktops unavailable, windows will not be placed: {why}");
                }
                Transition::Recovered(source) => {
                    log::info!("Virtual desktops available again via {source:?}");
                }
            }
        }

        let current_id = match resolved {
            Ok((id, _source)) => id,
            Err(_) => continue,
        };

        // Emit event if desktop changed
        if current_id != last_desktop_id {
            if !last_desktop_id.is_empty() {
                let _ = app.emit("desktop-changed", &current_id);
            }
            last_desktop_id = current_id.clone();

            // The manager is simply pinned to all desktops, so it follows the
            // user. The decision itself lives in platform::placement and is
            // unit tested against a fake; this only supplies the window.
            if let Some(window) = manager_window {
                {
                    let _ = reconcile(
                        &vds,
                        window,
                        &follows_everywhere,
                        &current_id,
                    );
                }
            }
        }

        // Move stickies assigned to the current desktop (or all desktops)
        let state = app.state::<DesktopMonitorState>();
        let sticky_map: Vec<(String, std::collections::HashSet<String>)> = match state.sticky_desktops.lock() {
            Ok(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Err(_) => continue,
        };

        for (sticky_id, allowed_desktops) in &sticky_map {
            // Check if this sticky should be on the current desktop
            let should_be_here = allowed_desktops.contains("*")
                || allowed_desktops.contains(&current_id);

            if !should_be_here {
                continue;
            }

            let label = format!("sticky-{}", sticky_id);
            let window = match app.get_webview_window(&label) {
                Some(w) => w,
                None => continue,
            };

            let hwnd = match window.hwnd() {
                Ok(h) => h.0 as isize,
                Err(_) => continue,
            };

            let on_current = match vds.is_on_current_desktop(hwnd) {
                Ok(v) => v,
                Err(_) => continue,
            };

            if !on_current {
                let _ = vds.move_to_desktop(hwnd, &current_id);
            }
        }
    }
}
