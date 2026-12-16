use swivox_backend::i18n::t;

#[cfg(not(target_os = "macos"))]
pub const TRAY_MENU_SHOW: &str = "tray_show_main";
#[cfg(not(target_os = "macos"))]
pub const TRAY_MENU_QUIT: &str = "tray_quit_app";

const TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/tray-icon.png");
#[cfg(target_os = "macos")]
const APP_ICON_PNG: &[u8] = include_bytes!("../icons/icon.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowMainWindow,
    QuitApp,
}

/// 跨平台托盘单色图元着色模式（Windows 按任务栏深浅色自动切换，Linux 兼容深色顶栏）。
#[cfg(any(not(target_os = "macos"), test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayIconTone {
    /// 深色任务栏 / 深色状态栏：高对比柔和亮白前景色。
    LightGlyphOnDarkBar,
    /// 浅色任务栏（Windows 浅色系统主题）：高对比深石墨色前景色，与系统原生托盘图标一致。
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    DarkGlyphOnLightBar,
}

#[cfg(any(not(target_os = "macos"), test))]
impl TrayIconTone {
    #[cfg(any(windows, test))]
    pub fn from_light_taskbar(is_light_taskbar: bool) -> Self {
        if is_light_taskbar {
            Self::DarkGlyphOnLightBar
        } else {
            Self::LightGlyphOnDarkBar
        }
    }

    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            Self::LightGlyphOnDarkBar => (248, 250, 255),
            Self::DarkGlyphOnLightBar => (24, 28, 36),
        }
    }
}

/// 将纯单色 Alpha 模板图元按目标任务栏主题着色。
///
/// - 当 `premultiply_alpha == true`（Windows 32bpp `CreateIcon` 路径）时，对半透明抗锯齿边缘执行精确预乘 Alpha，
///   消除 Win32 DWM 合成时的边缘亮白毛刺与颜色溢出，并确保完全透明像素的 RGB 严格归零；
/// - 当 `premultiply_alpha == false`（Linux AppIndicator PNG 文件路径）时，写入标准直通 RGBA。
#[cfg(any(not(target_os = "macos"), test))]
pub fn tint_monochrome_tray_rgba(rgba: &mut [u8], tone: TrayIconTone, premultiply_alpha: bool) {
    let (r, g, b) = tone.rgb();
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if premultiply_alpha {
            let a16 = u16::from(a);
            px[0] = ((u16::from(r) * a16 + 127) / 255) as u8;
            px[1] = ((u16::from(g) * a16 + 127) / 255) as u8;
            px[2] = ((u16::from(b) * a16 + 127) / 255) as u8;
        } else {
            px[0] = r;
            px[1] = g;
            px[2] = b;
        }
    }
}

/// 判断菜单栏图标点击是否应弹出右键上下文菜单（右键点击或 Ctrl + 左键辅助点击）；
/// 普通左键点击统一直接打开 / 聚焦主窗口。
#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_context_menu_click(is_right_mouse: bool, control_pressed: bool) -> bool {
    is_right_mouse || control_pressed
}

#[cfg(target_os = "macos")]
mod macos_native {
    use std::cell::OnceCell;
    use std::collections::VecDeque;
    use std::sync::{Mutex, OnceLock};

    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyObject, ProtocolObject};
    use objc2::{AllocAnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSApplication, NSEventMask, NSEventModifierFlags, NSEventType, NSImage, NSImageScaling,
        NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
    };
    use objc2_foundation::{
        MainThreadMarker, NSData, NSObject, NSObjectProtocol, NSSize, NSString,
    };

    use super::{APP_ICON_PNG, TRAY_ICON_PNG, TrayAction, is_context_menu_click, t};

    static TRAY_ACTION_QUEUE: OnceLock<Mutex<VecDeque<TrayAction>>> = OnceLock::new();

    fn action_queue() -> &'static Mutex<VecDeque<TrayAction>> {
        TRAY_ACTION_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
    }

    pub(super) fn push_action(action: TrayAction) {
        if let Ok(mut queue) = action_queue().lock() {
            queue.push_back(action);
        }
    }

    pub fn drain_actions() -> Vec<TrayAction> {
        let Ok(mut queue) = action_queue().lock() else {
            return Vec::new();
        };
        queue.drain(..).collect()
    }

    pub struct SwivoxTrayMenuTargetIvars {
        status_item: OnceCell<Weak<NSStatusItem>>,
        menu: OnceCell<Weak<NSMenu>>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = SwivoxTrayMenuTargetIvars]
        #[name = "SwivoxTrayMenuTarget"]
        pub struct SwivoxTrayMenuTarget;

        unsafe impl NSObjectProtocol for SwivoxTrayMenuTarget {}

        unsafe impl NSMenuDelegate for SwivoxTrayMenuTarget {
            /// 右键菜单关闭后立即解绑 `status_item.setMenu(None)`，避免静态挂载菜单干扰左键点击与 Cmd+拖动排布。
            #[unsafe(method(menuDidClose:))]
            fn menu_did_close(&self, _menu: &NSMenu) {
                if let Some(status_item) = self.ivars().status_item.get().and_then(Weak::load) {
                    status_item.setMenu(None);
                    if let Some(button) = status_item.button(self.mtm()) {
                        button.highlight(false);
                    }
                }
            }
        }

        impl SwivoxTrayMenuTarget {
            /// 原生 `NSStatusBarButton` action（零自定义 `NSView` 子视图注入，兼容 macOS 27 `MenuBarAgent` 且无强引用环）：
            /// - 右键或 Ctrl+左键：临时挂载 `NSMenu` 并调用 `button.performClick(None)` 弹出系统菜单；
            /// - 普通左键：直接打开/聚焦主窗口。
            #[unsafe(method(onStatusButtonClicked:))]
            fn on_status_button_clicked(&self, _sender: Option<&AnyObject>) {
                let mtm = self.mtm();
                let app = NSApplication::sharedApplication(mtm);
                let (is_right, ctrl_pressed) = match app.currentEvent() {
                    Some(ev) => {
                        let ev_type = ev.r#type();
                        let right = matches!(
                            ev_type,
                            NSEventType::RightMouseUp | NSEventType::RightMouseDown
                        ) || ev.buttonNumber() == 1;
                        let ctrl = ev.modifierFlags().contains(NSEventModifierFlags::Control);
                        (right, ctrl)
                    }
                    None => (false, false),
                };

                if is_context_menu_click(is_right, ctrl_pressed) {
                    if let (Some(status_item), Some(menu)) = (
                        self.ivars().status_item.get().and_then(Weak::load),
                        self.ivars().menu.get().and_then(Weak::load),
                    ) {
                        status_item.setMenu(Some(&menu));
                        if let Some(button) = status_item.button(mtm) {
                            unsafe {
                                button.performClick(None);
                            }
                        } else {
                            status_item.setMenu(None);
                        }
                    }
                } else {
                    if let Some(status_item) = self.ivars().status_item.get().and_then(Weak::load) {
                        status_item.setMenu(None);
                    }
                    push_action(TrayAction::ShowMainWindow);
                }
            }

            #[unsafe(method(onShowMainWindow:))]
            fn on_show_main_window(&self, _sender: Option<&AnyObject>) {
                push_action(TrayAction::ShowMainWindow);
            }

            #[unsafe(method(onQuitApp:))]
            fn on_quit_app(&self, _sender: Option<&AnyObject>) {
                push_action(TrayAction::QuitApp);
            }

            #[unsafe(method(validateMenuItem:))]
            fn validate_menu_item(&self, _item: &NSMenuItem) -> bool {
                true
            }
        }
    );

    impl SwivoxTrayMenuTarget {
        fn new(mtm: MainThreadMarker) -> Retained<Self> {
            let this = mtm.alloc::<Self>().set_ivars(SwivoxTrayMenuTargetIvars {
                status_item: OnceCell::new(),
                menu: OnceCell::new(),
            });
            unsafe { msg_send![super(this), init] }
        }

        fn bind(&self, status_item: &Retained<NSStatusItem>, menu: &Retained<NSMenu>) {
            let _ = self.ivars().status_item.set(Weak::from_retained(status_item));
            let _ = self.ivars().menu.set(Weak::from_retained(menu));
        }
    }

    pub struct ManagedTray {
        status_item: Retained<NSStatusItem>,
        menu: Retained<NSMenu>,
        show_item: Retained<NSMenuItem>,
        quit_item: Retained<NSMenuItem>,
        _target: Retained<SwivoxTrayMenuTarget>,
        mtm: MainThreadMarker,
    }

    impl ManagedTray {
        pub fn install() -> anyhow::Result<Self> {
            let mtm = MainThreadMarker::new()
                .ok_or_else(|| anyhow::anyhow!("macOS status item must be created on main thread"))?;

            // 运行时同步更新 Dock 应用图标（无边框 Apple 连续曲率圆角图标），消除系统图标缓存滞后。
            let app_icon_data = NSData::with_bytes(APP_ICON_PNG);
            if let Some(app_icon) = NSImage::initWithData(NSImage::alloc(), &app_icon_data) {
                unsafe {
                    NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&app_icon));
                }
            }

            let status_bar = NSStatusBar::systemStatusBar();
            let status_item = status_bar.statusItemWithLength(NSVariableStatusItemLength);
            status_item.setAutosaveName(Some(&NSString::from_str("Swivox.StatusItem")));
            status_item.setVisible(true);

            // 使用 32x32 (@2x 对应 16x16pt 画布，主体视觉高度 12pt) 纯透明底单色模板图元，
            // 开启 setTemplate(true) 并使用 ScaleProportionallyDown（禁止放大拉伸），实现无背景色、自适应深浅色菜单栏且尺寸与系统原生图标对齐。
            let nsdata = NSData::with_bytes(TRAY_ICON_PNG);
            let nsimage = NSImage::initWithData(NSImage::alloc(), &nsdata)
                .ok_or_else(|| anyhow::anyhow!("failed to decode Swivox tray PNG into NSImage"))?;
            nsimage.setSize(NSSize::new(16.0, 16.0));
            nsimage.setTemplate(true);

            let button = status_item
                .button(mtm)
                .ok_or_else(|| anyhow::anyhow!("NSStatusItem missing NSStatusBarButton"))?;
            button.setBordered(false);
            button.setImage(Some(&nsimage));
            button.setImageScaling(NSImageScaling::ScaleProportionallyDown);
            button.setToolTip(Some(&NSString::from_str("Swivox")));

            let target = SwivoxTrayMenuTarget::new(mtm);
            let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("Swivox"));
            menu.setAutoenablesItems(false);
            menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
            target.bind(&status_item, &menu);

            let show_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(&t("显示主窗口")),
                    Some(sel!(onShowMainWindow:)),
                    &NSString::from_str(""),
                )
            };
            unsafe {
                show_item.setTarget(Some(&target));
            }
            show_item.setEnabled(true);
            menu.addItem(&show_item);

            let separator = NSMenuItem::separatorItem(mtm);
            menu.addItem(&separator);

            let quit_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(&t("退出程序")),
                    Some(sel!(onQuitApp:)),
                    &NSString::from_str(""),
                )
            };
            unsafe {
                quit_item.setTarget(Some(&target));
            }
            quit_item.setEnabled(true);
            menu.addItem(&quit_item);

            // 默认不静态挂载 menu，通过原生 NSStatusBarButton sendActionOn(LeftMouseUp | RightMouseUp) 精准区分左右键。
            status_item.setMenu(None);
            unsafe {
                button.setTarget(Some(&target));
                button.setAction(Some(sel!(onStatusButtonClicked:)));
            }
            button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);

            Ok(Self {
                status_item,
                menu,
                show_item,
                quit_item,
                _target: target,
                mtm,
            })
        }

        pub fn is_ready(&self) -> bool {
            self.status_item.isVisible()
        }

        pub fn ensure_visible(&self) {
            self.status_item.setVisible(true);
        }

        pub fn rect_debug(&self) -> Option<String> {
            let visible = self.status_item.isVisible();
            let autosave = self.status_item.autosaveName();
            if let Some(button) = self.status_item.button(self.mtm) {
                let btn_frame = button.frame();
                let win_frame = button.window().map(|w| w.frame());
                Some(format!(
                    "visible={visible}, autosave={autosave}, button_frame={btn_frame:?}, window_frame={win_frame:?}"
                ))
            } else {
                Some(format!("visible={visible}, autosave={autosave}, button=None"))
            }
        }

        pub fn refresh_labels(&self) {
            self.show_item
                .setTitle(&NSString::from_str(&t("显示主窗口")));
            self.quit_item
                .setTitle(&NSString::from_str(&t("退出程序")));
        }

        pub fn sync_system_theme(&self) {
            // macOS 模板图元由 AppKit 原生随菜单栏深浅色自动反色，无需手动替换。
        }
    }

    impl Drop for ManagedTray {
        fn drop(&mut self) {
            if let Some(button) = self.status_item.button(self.mtm) {
                unsafe {
                    button.setTarget(None);
                    button.setAction(None);
                }
            }
            self.menu.setDelegate(None);
            self.status_item.setMenu(None);
            NSStatusBar::systemStatusBar().removeStatusItem(&self.status_item);
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos_native::ManagedTray;

#[cfg(target_os = "macos")]
pub fn poll_tray_actions() -> Vec<TrayAction> {
    macos_native::drain_actions()
}

#[cfg(windows)]
mod windows_tray {
    use std::cell::Cell;

    use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    use super::{
        TRAY_MENU_QUIT, TRAY_MENU_SHOW, TrayAction, TrayIconTone, decode_brand_tray_rgba, t,
        tint_monochrome_tray_rgba,
    };

    fn detect_windows_tray_tone() -> TrayIconTone {
        TrayIconTone::from_light_taskbar(swivox_core::windows_taskbar_uses_light_theme())
    }

    fn build_windows_tray_icon(tone: TrayIconTone) -> anyhow::Result<Icon> {
        let (mut rgba, width, height) = decode_brand_tray_rgba()?;
        // 按 Windows 任务栏实时深浅色主题动态着色并执行 Premultiplied Alpha，
        // 避免浅色任务栏下纯白图标隐身以及 32bpp CreateIcon 半透明边缘发白毛边。
        tint_monochrome_tray_rgba(&mut rgba, tone, true);
        Ok(Icon::from_rgba(rgba, width, height)?)
    }

    pub struct ManagedTray {
        _tray: TrayIcon,
        show_item: MenuItem,
        quit_item: MenuItem,
        current_tone: Cell<TrayIconTone>,
    }

    impl ManagedTray {
        pub fn install() -> anyhow::Result<Self> {
            let show_item = MenuItem::with_id(TRAY_MENU_SHOW, t("显示主窗口"), true, None);
            let quit_item = MenuItem::with_id(TRAY_MENU_QUIT, t("退出程序"), true, None);
            let tray_menu = Menu::with_items(&[&show_item, &quit_item])?;
            let tone = detect_windows_tray_tone();
            let icon = build_windows_tray_icon(tone)?;

            let tray = TrayIconBuilder::new()
                .with_menu(Box::new(tray_menu))
                .with_tooltip("Swivox")
                .with_icon(icon)
                // Windows 标准托盘交互：左键点击直接恢复主窗口，右键弹出菜单（显示主窗口 / 退出程序）。
                .with_menu_on_left_click(false)
                .with_menu_on_right_click(true)
                .build()?;

            Ok(Self {
                _tray: tray,
                show_item,
                quit_item,
                current_tone: Cell::new(tone),
            })
        }

        pub fn is_ready(&self) -> bool {
            self._tray.rect().is_some()
        }

        /// 开机早于 `explorer.exe` 就绪时重试 `Shell_NotifyIconW(NIM_ADD)`，避免托盘图标丢失。
        pub fn ensure_visible(&self) {
            let _ = self._tray.set_visible(true);
        }

        /// 跟随 Windows 系统任务栏深浅色切换实时刷新托盘图标前景色。
        pub fn sync_system_theme(&self) {
            let next_tone = detect_windows_tray_tone();
            if next_tone == self.current_tone.get() {
                return;
            }
            if let Ok(icon) = build_windows_tray_icon(next_tone)
                && self._tray.set_icon(Some(icon)).is_ok()
            {
                self.current_tone.set(next_tone);
            }
        }

        pub fn rect_debug(&self) -> Option<String> {
            self._tray.rect().map(|r| format!("{r:?}"))
        }

        pub fn refresh_labels(&self) {
            self.show_item.set_text(t("显示主窗口"));
            self.quit_item.set_text(t("退出程序"));
        }
    }

    pub fn poll_tray_actions() -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == MenuId::new(TRAY_MENU_SHOW) {
                actions.push(TrayAction::ShowMainWindow);
            } else if event.id == MenuId::new(TRAY_MENU_QUIT) {
                actions.push(TrayAction::QuitApp);
            }
        }
        let mut requested_show = actions.contains(&TrayAction::ShowMainWindow);
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            let is_left_activate = matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            );
            if is_left_activate && !requested_show {
                requested_show = true;
                actions.push(TrayAction::ShowMainWindow);
            }
        }
        actions
    }
}

#[cfg(windows)]
pub use windows_tray::{ManagedTray, poll_tray_actions};

#[cfg(target_os = "linux")]
mod linux_tray {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::time::Duration;

    use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    use super::{
        TRAY_MENU_QUIT, TRAY_MENU_SHOW, TrayAction, TrayIconTone, decode_brand_tray_rgba, t,
        tint_monochrome_tray_rgba,
    };

    enum LinuxTrayCmd {
        RefreshLabels { show: String, quit: String },
        EnsureVisible,
        Shutdown,
    }

    pub struct ManagedTray {
        cmd_tx: mpsc::Sender<LinuxTrayCmd>,
    }

    impl ManagedTray {
        pub fn install() -> anyhow::Result<Self> {
            let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
            let (cmd_tx, cmd_rx) = mpsc::channel::<LinuxTrayCmd>();
            let initial_show = t("显示主窗口");
            let initial_quit = t("退出程序");

            // GPUI 在 Linux 下运行 Wayland/X11 calloop 而不初始化 GTK；
            // `tray-icon` (libappindicator + gtk) 必须在独立 GTK 线程中完成 `gtk::init()` 与 `gtk::main()` 才能显示并响应点击。
            std::thread::Builder::new()
                .name("swivox-linux-tray".to_string())
                .spawn(move || {
                    if let Err(err) = gtk::init() {
                        let _ = ready_tx.send(Err(format!("gtk::init failed: {err}")));
                        return;
                    }

                    let build_result: Result<_, String> = (|| {
                        let show_item =
                            MenuItem::with_id(TRAY_MENU_SHOW, initial_show, true, None);
                        let quit_item =
                            MenuItem::with_id(TRAY_MENU_QUIT, initial_quit, true, None);
                        let tray_menu = Menu::with_items(&[&show_item, &quit_item])
                            .map_err(|e| e.to_string())?;
                        let (mut rgba, width, height) =
                            decode_brand_tray_rgba().map_err(|e| e.to_string())?;
                        tint_monochrome_tray_rgba(
                            &mut rgba,
                            TrayIconTone::LightGlyphOnDarkBar,
                            false,
                        );
                        let icon =
                            Icon::from_rgba(rgba, width, height).map_err(|e| e.to_string())?;

                        let tray = TrayIconBuilder::new()
                            .with_id("swivox")
                            .with_menu(Box::new(tray_menu))
                            .with_tooltip("Swivox")
                            .with_icon(icon)
                            .with_menu_on_left_click(false)
                            .with_menu_on_right_click(true)
                            .build()
                            .map_err(|e| e.to_string())?;

                        Ok((tray, show_item, quit_item))
                    })();

                    let (tray, show_item, quit_item) = match build_result {
                        Ok(bundle) => {
                            let _ = ready_tx.send(Ok(()));
                            bundle
                        }
                        Err(err) => {
                            let _ = ready_tx.send(Err(err));
                            return;
                        }
                    };

                    let tray_slot = Rc::new(RefCell::new(Some(tray)));
                    let tray_for_loop = tray_slot.clone();
                    gtk::glib::timeout_add_local(Duration::from_millis(120), move || {
                        while let Ok(cmd) = cmd_rx.try_recv() {
                            match cmd {
                                LinuxTrayCmd::RefreshLabels { show, quit } => {
                                    show_item.set_text(show);
                                    quit_item.set_text(quit);
                                }
                                LinuxTrayCmd::EnsureVisible => {
                                    if let Some(ref tray) = *tray_for_loop.borrow() {
                                        let _ = tray.set_visible(true);
                                    }
                                }
                                LinuxTrayCmd::Shutdown => {
                                    tray_for_loop.borrow_mut().take();
                                    gtk::main_quit();
                                    return gtk::glib::ControlFlow::Break;
                                }
                            }
                        }
                        gtk::glib::ControlFlow::Continue
                    });

                    gtk::main();
                })?;

            match ready_rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(())) => Ok(Self { cmd_tx }),
                Ok(Err(err)) => anyhow::bail!("Linux 托盘初始化失败：{err}"),
                Err(err) => anyhow::bail!("等待 Linux GTK 托盘线程就绪超时：{err}"),
            }
        }

        pub fn is_ready(&self) -> bool {
            true
        }

        pub fn ensure_visible(&self) {
            let _ = self.cmd_tx.send(LinuxTrayCmd::EnsureVisible);
        }

        pub fn rect_debug(&self) -> Option<String> {
            Some("linux-gtk-appindicator".to_string())
        }

        pub fn refresh_labels(&self) {
            let _ = self.cmd_tx.send(LinuxTrayCmd::RefreshLabels {
                show: t("显示主窗口"),
                quit: t("退出程序"),
            });
        }

        pub fn sync_system_theme(&self) {}
    }

    impl Drop for ManagedTray {
        fn drop(&mut self) {
            let _ = self.cmd_tx.send(LinuxTrayCmd::Shutdown);
        }
    }

    pub fn poll_tray_actions() -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == MenuId::new(TRAY_MENU_SHOW) {
                actions.push(TrayAction::ShowMainWindow);
            } else if event.id == MenuId::new(TRAY_MENU_QUIT) {
                actions.push(TrayAction::QuitApp);
            }
        }
        let mut requested_show = actions.contains(&TrayAction::ShowMainWindow);
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            let is_left_activate = matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            );
            if is_left_activate && !requested_show {
                requested_show = true;
                actions.push(TrayAction::ShowMainWindow);
            }
        }
        actions
    }
}

#[cfg(target_os = "linux")]
pub use linux_tray::{ManagedTray, poll_tray_actions};

#[cfg(any(not(target_os = "macos"), test))]
pub fn decode_brand_tray_rgba() -> anyhow::Result<(Vec<u8>, u32, u32)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(TRAY_ICON_PNG));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let bytes = &buf[..info.buffer_size()];

    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in bytes.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        other => anyhow::bail!("unsupported tray icon color type: {other:?}"),
    };
    Ok((rgba, info.width, info.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_icon_is_compact_transparent_monochrome_template() {
        let (rgba, width, height) = decode_brand_tray_rgba().unwrap();
        assert_eq!(width, 32);
        assert_eq!(height, 32);
        // 四角与中心镂空区域必须完全透明（不得包含任何背景底色或杂色光晕）
        for &(x, y) in &[(0usize, 0usize), (31, 0), (0, 31), (31, 31), (16, 16)] {
            let idx = (y * (width as usize) + x) * 4;
            assert_eq!(rgba[idx + 3], 0, "point ({x}, {y}) must be transparent");
        }
        // 所有可见像素必须为纯单色模板通道（RGB = 0,0,0），且留有充足菜单栏光学内边距（四周 >= 4px）
        let mut min_x = width as usize;
        let mut max_x = 0usize;
        let mut min_y = height as usize;
        let mut max_y = 0usize;
        for y in 0..(height as usize) {
            for x in 0..(width as usize) {
                let p = &rgba[(y * (width as usize) + x) * 4..][..4];
                if p[3] > 0 {
                    assert_eq!((p[0], p[1], p[2]), (0, 0, 0), "non-template color at ({x}, {y})");
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        assert!(min_x >= 4 && max_x <= 27, "unexpected x bounds: {min_x}..={max_x}");
        assert!(min_y >= 4 && max_y <= 28, "unexpected y bounds: {min_y}..={max_y}");
    }

    #[test]
    fn left_click_opens_window_and_right_click_opens_menu() {
        assert!(!is_context_menu_click(false, false));
        assert!(is_context_menu_click(true, false));
        assert!(is_context_menu_click(false, true));
        assert!(is_context_menu_click(true, true));
    }

    #[test]
    fn windows_taskbar_theme_resolution_and_premultiplied_tinting_avoid_washed_out_edges() {
        // 浅色任务栏（未开主题色）应采用深石墨色；深色任务栏或开启任务栏主题色时采用高对比亮白。
        assert!(swivox_core::resolve_windows_taskbar_is_light(
            Some(1),
            Some(0)
        ));
        assert!(swivox_core::resolve_windows_taskbar_is_light(Some(1), None));
        assert!(!swivox_core::resolve_windows_taskbar_is_light(
            Some(1),
            Some(1)
        ));
        assert!(!swivox_core::resolve_windows_taskbar_is_light(
            Some(0),
            Some(0)
        ));
        assert!(!swivox_core::resolve_windows_taskbar_is_light(None, None));

        assert_eq!(
            TrayIconTone::from_light_taskbar(true),
            TrayIconTone::DarkGlyphOnLightBar
        );
        assert_eq!(
            TrayIconTone::from_light_taskbar(false),
            TrayIconTone::LightGlyphOnDarkBar
        );

        // 预乘 Alpha：完全透明归零，半透明按 alpha 比例缩放，完全不透明保留原目标色值。
        let mut dark_bar_buf = vec![99, 88, 77, 0, 0, 0, 0, 40, 0, 0, 0, 255];
        tint_monochrome_tray_rgba(&mut dark_bar_buf, TrayIconTone::LightGlyphOnDarkBar, true);
        assert_eq!(&dark_bar_buf[0..4], &[0, 0, 0, 0]);
        assert_eq!(&dark_bar_buf[4..8], &[39, 39, 40, 40]);
        assert_eq!(&dark_bar_buf[8..12], &[248, 250, 255, 255]);

        let mut light_bar_buf = vec![12, 34, 56, 0, 0, 0, 0, 128, 0, 0, 0, 255];
        tint_monochrome_tray_rgba(&mut light_bar_buf, TrayIconTone::DarkGlyphOnLightBar, true);
        assert_eq!(&light_bar_buf[0..4], &[0, 0, 0, 0]);
        assert_eq!(&light_bar_buf[4..8], &[12, 14, 18, 128]);
        assert_eq!(&light_bar_buf[8..12], &[24, 28, 36, 255]);

        // 对真实 tray-icon.png 着色后，深浅两套均须满足 Premultiplied 不变式（R/G/B <= A）。
        for tone in [
            TrayIconTone::LightGlyphOnDarkBar,
            TrayIconTone::DarkGlyphOnLightBar,
        ] {
            let (mut rgba, _, _) = decode_brand_tray_rgba().unwrap();
            tint_monochrome_tray_rgba(&mut rgba, tone, true);
            for px in rgba.as_chunks::<4>().0 {
                assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_tray_action_queue_drains_in_fifo_order() {
        let _ = poll_tray_actions();
        macos_native::push_action(TrayAction::ShowMainWindow);
        macos_native::push_action(TrayAction::QuitApp);
        assert_eq!(
            poll_tray_actions(),
            vec![TrayAction::ShowMainWindow, TrayAction::QuitApp]
        );
        assert!(poll_tray_actions().is_empty());
    }
}
