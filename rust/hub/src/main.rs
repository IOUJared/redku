//! redku-hub-ui: the Redku Hub settings window in GPUI.
//!
//! Sections: the ported QML Hub pages (General, Desktop, Sounds,
//! Session, Window Rules, App Overrides, Layer Rules, Window Manager,
//! Animations, Input, Connections, Lockscreen, App Launcher,
//! Performance, Controls, Keybinds editor), each lazily created on
//! first open because they load state synchronously through the
//! backend/daemon; plus Bar Studio (QS Bar lanes from shell.json),
//! Config (hub.toml get/set through the backend — the text-entry
//! proof), and Status. The QML Hub remains the shipped frontend until
//! a section-for-section cutover.
//!
//! `--preload` (spawned by the shell daemon at login as the supervised
//! `hub` component): the window is built hidden to warm GPUI
//! pipelines/glyphs, the process stays resident under
//! `QuitMode::Explicit`, and a small Unix socket
//! (`$XDG_RUNTIME_DIR/redku-hub-ui.sock`, lines `show`/`hide`/`quit`)
//! drives show/hide — the window rule parks it on `special:hub`,
//! the daemon summons it on open and parks it back on close, so the
//! first `hub open` is near-instant instead of a cold process spawn
//! (~250 ms measured).

mod backend;
mod live;
mod page_connections;
mod page_controls;
mod page_displays;
mod page_global;
mod page_gpu;
mod page_input;
mod page_keybinds;
mod page_launcher;
mod page_lists;
mod page_lockscreen;
mod page_performance;
mod page_profile;
mod page_users;
mod page_window;

/// The shared GPUI text field, re-exported so `crate::text_field::`
/// paths keep working across the hub pages.
pub(crate) use redku_text_field as text_field;

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    actions, div, prelude::*, px, rgb, rgba, size, white, AnyWindowHandle, App, Bounds, Context,
    Entity, FontWeight, KeyBinding, QuitMode, Render, Window, WindowBounds, WindowOptions,
};
use gpui_platform::application;
use redku_i18n::t;
use text_field::TextField;

actions!(hub, [Quit]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Profile,
    Global,
    Displays,
    Connections,
    Input,
    Gpu,
    Animations,
    Lockscreen,
    WindowManager,
    LayerRules,
    BarStudio,
    Desktop,
    Controls,
    Launcher,
    Keybinds,
    AppOverrides,
    WindowRules,
    Performance,
    Session,
    Config,
    Status,
}

impl Section {
    fn all() -> &'static [Section] {
        &[
            Section::Profile,
            Section::Global,
            Section::Displays,
            Section::Connections,
            Section::Input,
            Section::Gpu,
            Section::Animations,
            Section::Lockscreen,
            Section::WindowManager,
            Section::LayerRules,
            Section::BarStudio,
            Section::Desktop,
            Section::Controls,
            Section::Launcher,
            Section::Keybinds,
            Section::AppOverrides,
            Section::WindowRules,
            Section::Performance,
            Section::Session,
            Section::Config,
            Section::Status,
        ]
    }

    /// Identity the live visibility gate parks poll loops by.
    fn page_id(self) -> &'static str {
        match self {
            Section::Profile => "profile",
            Section::Global => "global",
            Section::Displays => "displays",
            Section::Connections => "connections",
            Section::Input => "input",
            Section::Gpu => "gpu",
            Section::Animations => "animations",
            Section::Lockscreen => "lockscreen",
            Section::WindowManager => "window_manager",
            Section::LayerRules => "layer_rules",
            Section::BarStudio => "bar_studio",
            Section::Desktop => "desktop",
            Section::Controls => "controls",
            Section::Launcher => "launcher",
            Section::Keybinds => "keybinds",
            Section::AppOverrides => "app_overrides",
            Section::WindowRules => "window_rules",
            Section::Performance => "performance",
            Section::Session => "session",
            Section::Config => "config",
            Section::Status => "status",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Section::Profile => t("Profile"),
            Section::Global => t("General"),
            Section::Displays => t("Displays"),
            Section::Connections => t("Connections"),
            Section::Input => t("Input"),
            Section::Gpu => t("Graphics & Power"),
            Section::Animations => t("Animations"),
            Section::Lockscreen => t("Lockscreen"),
            Section::WindowManager => t("Window Manager"),
            Section::LayerRules => t("Layer Rules"),
            Section::BarStudio => t("Bar Studio"),
            Section::Desktop => t("Desktop"),
            Section::Controls => t("Controls"),
            Section::Launcher => t("App Launcher"),
            Section::Keybinds => t("Keybinds"),
            Section::AppOverrides => t("App Overrides"),
            Section::WindowRules => t("Window Rules"),
            Section::Performance => t("Performance"),
            Section::Session => t("Session"),
            Section::Config => t("Config"),
            Section::Status => t("Status"),
        }
    }
}

struct Hub {
    section: Section,
    advanced: bool,
    bar: Option<Result<backend::BarLayout, String>>,
    key_field: Entity<TextField>,
    value_field: Entity<TextField>,
    config_result: String,
    status_line: String,
    // Ported QML pages, created lazily on first open (their constructors
    // load state synchronously through the backend and the shell daemon).
    global: Option<Entity<page_global::GlobalPage>>,
    desktop: Option<Entity<page_global::DesktopPage>>,
    session: Option<Entity<page_lists::SessionPage>>,
    window_rules: Option<Entity<page_lists::WindowRulesPage>>,
    app_overrides: Option<Entity<page_lists::AppOverridesPage>>,
    layer_rules: Option<Entity<page_lists::LayerRulesPage>>,
    window_manager: Option<Entity<page_window::WindowManagerPage>>,
    animations: Option<Entity<page_window::AnimationsPage>>,
    input: Option<Entity<page_input::InputPage>>,
    connections: Option<Entity<page_connections::ConnectionsPage>>,
    lockscreen: Option<Entity<page_lockscreen::LockscreenPage>>,
    launcher: Option<Entity<page_launcher::LauncherPage>>,
    performance: Option<Entity<page_performance::PerformancePage>>,
    controls: Option<Entity<page_controls::ControlsPage>>,
    keybinds_page: Option<Entity<page_keybinds::KeybindsPage>>,
    gpu: Option<Entity<page_gpu::GpuPage>>,
    profile: Option<Entity<page_profile::ProfilePage>>,
    displays: Option<Entity<page_displays::DisplaysPage>>,
}

impl Hub {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        preload: bool,
        window_visible: bool,
    ) -> Hub {
        crate::live::set_window_visible(window_visible);
        let key_field = cx.new(|cx| TextField::new(cx, "config key (e.g. section)"));
        let value_field = cx.new(|cx| TextField::new(cx, "value"));
        let advanced = backend::config_get("advanced")
            .map(|v| v.trim() == "1")
            .unwrap_or(false);
        let mut hub = Hub {
            section: Section::Keybinds,
            advanced,
            bar: None,
            key_field,
            value_field,
            config_result: String::new(),
            status_line: String::new(),
            global: None,
            desktop: None,
            session: None,
            window_rules: None,
            app_overrides: None,
            layer_rules: None,
            window_manager: None,
            animations: None,
            input: None,
            connections: None,
            lockscreen: None,
            launcher: None,
            performance: None,
            controls: None,
            keybinds_page: None,
            gpu: None,
            profile: None,
            displays: None,
        };
        hub.refresh_status();
        // The initial section's page is created up front; the rest are
        // lazy on first select. In preload mode every page is built
        // up front instead (constructors load synchronously — the GPU
        // page alone measured ~1.2 s — so first visits stay instant;
        // their live poll loops then run as they would after a visit).
        hub.keybinds_page = Some(cx.new(page_keybinds::KeybindsPage::new));
        if preload {
            for section in Section::all() {
                hub.select(*section, window, cx);
            }
            hub.select(Section::Keybinds, window, cx);
        }
        window.focus(&hub.key_field.read(cx).focus_handle(), cx);
        hub
    }

    fn refresh_status(&mut self) {
        self.status_line = match backend::config_get("section") {
            Ok(section) => format!("backend section: {section}"),
            Err(err) => format!("backend unreachable: {err}"),
        };
    }

    /// Runs a page's first-show deferred load when this section
    /// becomes current on a visible window. Pages whose constructors
    /// still load synchronously have no on_show and are skipped.
    fn page_on_show(&mut self, section: Section, cx: &mut Context<Self>) {
        if !crate::live::window_visible() {
            return;
        }
        if section == Section::Gpu {
            if let Some(gpu) = &self.gpu {
                gpu.update(cx, |page, cx| page.on_show(cx));
            }
        }
    }

    fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        crate::live::set_window_visible(visible);
        if visible {
            let section = self.section;
            self.page_on_show(section, cx);
        }
    }

    fn select(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.section = section;
        crate::live::set_active_page(section.page_id());
        match section {
            Section::Keybinds => {
                if self.keybinds_page.is_none() {
                    self.keybinds_page = Some(cx.new(page_keybinds::KeybindsPage::new));
                }
            }
            Section::BarStudio => self.bar = Some(backend::bar_layout()),
            Section::Config => {
                let handle = self.key_field.read(cx).focus_handle();
                window.focus(&handle, cx);
            }
            Section::Status => self.refresh_status(),
            Section::Global => {
                if self.global.is_none() {
                    self.global = Some(cx.new(page_global::GlobalPage::new));
                }
            }
            Section::Desktop => {
                if self.desktop.is_none() {
                    self.desktop = Some(cx.new(page_global::DesktopPage::new));
                }
            }
            Section::Session => {
                if self.session.is_none() {
                    self.session = Some(cx.new(page_lists::SessionPage::new));
                }
            }
            Section::WindowRules => {
                if self.window_rules.is_none() {
                    self.window_rules = Some(cx.new(page_lists::WindowRulesPage::new));
                }
            }
            Section::AppOverrides => {
                if self.app_overrides.is_none() {
                    self.app_overrides = Some(cx.new(page_lists::AppOverridesPage::new));
                }
            }
            Section::LayerRules => {
                if self.layer_rules.is_none() {
                    self.layer_rules = Some(cx.new(page_lists::LayerRulesPage::new));
                }
            }
            Section::WindowManager => {
                if self.window_manager.is_none() {
                    self.window_manager = Some(cx.new(page_window::WindowManagerPage::new));
                }
            }
            Section::Animations => {
                if self.animations.is_none() {
                    self.animations = Some(cx.new(page_window::AnimationsPage::new));
                }
            }
            Section::Input => {
                if self.input.is_none() {
                    self.input = Some(cx.new(page_input::InputPage::new));
                }
            }
            Section::Connections => {
                if self.connections.is_none() {
                    self.connections = Some(cx.new(page_connections::ConnectionsPage::new));
                }
            }
            Section::Lockscreen => {
                if self.lockscreen.is_none() {
                    self.lockscreen = Some(cx.new(page_lockscreen::LockscreenPage::new));
                }
            }
            Section::Launcher => {
                if self.launcher.is_none() {
                    self.launcher = Some(cx.new(page_launcher::LauncherPage::new));
                }
            }
            Section::Performance => {
                if self.performance.is_none() {
                    self.performance = Some(cx.new(page_performance::PerformancePage::new));
                }
            }
            Section::Controls => {
                if self.controls.is_none() {
                    self.controls = Some(cx.new(page_controls::ControlsPage::new));
                }
            }
            Section::Gpu => {
                if self.gpu.is_none() {
                    self.gpu = Some(cx.new(page_gpu::GpuPage::new));
                }
            }
            Section::Profile => {
                if self.profile.is_none() {
                    self.profile = Some(cx.new(page_profile::ProfilePage::new));
                }
            }
            Section::Displays => {
                if self.displays.is_none() {
                    self.displays = Some(cx.new(page_displays::DisplaysPage::new));
                }
            }
        }
        self.page_on_show(section, cx);
        cx.notify();
    }

    fn render_page<T: Render>(page: &Option<Entity<T>>) -> gpui::AnyElement {
        match page {
            Some(entity) => div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(entity.clone())
                .into_any(),
            None => div()
                .flex_1()
                .p_6()
                .text_color(rgba(0x9aa5ceff))
                .child(t("Loading…"))
                .into_any(),
        }
    }

    fn config_get(&mut self, cx: &mut Context<Self>) {
        let key = self.key_field.read(cx).text.clone();
        self.config_result = match backend::config_get(key.trim()) {
            Ok(value) => format!("{key} = {value}"),
            Err(err) => err,
        };
        cx.notify();
    }

    fn config_set(&mut self, cx: &mut Context<Self>) {
        let key = self.key_field.read(cx).text.clone();
        let value = self.value_field.read(cx).text.clone();
        self.config_result = match backend::config_set(key.trim(), value.trim()) {
            Ok(()) => format!("set {key} = {value}"),
            Err(err) => err,
        };
        cx.notify();
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rail = div()
            .w(px(210.))
            .h_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .bg(rgba(0x14161cff))
            .border_r_1()
            .border_color(rgba(0x2a2e3aff))
            .child(
                div()
                    .text_size(px(17.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(white())
                    .pb_3()
                    .child(t("Redku Hub")),
            );
        for section in Section::all().iter().copied() {
            let active = section == self.section;
            rail = rail.child(
                div()
                    .id(("nav", section as u64))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if active {
                        rgba(0x7aa2f7ff)
                    } else {
                        rgba(0x00000000)
                    })
                    .text_color(if active {
                        rgba(0x10131aff)
                    } else {
                        rgba(0xc0caf5ff)
                    })
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.select(section, window, cx);
                    }))
                    .child(section.label()),
            );
        }
        // Advanced switch at the foot (QML advToggle): reveals adv
        // schema rows on schema pages; persists via hub config.
        let advanced = self.advanced;
        rail = rail.child(div().flex_1());
        rail = rail.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_2()
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(if advanced { 0xe6e9f0ff } else { 0x9aa5ceff }))
                        .child(t("Advanced")),
                )
                .child(
                    div()
                        .id("hub-advanced-toggle")
                        .w(px(40.))
                        .h(px(22.))
                        .rounded_full()
                        .cursor_pointer()
                        .bg(rgba(if advanced { 0x7aa2f7ff } else { 0x2e3444ff }))
                        .child(
                            div()
                                .absolute()
                                .top(px(3.))
                                .left(px(if advanced { 21. } else { 3. }))
                                .size(px(16.))
                                .rounded_full()
                                .bg(rgba(0xffffffff)),
                        )
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.advanced = !this.advanced;
                            let value = if this.advanced { "1" } else { "0" };
                            let _ = backend::config_set("advanced", value);
                            if let Some(page) = &this.window_manager {
                                let advanced = this.advanced;
                                page.update(cx, |page, cx| page.set_advanced(advanced, cx));
                            }
                            if let Some(page) = &this.animations {
                                let advanced = this.advanced;
                                page.update(cx, |page, cx| page.set_advanced(advanced, cx));
                            }
                            if let Some(page) = &this.layer_rules {
                                let advanced = this.advanced;
                                page.update(cx, |page, cx| page.set_advanced(advanced, cx));
                            }
                            cx.notify();
                        })),
                ),
        );
        rail
    }

    fn render_bar_studio(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let content = match &self.bar {
            None => div()
                .child(t("Select Bar Studio to load."))
                .text_color(rgba(0x9aa5ceff))
                .into_any(),
            Some(Err(err)) => div()
                .text_color(rgb(0xe06c75))
                .child(format!("shell.json unreadable: {err}"))
                .into_any(),
            Some(Ok(layout)) => {
                let lane_block = |title: &str, items: &[String]| {
                    let mut block = div().flex().flex_col().gap_1().child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0x7aa2f7))
                            .child(title.to_string()),
                    );
                    if items.is_empty() {
                        block = block.child(div().text_color(rgba(0x565f89ff)).child(t("(empty)")));
                    }
                    for item in items {
                        block = block.child(div().text_color(rgba(0xe6e9f0ff)).child(item.clone()));
                    }
                    block
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(lane_block("Left", &layout.left))
                    .child(lane_block("Center", &layout.center))
                    .child(lane_block("Right", &layout.right))
                    .into_any()
            }
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .p_6()
            .gap_4()
            .child(
                div()
                    .text_size(px(20.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(white())
                    .child(t("Bar Studio")),
            )
            .child(content)
            .child(
                div()
                    .id("open-bar-settings")
                    .w(px(240.))
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgba(0x7aa2f7ff))
                    .text_color(rgba(0x10131aff))
                    .on_click(cx.listener(|_this, _event, _window, _cx| {
                        backend::open_bar_settings();
                    }))
                    .child(t("Open QS Bar Settings")),
            )
            .into_any()
    }

    fn render_config(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let button = |label: &'static str,
                      id: &'static str,
                      cx: &mut Context<Self>,
                      action: fn(&mut Hub, &mut Context<Hub>)| {
            div()
                .id(id)
                .px_4()
                .py_2()
                .rounded_md()
                .cursor_pointer()
                .bg(rgba(0x7aa2f7ff))
                .text_color(rgba(0x10131aff))
                .on_click(cx.listener(move |this, _event, _window, cx| action(this, cx)))
                .child(label)
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .p_6()
            .gap_3()
            .child(
                div()
                    .text_size(px(20.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(white())
                    .child(t("Config (hub.toml)")),
            )
            .child(div().text_color(rgba(0x9aa5ceff)).child(t("Key")))
            .child(self.key_field.clone())
            .child(div().text_color(rgba(0x9aa5ceff)).child(t("Value")))
            .child(self.value_field.clone())
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(button("Get", "config-get", cx, Hub::config_get))
                    .child(button("Set", "config-set", cx, Hub::config_set)),
            )
            .child(
                div()
                    .text_color(rgba(0xe6e9f0ff))
                    .child(self.config_result.clone()),
            )
            .into_any()
    }

    fn render_status(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let displays = cx.displays().len();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .p_6()
            .gap_2()
            .child(
                div()
                    .text_size(px(20.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(white())
                    .child(t("Status")),
            )
            .child(
                div()
                    .text_color(rgba(0xe6e9f0ff))
                    .child(format!("displays: {displays}")),
            )
            .child(
                div()
                    .text_color(rgba(0xe6e9f0ff))
                    .child(self.status_line.clone()),
            )
            .child(
                div()
                    .text_color(rgba(0x9aa5ceff))
                    .child(t("ui: redku-hub-ui (GPUI 0.3.0)")),
            )
            .child(
                div()
                    .text_color(rgba(0x9aa5ceff))
                    .child(format!("backend: {}", backend::hub_bin())),
            )
            .into_any()
    }
}

impl Render for Hub {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.section {
            Section::Keybinds => Self::render_page(&self.keybinds_page),
            Section::BarStudio => self.render_bar_studio(cx).into_any(),
            Section::Config => self.render_config(cx).into_any(),
            Section::Status => self.render_status(cx).into_any(),
            Section::Global => Self::render_page(&self.global),
            Section::Desktop => Self::render_page(&self.desktop),
            Section::Session => Self::render_page(&self.session),
            Section::WindowRules => Self::render_page(&self.window_rules),
            Section::AppOverrides => Self::render_page(&self.app_overrides),
            Section::LayerRules => Self::render_page(&self.layer_rules),
            Section::WindowManager => Self::render_page(&self.window_manager),
            Section::Animations => Self::render_page(&self.animations),
            Section::Input => Self::render_page(&self.input),
            Section::Connections => Self::render_page(&self.connections),
            Section::Lockscreen => Self::render_page(&self.lockscreen),
            Section::Launcher => Self::render_page(&self.launcher),
            Section::Performance => Self::render_page(&self.performance),
            Section::Controls => Self::render_page(&self.controls),
            Section::Gpu => Self::render_page(&self.gpu),
            Section::Profile => Self::render_page(&self.profile),
            Section::Displays => Self::render_page(&self.displays),
        };
        div()
            .size_full()
            .flex()
            .bg(rgba(0x1a1d24ff))
            .text_color(rgba(0xe6e9f0ff))
            .child(self.render_sidebar(cx))
            .child(content)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HubCmd {
    Show,
    Hide,
    Quit,
}

type HubSlot = Rc<RefCell<Option<(AnyWindowHandle, gpui::WeakEntity<Hub>)>>>;

fn hub_sock_path() -> Option<std::path::PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(std::path::PathBuf::from(runtime).join("redku-hub-ui.sock"))
}

/// Socket listener thread (preload mode): one command per connection.
fn hub_socket_loop(tx: futures::channel::mpsc::UnboundedSender<HubCmd>) {
    let Some(path) = hub_sock_path() else {
        return;
    };
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = std::os::unix::net::UnixListener::bind(&path) else {
        return;
    };
    for conn in listener.incoming() {
        let Ok(conn) = conn else {
            continue;
        };
        use std::io::{BufRead, BufReader};
        let mut reader = BufReader::new(conn);
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            continue;
        }
        let cmd = match line.trim() {
            "show" => HubCmd::Show,
            "hide" => HubCmd::Hide,
            "quit" => HubCmd::Quit,
            _ => continue,
        };
        if tx.unbounded_send(cmd).is_err() {
            return;
        }
    }
}

fn open_hub_window(cx: &mut App, show: bool, slot: &HubSlot, preload: bool) {
    let bounds = Bounds::centered(None, size(px(1240.), px(880.)), cx);
    let slot2 = slot.clone();
    cx.open_window(
        WindowOptions {
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Redku Hub".into()),
                ..Default::default()
            }),
            focus: show,
            show,
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some("redku-hub-ui".to_string()),
            ..Default::default()
        },
        move |window, cx| {
            let handle = window.window_handle();
            if preload {
                let slot3 = slot2.clone();
                window.on_window_should_close(cx, move |_window, _cx| {
                    *slot3.borrow_mut() = None;
                    true
                });
            }
            let hub = cx.new(|cx| Hub::new(window, cx, preload, show));
            *slot2.borrow_mut() = Some((handle, hub.downgrade()));
            hub
        },
    )
    .detach_and_log_err(cx);
}

/// Preload mode: drain socket commands on a short timer and show,
/// hide, or quit without process exit. The window rule parks the
/// warm window on `special:hub` (a `show: false` toplevel still
/// maps on Wayland); the daemon summons/parks it with wm acts.
fn start_preload_loop(cx: &mut App, slot: HubSlot) {
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<HubCmd>();
    std::thread::spawn(move || hub_socket_loop(tx));
    cx.spawn(async move |cx| {
        use futures::StreamExt;
        while let Some(cmd) = rx.next().await {
            let slot = slot.clone();
            cx.update(|cx| match cmd {
                HubCmd::Show => {
                    let existing = slot.borrow().as_ref().map(|(h, w)| (*h, w.clone()));
                    match existing {
                        Some((handle, hub)) => {
                            let _ = hub.update(cx, |view, cx| view.set_visible(true, cx));
                            let _ = handle.update(cx, |_view, window, _cx| {
                                window.activate_window();
                            });
                        }
                        None => open_hub_window(cx, true, &slot, true),
                    }
                }
                HubCmd::Hide => {
                    if let Some((handle, hub)) =
                        slot.borrow().as_ref().map(|(h, w)| (*h, w.clone()))
                    {
                        let _ = hub.update(cx, |view, cx| view.set_visible(false, cx));
                        let _ = handle.update(cx, |_view, window, _cx| {
                            window.minimize_window();
                        });
                    }
                }
                HubCmd::Quit => cx.quit(),
            });
        }
    })
    .detach();
}

fn main() {
    let preload = std::env::args().any(|arg| arg == "--preload");
    application().run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("ctrl-q", Quit, None),
            KeyBinding::new("backspace", text_field::Backspace, None),
            KeyBinding::new("delete", text_field::Delete, None),
            KeyBinding::new("left", text_field::Left, None),
            KeyBinding::new("right", text_field::Right, None),
            KeyBinding::new("home", text_field::Home, None),
            KeyBinding::new("end", text_field::End, None),
            KeyBinding::new("ctrl-a", text_field::SelectAll, None),
            KeyBinding::new("enter", text_field::Submit, None),
            KeyBinding::new("cmd-a", text_field::SelectAll, None),
        ]);
        cx.on_action(|_: &Quit, cx: &mut App| cx.quit());
        if preload {
            cx.set_quit_mode(QuitMode::Explicit);
        }
        let slot: HubSlot = Rc::new(RefCell::new(None));
        open_hub_window(cx, !preload, &slot, preload);
        if preload {
            start_preload_loop(cx, slot);
        }
    });
}
