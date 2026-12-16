#![cfg_attr(windows, windows_subsystem = "windows")]

mod routes;
mod self_capture;
mod shell;
mod store;
mod tray;
mod views;
mod widgets;

use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use swivox_backend::CliInterceptOutcome;
use swivox_backend::i18n::{self, Language};
use swivox_backend::ui_prefs::{self, UiThemeMode};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;

use crate::shell::ManagerShell;
use crate::store::AppStore;
use crate::tray::{ManagedTray, TrayAction, poll_tray_actions};

#[derive(Clone, Copy)]
enum ExternalWakeEvent {
    FocusAndConsumeNavigation,
    RuntimeHealthChanged,
}

fn build_main_window_options(cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(1180.), px(820.)), cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(960.), px(720.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Swivox".into()),
            ..Default::default()
        }),
        focus: true,
        show: true,
        ..Default::default()
    }
}

#[cfg(target_os = "macos")]
fn raise_macos_windows_from_dock_or_hidden() {
    use objc2_app_kit::NSApplication;
    use objc2_foundation::MainThreadMarker;

    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        app.unhide(None);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        let windows = app.windows();
        for win in windows.iter() {
            if win.isMiniaturized() {
                win.deminiaturize(None);
            }
            if win.canBecomeKeyWindow() {
                win.makeKeyAndOrderFront(None);
            }
        }
    }
}

fn open_or_focus_main_window(
    slot: &mut Option<AnyWindowHandle>,
    store: &Entity<AppStore>,
    cx: &mut App,
) {
    cx.activate(true);
    if let Some(existing) = *slot
        && existing
            .update(cx, |_, window, _| {
                window.activate_window();
            })
            .is_ok()
    {
        #[cfg(target_os = "macos")]
        raise_macos_windows_from_dock_or_hidden();
        #[cfg(windows)]
        {
            let _ = swivox_core::windows_activate_process_window(std::process::id());
        }
        return;
    }

    let store_for_window = store.clone();
    if let Ok((handle, _)) = gpui_kit::open_window(build_main_window_options(cx), cx, |window, cx| {
        cx.new(|cx| ManagerShell::new(store_for_window, window, cx))
    }) {
        *slot = Some(handle);
        #[cfg(target_os = "macos")]
        raise_macos_windows_from_dock_or_hidden();
        #[cfg(windows)]
        {
            let _ = swivox_core::windows_activate_process_window(std::process::id());
        }
    }
}

fn main() {
    #[cfg(feature = "visual-audit")]
    if let Ok(out_dir) = std::env::var("SWIVOX_VISUAL_AUDIT_DIR")
        && !out_dir.trim().is_empty()
    {
        visual_audit::run_headless_visual_audit(std::path::Path::new(&out_dir));
        return;
    }

    if let CliInterceptOutcome::Handled(code) = swivox_backend::handle_cli_intercepts() {
        std::process::exit(code);
    }

    swivox_backend::install_panic_logger();

    let Some(_instance_guard) = swivox_backend::acquire_single_instance_guard() else {
        return;
    };

    swivox_backend::run_startup_housekeeping();

    let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");
    let tokio_handle = tokio_runtime.handle().clone();

    let prefs = ui_prefs::load_ui_preferences();
    i18n::set_language(prefs.language);

    let (wake_tx, wake_rx) = mpsc::channel::<ExternalWakeEvent>();

    // 注册悬浮球/外部导航请求回调
    let nav_tx = wake_tx.clone();
    swivox_launcher::set_navigation_handler(move |_payload| {
        let _ = nav_tx.send(ExternalWakeEvent::FocusAndConsumeNavigation);
        Ok(())
    });

    // 监听单实例唤醒文件请求
    let file_wake_tx = wake_tx.clone();
    std::thread::spawn(move || {
        let path = swivox_backend::window_activation_request_path();
        let mut previous = std::fs::read(&path).unwrap_or_default();
        while !swivox_backend::shutdown_started() {
            std::thread::sleep(Duration::from_millis(300));
            let current = std::fs::read(&path).unwrap_or_default();
            if !current.is_empty() && current != previous {
                previous = current;
                let _ = file_wake_tx.send(ExternalWakeEvent::FocusAndConsumeNavigation);
            }
        }
    });

    // 仅在对应服务商插件处于 Enabled 状态时恢复/启动后台守护，纯壳模式零驻留开销
    if swivox_core::plugin_registry::is_plugin_enabled("codex") {
        let resume_tx = wake_tx.clone();
        swivox_backend::commands::resume_existing_codex_background(move || {
            let _ = resume_tx.send(ExternalWakeEvent::RuntimeHealthChanged);
        });
        swivox_backend::auto_takeover::start_supervisor();
    }

    swivox_core::lamplighter::ensure_lamplighter_engine_started(tokio_handle.clone());

    let reopen_tx = wake_tx.clone();
    // 显式退出模式：Windows/Linux 下关闭主窗口仅隐藏到系统托盘而不退出后台进程，
    // 只有用户在托盘菜单点击「退出程序」或应用内主动调用 quit 时才真正退出。
    let app = gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .with_quit_mode(QuitMode::Explicit);
    app.on_reopen(move |_cx| {
        let _ = reopen_tx.send(ExternalWakeEvent::FocusAndConsumeNavigation);
    });
    app.run(move |cx| {
            gpui_kit::init(cx);

            let initial_theme = match prefs.theme {
                UiThemeMode::Dark => ThemeMode::Dark,
                UiThemeMode::Light => ThemeMode::Light,
            };
            Theme::change(initial_theme, None, cx);
            widgets::apply_cjk_typography(cx);

            let store = cx.new(|cx| {
                let mut s = AppStore::new(tokio_handle.clone(), prefs.clone());
                s.initialize(cx);
                s
            });

            let force_open_window = std::env::var("SWIVOX_SHOW_UPDATE").is_ok()
                || std::env::var("SWIVOX_CAPTURE_TOUR_DIR")
                    .ok()
                    .is_some_and(|v| !v.trim().is_empty());
            let cli_start_to_tray = std::env::args()
                .any(|arg| matches!(arg.as_str(), "--start-to-tray" | "--minimized"));
            let start_hidden_in_tray = (prefs.start_to_tray || cli_start_to_tray) && !force_open_window;

            let mut main_window: Option<AnyWindowHandle> = None;
            if !start_hidden_in_tray {
                open_or_focus_main_window(&mut main_window, &store, cx);
            } else {
                let _ = swivox_core::diagnostic_log::append_diagnostic_log(
                    "manager.start_to_tray",
                    serde_json::json!({
                        "autostart_arg": std::env::args().any(|a| a == "--autostart"),
                        "cli_start_to_tray": cli_start_to_tray,
                    }),
                );
            }

            let window_cell = Rc::new(std::cell::RefCell::new(main_window));

            // 主窗口关闭时清空句柄，确保下次点击托盘图标或单实例唤醒时立即干净重建窗口。
            {
                let window_cell = window_cell.clone();
                cx.on_window_closed(move |_cx, closed_id| {
                    let mut slot = window_cell.borrow_mut();
                    if slot.is_some_and(|handle| handle.window_id() == closed_id) {
                        *slot = None;
                    }
                })
                .detach();
            }

            // 应用退出时执行优雅停机，并异步等待所有独立插件子进程完成 lifecycle.shutdown
            cx.on_app_quit(|_cx| {
                let (done_tx, done_rx) = tokio::sync::oneshot::channel();
                std::thread::spawn(move || {
                    swivox_backend::run_graceful_shutdown();
                    let _ = done_tx.send(());
                });
                async move {
                    let _ = done_rx.await;
                }
            })
            .detach();

            // 若设置了 SWIVOX_CAPTURE_TOUR_DIR，则在窗口就绪后自动巡检各路由并导出实拍截图供 UI 走查
            if let Ok(tour_dir) = std::env::var("SWIVOX_CAPTURE_TOUR_DIR")
                && !tour_dir.trim().is_empty()
            {
                let tour_store = store.clone();
                let tour_window = window_cell.clone();
                let tour_path = std::path::PathBuf::from(tour_dir);
                cx.spawn(async move |cx| {
                    // 先等待首屏异步数据与字体/GPU 帧稳定
                    cx.background_executor()
                        .timer(Duration::from_millis(900))
                        .await;

                    type TourStep = (&'static str, fn(&mut AppStore, &mut Context<AppStore>));
                    let steps: &[TourStep] = &[
                        ("01_overview.png", |s, cx| s.navigate(crate::routes::Route::Overview, cx)),
                        ("02_official_accounts.png", |s, cx| {
                            s.navigate(crate::routes::Route::OfficialAccounts, cx)
                        }),
                        ("03_relay_list.png", |s, cx| {
                            s.back_to_relay_list(cx);
                            s.navigate(crate::routes::Route::Relay, cx);
                        }),
                        ("04_multi_launch.png", |s, cx| {
                            s.navigate(crate::routes::Route::MultiLaunch, cx)
                        }),
                        ("05_mcp.png", |s, cx| s.navigate(crate::routes::Route::Context, cx)),
                        ("06_skills.png", |s, cx| s.navigate(crate::routes::Route::Skills, cx)),
                        ("07_sessions.png", |s, cx| {
                            s.navigate(crate::routes::Route::Sessions, cx)
                        }),
                        ("08_user_scripts.png", |s, cx| {
                            s.navigate(crate::routes::Route::UserScripts, cx)
                        }),
                        ("09_enhance.png", |s, cx| s.navigate(crate::routes::Route::Enhance, cx)),
                        ("10_plugin_market.png", |s, cx| {
                            s.navigate(crate::routes::Route::PluginMarket, cx)
                        }),
                        ("11_agent_cache.png", |s, cx| {
                            s.navigate(crate::routes::Route::AgentCache, cx)
                        }),
                        ("12_maintenance.png", |s, cx| {
                            s.navigate(crate::routes::Route::Maintenance, cx)
                        }),
                        ("13_about.png", |s, cx| s.navigate(crate::routes::Route::About, cx)),
                        ("14_settings.png", |s, cx| {
                            s.navigate(crate::routes::Route::Settings, cx)
                        }),
                        ("15_relay_env.png", |s, cx| {
                            s.navigate(crate::routes::Route::RelayEnvironment, cx)
                        }),
                        ("16_light_en_overview.png", |s, cx| {
                            if s.prefs.theme != UiThemeMode::Light {
                                s.toggle_theme(cx);
                            }
                            if s.prefs.language != Language::En {
                                s.toggle_language(cx);
                            }
                            s.navigate(crate::routes::Route::Overview, cx);
                        }),
                        ("17_restore_overview.png", |s, cx| {
                            if s.prefs.theme != UiThemeMode::Dark {
                                s.toggle_theme(cx);
                            }
                            if s.prefs.language != Language::Zh {
                                s.toggle_language(cx);
                            }
                            s.navigate(crate::routes::Route::Overview, cx);
                        }),
                    ];

                    for (filename, apply_step) in steps {
                        cx.update(|app| {
                            app.activate(true);
                            tour_store.update(app, apply_step);
                            if let Some(win) = *tour_window.borrow() {
                                let _ = win.update(app, |_, window, _| {
                                    window.activate_window();
                                    window.refresh();
                                });
                            }
                            app.refresh_windows();
                        });
                        cx.background_executor()
                            .timer(Duration::from_millis(750))
                            .await;
                        let out = tour_path.join(filename);
                        let _ = crate::self_capture::capture_own_main_window_png(&out);
                    }
                })
                .detach();
            }

            // 主线程轻量轮询托盘事件、语言变更及跨线程唤醒信号（延后至首轮 RunLoop 完成后挂载托盘，确保 Regular 激活态已在 MenuBarAgent 就绪）
            {
                let window_cell = window_cell.clone();
                let store = store.clone();
                let mut tray: Option<Rc<ManagedTray>> = None;
                let mut tray_install_attempted = false;
                let mut last_lang: Language = prefs.language;
                let mut logged_settled_tray_rect = false;
                let mut poll_ticks: u32 = 0;

                cx.spawn(async move |cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(120))
                            .await;
                        poll_ticks = poll_ticks.saturating_add(1);

                        let should_quit = cx.update(|app| {
                            if !tray_install_attempted {
                                tray_install_attempted = true;
                                match ManagedTray::install() {
                                    Ok(installed) => {
                                        let _ = swivox_core::diagnostic_log::append_diagnostic_log(
                                            "manager.tray_installed",
                                            serde_json::json!({ "rect": installed.rect_debug() }),
                                        );
                                        tray = Some(Rc::new(installed));
                                    }
                                    Err(err) => {
                                        let _ = swivox_core::diagnostic_log::append_diagnostic_log(
                                            "manager.tray_install_failed",
                                            serde_json::json!({ "error": err.to_string() }),
                                        );
                                        // 若配置了静默启动到托盘但系统托盘不可用（如无 StatusNotifier 的 Linux 桌面），
                                        // 自动兜底打开主窗口，避免应用成为无法唤出的不可见进程。
                                        if window_cell.borrow().is_none() {
                                            let _ = swivox_core::diagnostic_log::append_diagnostic_log(
                                                "manager.tray_fallback_open_window",
                                                serde_json::json!({ "reason": "tray_install_failed" }),
                                            );
                                            open_or_focus_main_window(
                                                &mut window_cell.borrow_mut(),
                                                &store,
                                                app,
                                            );
                                        }
                                    }
                                }
                            }

                            if let Some(tray) = &tray {
                                // Windows 开机自启可能早于 explorer.exe 任务栏初始化完成，早期若干拍若未拿到托盘矩形则自动重试显示。
                                if matches!(poll_ticks, 15 | 40 | 80 | 140) && !tray.is_ready() {
                                    tray.ensure_visible();
                                }
                                // 周期性同步 Windows 系统任务栏深浅色变化，实时切换托盘图标深/浅前景色。
                                if poll_ticks.is_multiple_of(12) {
                                    tray.sync_system_theme();
                                }
                                if !logged_settled_tray_rect && poll_ticks >= 10 {
                                    logged_settled_tray_rect = true;
                                    let _ = swivox_core::diagnostic_log::append_diagnostic_log(
                                        "manager.tray_rect_settled",
                                        serde_json::json!({ "rect": tray.rect_debug() }),
                                    );
                                }
                                let cur_lang = store.read(app).prefs.language;
                                if cur_lang != last_lang {
                                    last_lang = cur_lang;
                                    tray.refresh_labels();
                                }
                            }

                            for action in poll_tray_actions() {
                                match action {
                                    TrayAction::ShowMainWindow => {
                                        open_or_focus_main_window(
                                            &mut window_cell.borrow_mut(),
                                            &store,
                                            app,
                                        );
                                    }
                                    TrayAction::QuitApp => {
                                        swivox_backend::run_graceful_shutdown();
                                        app.quit();
                                        return true;
                                    }
                                }
                            }

                            while let Ok(wake) = wake_rx.try_recv() {
                                match wake {
                                    ExternalWakeEvent::FocusAndConsumeNavigation => {
                                        open_or_focus_main_window(
                                            &mut window_cell.borrow_mut(),
                                            &store,
                                            app,
                                        );
                                        store.update(app, |s, cx| s.consume_pending_navigation(cx));
                                    }
                                    ExternalWakeEvent::RuntimeHealthChanged => {
                                        store.update(app, |s, cx| s.refresh_overview(false, cx));
                                    }
                                }
                            }

                            false
                        });

                        if should_quit {
                            break;
                        }
                    }
                })
                .detach();
            }
        });

    swivox_backend::run_graceful_shutdown();
}

#[cfg(feature = "visual-audit")]
mod visual_audit {
    use std::fs::File;
    use std::io::BufWriter;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use swivox_backend::i18n::{self, Language};
    use swivox_backend::ui_prefs::{UiPreferences, UiThemeMode};
    use gpui_kit::component::theme::{Theme, ThemeMode};
    use gpui_kit::{AppContext as _, HeadlessAppContext, px, size};

    use crate::routes::Route;
    use crate::shell::ManagerShell;
    use crate::store::AppStore;
    use crate::widgets;

    fn save_rgba_png(
        path: &Path,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = File::create(path)?;
        let writer = BufWriter::new(file);
        let mut encoder = png::Encoder::new(writer, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut png_writer = encoder.write_header()?;
        png_writer.write_image_data(rgba)?;
        Ok(())
    }

    pub fn run_headless_visual_audit(out_dir: &Path) {
        let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let tokio_handle = tokio_runtime.handle().clone();

        let text_system = gpui_kit::platform::current_platform(true).text_system();
        let mut hcx = HeadlessAppContext::with_platform(
            text_system,
            Arc::new(gpui_kit::assets::AllAssets),
            gpui_kit::platform::current_headless_renderer,
        );
        hcx.allow_parking();

        i18n::set_language(Language::Zh);
        let initial_prefs = UiPreferences {
            theme: UiThemeMode::Dark,
            language: Language::Zh,
            start_to_tray: false,
        };

        let store = hcx.update(|app| {
            gpui_kit::init(app);
            Theme::change(ThemeMode::Dark, None, app);
            widgets::apply_cjk_typography(app);
            app.new(|cx| {
                let mut s = AppStore::new(tokio_handle.clone(), initial_prefs);
                s.initialize(cx);
                s
            })
        });

        let store_for_win = store.clone();
        let window_handle = hcx
            .open_window(size(px(1140.0), px(820.0)), |window, app| {
                app.new(|cx| ManagerShell::new(store_for_win, window, cx))
            })
            .expect("open headless window");
        let any_win = window_handle.into();

        // 等待初始化异步加载落地
        std::thread::sleep(Duration::from_millis(450));
        hcx.run_until_parked();

        type StepFn = Box<dyn FnOnce(&mut HeadlessAppContext, &gpui_kit::Entity<AppStore>)>;
        let steps: Vec<(&str, StepFn)> = vec![
            (
                "01_overview.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.clear_notice(cx);
                            s.navigate(Route::Overview, cx);
                        });
                    });
                }),
            ),
            (
                "01b_floating_toast.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Overview, cx);
                            s.set_notice(
                                i18n::t("切换官方账号"),
                                i18n::t("已切换官方账号（重启 Codex 后生效）。"),
                                "ok",
                                cx,
                            );
                        });
                    });
                }),
            ),
            (
                "02_official_accounts.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.clear_notice(cx);
                            s.navigate(Route::OfficialAccounts, cx);
                        })
                    });
                }),
            ),
            (
                "03a_relay_list.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.back_to_relay_list(cx);
                            s.navigate(Route::Relay, cx);
                        });
                    });
                }),
            ),
            (
                "03a2_relay_switch_modal.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.back_to_relay_list(cx);
                            s.navigate(Route::Relay, cx);
                            if let Some(first) = s.settings.relay_profiles.first() {
                                s.use_confirm_relay_id = Some(first.id.clone());
                                cx.notify();
                            }
                        });
                    });
                }),
            ),
            (
                "03b_relay_catalog.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.navigate(Route::Relay, cx);
                            s.open_relay_catalog(cx);
                        });
                    });
                }),
            ),
            (
                "03c_relay_editor.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Relay, cx);
                            s.open_new_preset_relay(0, cx);
                        });
                    });
                }),
            ),
            (
                "04_multi_launch.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::MultiLaunch, cx)));
                }),
            ),
            (
                "05a_mcp.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.mcp_editor_open = false;
                            s.navigate(Route::Context, cx);
                        });
                    });
                }),
            ),
            (
                "05b_mcp_editor.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Context, cx);
                            s.open_mcp_editor(
                                "fetch".to_string(),
                                "command = \"uvx\"\nargs = [\"mcp-server-fetch\"]\n".to_string(),
                                true,
                                cx,
                            );
                        });
                    });
                }),
            ),
            (
                "06a_skills.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.skills_repos_open = false;
                            s.navigate(Route::Skills, cx);
                        });
                    });
                }),
            ),
            (
                "06b_skills_repos.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Skills, cx);
                            s.skills_repos_open = true;
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "07_sessions.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::Sessions, cx)));
                }),
            ),
            (
                "08_user_scripts.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::UserScripts, cx)));
                }),
            ),
            (
                "09a_enhance_general.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.enhance_tab = "general";
                            s.navigate(Route::Enhance, cx);
                        });
                    });
                }),
            ),
            (
                "09b_enhance_stepwise.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Enhance, cx);
                            s.enhance_tab = "stepwise";
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "09c_enhance_dictation.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Enhance, cx);
                            s.enhance_tab = "dictation";
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "09d_enhance_overlay.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Enhance, cx);
                            s.enhance_tab = "overlay";
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "09e_enhance_browser.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Enhance, cx);
                            s.enhance_tab = "browser";
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "10_plugin_market.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| s.navigate(Route::PluginMarket, cx))
                    });
                }),
            ),
            (
                "11_agent_cache.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::AgentCache, cx)));
                }),
            ),
            (
                "12_maintenance.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::Maintenance, cx)));
                }),
            ),
            (
                "13_about.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::About, cx)));
                }),
            ),
            (
                "14_settings.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.navigate(Route::Settings, cx);
                        });
                    });
                }),
            ),
            (
                "14b_settings_reset_modal.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Settings, cx);
                            s.reset_confirm_open = true;
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "15_relay_env.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.navigate(Route::RelayEnvironment, cx);
                        })
                    });
                }),
            ),
            (
                "19a_ag_overview.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.active_tool = "antigravity".to_string();
                            s.navigate(Route::Overview, cx);
                        });
                    });
                }),
            ),
            (
                "19b_ag_accounts.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.active_tool = "antigravity".to_string();
                            s.navigate(Route::GeminiAccounts, cx);
                        });
                    });
                }),
            ),
            (
                "19b2_ag_switch_modal.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "antigravity".to_string();
                            s.navigate(Route::GeminiAccounts, cx);
                        });
                    });
                }),
            ),
            (
                "19c_ag_enhance.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.active_tool = "antigravity".to_string();
                            s.navigate(Route::GeminiEnhance, cx);
                        });
                    });
                }),
            ),
            (
                "20a_lamplighter_overview.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.active_tool = "codex".to_string();
                            s.lamplighter_tab = "overview";
                            s.navigate(Route::Lamplighter, cx);
                        });
                    });
                }),
            ),
            (
                "20b_lamplighter_history.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Lamplighter, cx);
                            s.lamplighter_tab = "history";
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "20c_lamplighter_settings.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Lamplighter, cx);
                            s.lamplighter_tab = "settings";
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "20d_lamplighter_antigravity.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "antigravity".to_string();
                            s.lamplighter_tab = "overview";
                            s.navigate(Route::Lamplighter, cx);
                        });
                    });
                }),
            ),
            (
                "20e_lamplighter_ag_settings.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "antigravity".to_string();
                            s.lamplighter_tab = "settings";
                            s.navigate(Route::Lamplighter, cx);
                        });
                    });
                }),
            ),
            (
                "en_01_overview.png",
                Box::new(|hcx, store| {
                    i18n::set_language(Language::En);
                    hcx.update(|app| {
                        Theme::change(ThemeMode::Light, None, app);
                        widgets::apply_cjk_typography(app);
                        store.update(app, |s, cx| {
                            s.prefs.theme = UiThemeMode::Light;
                            s.prefs.language = Language::En;
                            s.active_tool = "codex".to_string();
                            s.navigate(Route::Overview, cx);
                        });
                    });
                }),
            ),
            (
                "en_02_official_accounts.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::OfficialAccounts, cx);
                        });
                    });
                }),
            ),
            (
                "en_03a_relay_list.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.back_to_relay_list(cx);
                            s.navigate(Route::Relay, cx);
                        });
                    });
                }),
            ),
            (
                "en_03b_relay_catalog.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Relay, cx);
                            s.open_relay_catalog(cx);
                        });
                    });
                }),
            ),
            (
                "en_03c_relay_editor.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Relay, cx);
                            s.open_new_preset_relay(0, cx);
                        });
                    });
                }),
            ),
            (
                "en_04_multi_launch.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::MultiLaunch, cx)));
                }),
            ),
            (
                "en_05b_mcp_editor.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Context, cx);
                            s.open_mcp_editor(
                                "fetch".to_string(),
                                "command = \"uvx\"\nargs = [\"mcp-server-fetch\"]\n".to_string(),
                                true,
                                cx,
                            );
                        });
                    });
                }),
            ),
            (
                "en_06b_skills_repos.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Skills, cx);
                            s.skills_repos_open = true;
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "en_07_sessions.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::Sessions, cx)));
                }),
            ),
            (
                "en_08_user_scripts.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::UserScripts, cx)));
                }),
            ),
            (
                "en_09a_enhance_general.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.enhance_tab = "general";
                            s.navigate(Route::Enhance, cx);
                        });
                    });
                }),
            ),
            (
                "en_09b_enhance_stepwise.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Enhance, cx);
                            s.enhance_tab = "stepwise";
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "en_09c_enhance_dictation.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::Enhance, cx);
                            s.enhance_tab = "dictation";
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "en_10_plugin_market.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| s.navigate(Route::PluginMarket, cx))
                    });
                }),
            ),
            (
                "en_11_agent_cache.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::AgentCache, cx)));
                }),
            ),
            (
                "en_12_maintenance.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::Maintenance, cx)));
                }),
            ),
            (
                "en_13_about.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::About, cx)));
                }),
            ),
            (
                "en_14_settings.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| store.update(app, |s, cx| s.navigate(Route::Settings, cx)));
                }),
            ),
            (
                "en_19a_ag_overview.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "antigravity".to_string();
                            s.navigate(Route::Overview, cx);
                        });
                    });
                }),
            ),
            (
                "en_19b_ag_accounts.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "antigravity".to_string();
                            s.navigate(Route::GeminiAccounts, cx);
                        });
                    });
                }),
            ),
            (
                "en_19b2_ag_switch_modal.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "antigravity".to_string();
                            s.navigate(Route::GeminiAccounts, cx);
                        });
                    });
                }),
            ),
            (
                "en_19c_ag_enhance.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.active_tool = "antigravity".to_string();
                            s.navigate(Route::GeminiEnhance, cx);
                        });
                    });
                }),
            ),
            (
                "en_20a_ll_codex_overview.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "codex".to_string();
                            s.lamplighter_tab = "overview";
                            s.navigate(Route::Lamplighter, cx);
                        });
                    });
                }),
            ),
            (
                "en_20b_ll_codex_settings.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "codex".to_string();
                            s.lamplighter_tab = "settings";
                            s.navigate(Route::Lamplighter, cx);
                        });
                    });
                }),
            ),
            (
                "en_20c_ll_ag_settings.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "antigravity".to_string();
                            s.lamplighter_tab = "settings";
                            s.navigate(Route::Lamplighter, cx);
                        });
                    });
                }),
            ),
            (
                "en_20d_ll_ag_overview.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "antigravity".to_string();
                            s.lamplighter_tab = "overview";
                            s.navigate(Route::Lamplighter, cx);
                        });
                    });
                }),
            ),
            (
                "en_21a_confirm_ignite_modal.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "antigravity".to_string();
                            s.lamplighter_tab = "overview";
                            s.navigate(Route::Lamplighter, cx);
                            s.request_action_confirm(
                                crate::store::PendingActionConfirm::ManualIgniteLamplighter {
                                    group_key: "antigravity:demo:gemini".to_string(),
                                    display_label: "Antigravity#Tarik Marques · Gemini".to_string(),
                                    effective_proxy: "http://127.0.0.1:7890".to_string(),
                                },
                                cx,
                            );
                        });
                    });
                }),
            ),
            (
                "21b_zh_confirm_stop_ag_modal.png",
                Box::new(|hcx, store| {
                    i18n::set_language(Language::Zh);
                    hcx.update(|app| {
                        Theme::change(ThemeMode::Dark, None, app);
                        widgets::apply_cjk_typography(app);
                        store.update(app, |s, cx| {
                            s.prefs.theme = UiThemeMode::Dark;
                            s.prefs.language = Language::Zh;
                            s.dismiss_all_confirm_modals(cx);
                            s.active_tool = "antigravity".to_string();
                            s.navigate(Route::Overview, cx);
                            s.request_action_confirm(
                                crate::store::PendingActionConfirm::StopStandardPluginTarget {
                                    target: "desktop".to_string(),
                                    label: "桌面版".to_string(),
                                },
                                cx,
                            );
                        });
                    });
                }),
            ),
            (
                "22a_zh_relay_editor_closed.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.active_tool = "codex".to_string();
                            s.relay_audit_dropdown = None;
                            s.navigate(Route::Relay, cx);
                            if let Some(first_id) =
                                s.settings.relay_profiles.first().map(|p| p.id.clone())
                            {
                                s.open_edit_relay(first_id, cx);
                            }
                        });
                    });
                }),
            ),
            (
                "22b_zh_relay_mode_dropdown.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.relay_audit_dropdown = Some("mode");
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "22c_zh_relay_proto_dropdown.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.relay_audit_dropdown = Some("proto");
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "22d_zh_official_bind_dropdown.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.relay_audit_dropdown = None;
                            s.navigate(Route::OfficialAccounts, cx);
                            if let Some(acc_id) = s
                                .official_snapshot
                                .as_ref()
                                .and_then(|sp| sp.accounts.first().map(|a| a.id.clone()))
                            {
                                s.open_binding_dropdown_for = Some(acc_id);
                                cx.notify();
                            }
                        });
                    });
                }),
            ),
            (
                "23a_plugin_center.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.open_binding_dropdown_for = None;
                            s.navigate(Route::PluginCenter, cx);
                        });
                    });
                }),
            ),
            (
                "23a2_plugin_center_3p_modal.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.navigate(Route::PluginCenter, cx);
                            s.plugin_3p_modal_open = true;
                            s.plugin_3p_modal_tab = "package";
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "23a3_lamplighter_from_plugin_center.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.dismiss_all_confirm_modals(cx);
                            s.navigate(Route::PluginCenter, cx);
                            s.navigate(Route::Lamplighter, cx);
                        });
                    });
                }),
            ),
            (
                "23b_gemini_accounts.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "gemini".to_string();
                            s.navigate(Route::GeminiAccounts, cx);
                        });
                    });
                }),
            ),
            (
                "23c_gemini_enhance.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "gemini".to_string();
                            s.navigate(Route::GeminiEnhance, cx);
                        });
                    });
                }),
            ),
            (
                "23c2_gemini_mcp.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "gemini".to_string();
                            s.navigate(Route::GeminiMcp, cx);
                        });
                    });
                }),
            ),
            (
                "23c3_gemini_skills.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "gemini".to_string();
                            s.navigate(Route::GeminiSkills, cx);
                        });
                    });
                }),
            ),
            (
                "23d_gemini_export_checked_dark.png",
                Box::new(|hcx, store| {
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.active_tool = "gemini".to_string();
                            s.navigate(Route::GeminiAccounts, cx);
                        });
                    });
                    std::thread::sleep(Duration::from_millis(320));
                    hcx.run_until_parked();
                    hcx.update(|app| {
                        store.update(app, |s, cx| {
                            s.open_standard_plugin_export_modal(cx);
                            // 取消勾选最后一项，同时同屏对比「已勾选」与「未勾选」复选框样式
                            if let Some(last_id) = s
                                .std_plugin_snapshot
                                .as_ref()
                                .and_then(|w| w.accounts.accounts.last())
                                .filter(|_| {
                                    s.std_plugin_snapshot
                                        .as_ref()
                                        .is_some_and(|w| w.accounts.accounts.len() > 1)
                                })
                                .map(|a| a.id.clone())
                            {
                                s.std_export_selected_ids.remove(&last_id);
                            }
                            cx.notify();
                        });
                    });
                }),
            ),
            (
                "23e_gemini_export_checked_light.png",
                Box::new(|hcx, store| {
                    i18n::set_language(Language::En);
                    hcx.update(|app| {
                        Theme::change(ThemeMode::Light, None, app);
                        widgets::apply_cjk_typography(app);
                        store.update(app, |s, cx| {
                            s.prefs.theme = UiThemeMode::Light;
                            s.prefs.language = Language::En;
                            cx.notify();
                        });
                    });
                }),
            ),
        ];

        for (filename, step_fn) in steps {
            step_fn(&mut hcx, &store);
            std::thread::sleep(Duration::from_millis(280));
            hcx.run_until_parked();

            hcx.update_window(any_win, |_, window, cx| {
                let _ = window.draw(cx);
            })
            .expect("first draw");
            hcx.run_until_parked();
            let img = hcx
                .update_window(any_win, |_, window, cx| {
                    let _ = window.draw(cx);
                    window.render_to_image()
                })
                .expect("update window")
                .expect("render_to_image");

            let out_path = out_dir.join(filename);
            save_rgba_png(&out_path, img.width(), img.height(), img.as_raw())
                .expect("save png");
            println!("captured {} ({}x{})", out_path.display(), img.width(), img.height());
        }

        i18n::set_language(Language::Zh);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn app_uses_explicit_quit_mode_so_closing_window_keeps_tray_alive() {
        let source = include_str!("main.rs");
        assert!(source.contains(".with_quit_mode(QuitMode::Explicit)"));
        assert!(source.contains("cx.on_window_closed("));
    }
}
