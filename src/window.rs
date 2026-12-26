//! The app's one window: the sidebar, the views it opens, and the ringing
//! view that covers them.

use super::*;
use cajole::draft::Drafts;
use std::cell::OnceCell;

/// State the UI process keeps for its whole life.
#[derive(Clone)]
pub struct Ui {
    pub path: PathBuf,
    pub vibration_available: Rc<Cell<bool>>,
    pub brightness_available: Rc<Cell<bool>>,
    /// Closed once the two values above are known.
    pub probed: async_channel::Receiver<()>,
    pub sounds: Rc<sounds_page::Sounds>,
    /// The open window. It is destroyed on close; the next open builds a new
    /// one.
    pub current: SharedCtx,
    pub refresh_list: RefreshFn,
    /// The background process is from before 0.2.1 and cannot be replaced.
    pub service_outdated: Rc<Cell<bool>>,
}

pub type SharedCtx = Rc<RefCell<Option<Ctx>>>;

/// What the window's pages need.
#[derive(Clone)]
pub struct Ctx {
    pub ui: Ui,
    pub window: adw::ApplicationWindow,
    /// Covers the alarm list only, so a toast never hides a form's buttons.
    pub toast_overlay: adw::ToastOverlay,
    pub shell: Rc<Shell>,
}

/// Name, sidebar label, and icon of each view.
const VIEWS: [(&str, &str, &str); 5] = [
    ("alarms", "Alarms", "alarm-symbolic"),
    ("sounds", "Manage Sounds", "music-note-outline-symbolic"),
    ("holiday", "Holiday Mode", "x-office-calendar-symbolic"),
    ("settings", "Settings", "emblem-system-symbolic"),
    ("about", "About", "help-about-symbolic"),
];

pub struct Shell {
    /// The views and the ringing view.
    root: gtk4::Stack,
    split: adw::OverlaySplitView,
    views: gtk4::Stack,
    sidebar: gtk4::ListBox,
    pub ring: Rc<ring_view::RingView>,
    /// Opened by an alarm, so the window closes again after it.
    opened_by_ring: Cell<bool>,
    unlock_watch: RefCell<Option<cajole::lock_watch::UnlockWatch>>,
    /// Unset until the views are first shown.
    alarms: OnceCell<alarms_page::AlarmsView>,
    pub holiday: RefCell<Option<Rc<holiday_page::HolidayState>>>,
    /// The drafts on disk; `None` until they have been restored.
    saved_drafts: RefCell<Option<Drafts>>,
    window: adw::ApplicationWindow,
}

impl Shell {
    pub fn refresh_alarms(&self) {
        if let Some(alarms) = self.alarms.get() {
            alarms.refresh();
        }
    }

    pub fn update_silent_banner(&self) {
        if let Some(alarms) = self.alarms.get() {
            alarms.update_silent_banner();
        }
    }

    fn view_name(&self) -> String {
        self.views.visible_child_name().map_or_else(|| "alarms".to_string(), Into::into)
    }

    /// Writes unsaved changes to disk, where the next window finds them.
    pub fn save_drafts(&self) {
        let holiday = self.holiday.borrow().as_ref().and_then(|holiday| holiday.draft());
        let mut saved = self.saved_drafts.borrow_mut();
        let Some(saved) = saved.as_mut() else { return };
        let drafts = Drafts {
            alarm: self.alarms.get().and_then(|alarms| alarms.form_draft()),
            holiday,
            view: Some(self.view_name()),
        };
        if drafts == *saved {
            return;
        }
        match drafts.save(drafts_path()) {
            Ok(()) => *saved = drafts,
            Err(err) => tracing::error!(%err, "failed to save drafts"),
        }
    }

    /// Closes the ringing view once nothing rings any more.
    pub fn ring_ended(&self) {
        self.unlock_watch.borrow_mut().take();
        if self.opened_by_ring.get() {
            self.window.close();
        } else {
            self.root.set_visible_child_full("main", gtk4::StackTransitionType::UnderDown);
        }
    }

    fn close_dialogs(&self) {
        while let Some(dialog) = self.window.visible_dialog() {
            dialog.force_close();
        }
    }
}

fn drafts_path() -> PathBuf {
    xdg_data_dir().join("cajole").join("drafts.json")
}

pub fn build_menu_button(ctx: &Ctx) -> gtk4::Button {
    let button = gtk4::Button::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text("Main Menu")
        .build();
    let split = ctx.shell.split.clone();
    button.connect_clicked(move |_| split.set_show_sidebar(!split.shows_sidebar()));
    button
}

/// A view's first page, with the menu button in its header.
pub fn root_page(ctx: &Ctx, title: &str, content: &impl IsA<gtk4::Widget>) -> adw::NavigationPage {
    let header = adw::HeaderBar::new();
    header.pack_start(&build_menu_button(ctx));
    let toolbar_view = adw::ToolbarView::builder().content(content).build();
    toolbar_view.add_top_bar(&header);
    adw::NavigationPage::builder().title(title).child(&toolbar_view).build()
}

/// How far the last row must scroll to clear the floating button.
pub const FLOATING_BUTTON_CLEARANCE: i32 = 92;

pub fn floating_add_button(tooltip: &str) -> gtk4::Button {
    gtk4::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(tooltip)
        .halign(gtk4::Align::End)
        .valign(gtk4::Align::End)
        .margin_end(18)
        .margin_bottom(18)
        .css_classes(["circular", "suggested-action", "cajole-floating-button"])
        .build()
}

/// Switches to a view. A view is rebuilt on each visit unless it holds
/// unsaved changes.
pub fn show_view(ctx: &Ctx, name: &str) {
    let shell = &ctx.shell;
    shell.split.set_show_sidebar(false);
    let old = shell.views.child_by_name(name);
    let leaving = shell.view_name() != name;
    let keep = match name {
        "alarms" => true,
        "holiday" => !leaving || shell.holiday.borrow().as_ref().is_some_and(|h| h.draft().is_some()),
        _ => !leaving,
    };
    if old.is_none() || !keep {
        if let Some(old) = old {
            shell.views.remove(&old);
        }
        let nav = match name {
            "holiday" => {
                let state = holiday_page::HolidayState::build(ctx, None);
                let nav = state.nav.clone();
                *shell.holiday.borrow_mut() = Some(state);
                nav
            }
            _ => {
                let nav = adw::NavigationView::new();
                nav.push(&match name {
                    "sounds" => sounds_page::build_sounds_page(ctx, Some(build_menu_button(ctx))),
                    "settings" => settings_page::build_settings_page(ctx),
                    _ => settings_page::build_about_page(ctx),
                });
                nav
            }
        };
        shell.views.add_named(&nav, Some(name));
    }
    shell.views.set_visible_child_name(name);
    let index = VIEWS.iter().position(|(view, ..)| *view == name).unwrap_or(0);
    shell.sidebar.select_row(shell.sidebar.row_at_index(index as i32).as_ref());
    shell.save_drafts();
}

/// Builds the window with nothing but the ringing view in it.
fn build_window(app: &adw::Application, ui: &Ui, opened_by_ring: bool) -> Ctx {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Cajole")
        .default_width(360)
        .default_height(640)
        .build();
    let ring = ring_view::RingView::new({
        let current = ui.current.clone();
        move || {
            let shell = current.borrow().as_ref().map(|ctx| ctx.shell.clone());
            if let Some(shell) = shell {
                shell.ring_ended();
            }
        }
    });
    let root = gtk4::Stack::new();
    root.add_named(&ring.widget, Some("ring"));
    window.set_content(Some(&root));

    let sidebar = gtk4::ListBox::builder().css_classes(["navigation-sidebar"]).build();
    let ctx = Ctx {
        ui: ui.clone(),
        window: window.clone(),
        toast_overlay: adw::ToastOverlay::new(),
        shell: Rc::new(Shell {
            root,
            split: adw::OverlaySplitView::builder()
                .collapsed(true)
                .show_sidebar(false)
                .enable_show_gesture(false)
                .max_sidebar_width(280.0)
                .build(),
            views: gtk4::Stack::builder()
                .transition_type(gtk4::StackTransitionType::Crossfade)
                .build(),
            sidebar,
            ring,
            opened_by_ring: Cell::new(opened_by_ring),
            unlock_watch: RefCell::default(),
            alarms: OnceCell::new(),
            holiday: RefCell::default(),
            saved_drafts: RefCell::default(),
            window: window.clone(),
        }),
    };

    // Phosh and GNOME Shell match a window to its launcher by this name, for
    // which GTK uses `UI_APP_ID`. GTK ignores a name set before the map.
    window.connect_map(|window| {
        if let Some(toplevel) = window.surface().and_downcast::<gdk4_wayland::WaylandToplevel>() {
            toplevel.set_application_id(APP_ID);
        }
    });
    window.connect_is_active_notify({
        let shell = ctx.shell.clone();
        move |window| {
            if !window.is_active() {
                shell.save_drafts();
            }
        }
    });
    window.connect_close_request({
        let current = ui.current.clone();
        let shell = ctx.shell.clone();
        move |_| {
            // Closing the window on a ringing alarm must never silence it for
            // good.
            for alarm_id in shell.ring.take_all() {
                Backend.ring_action("snooze-alarm", alarm_id);
            }
            shell.save_drafts();
            current.borrow_mut().take();
            release_freed_memory();
            glib::Propagation::Proceed
        }
    });
    *ui.current.borrow_mut() = Some(ctx.clone());
    ctx
}

/// Builds the sidebar and the Alarms view, unless they exist, and resumes any
/// drafts.
fn ensure_views(ctx: &Ctx) {
    let shell = &ctx.shell;
    if shell.alarms.get().is_some() {
        return;
    }
    for (_, label, icon) in VIEWS {
        let row = gtk4::Box::builder().spacing(12).build();
        row.append(&gtk4::Image::from_icon_name(icon));
        row.append(&gtk4::Label::new(Some(label)));
        shell.sidebar.append(&row);
    }
    shell.sidebar.connect_row_activated({
        let ctx = ctx.clone();
        move |_, row| {
            if let Some((name, ..)) = VIEWS.get(row.index() as usize) {
                show_view(&ctx, name);
            }
        }
    });
    let sidebar_view = adw::ToolbarView::builder()
        .content(&gtk4::ScrolledWindow::builder().child(&shell.sidebar).build())
        .build();
    sidebar_view.add_top_bar(
        &adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new("Cajole", ""))
            .show_end_title_buttons(false)
            .build(),
    );
    shell.split.set_sidebar(Some(&sidebar_view));
    shell.split.set_content(Some(&shell.views));
    shell.root.add_named(&shell.split, Some("main"));

    let show_view_action = gio::SimpleAction::new("show-view", Some(glib::VariantTy::STRING));
    show_view_action.connect_activate({
        let ctx = ctx.clone();
        move |_, parameter| {
            if let Some(name) = parameter.and_then(|v| v.get::<String>()) {
                show_view(&ctx, &name);
            }
        }
    });
    ctx.window.add_action(&show_view_action);

    ctx.toast_overlay.add_css_class("cajole-alarm-toasts");
    let alarms = alarms_page::AlarmsView::build(ctx);
    shell.views.add_named(&alarms.nav, Some("alarms"));
    let _ = shell.alarms.set(alarms);
    show_view(ctx, "alarms");
    maybe_prompt_for_autostart(ctx);

    glib::spawn_future_local({
        let ctx = ctx.clone();
        async move {
            // A resumed form shows only the rows this device supports.
            let _ = ctx.ui.probed.recv().await;
            restore_drafts(&ctx);
        }
    });
}

fn restore_drafts(ctx: &Ctx) {
    let shell = &ctx.shell;
    let drafts = Drafts::load(drafts_path());
    if let (Some(form), Some(alarms)) = (&drafts.alarm, shell.alarms.get()) {
        alarms.resume(ctx, form.clone());
    }
    if let Some(holiday) = &drafts.holiday {
        let state = holiday_page::HolidayState::build(ctx, Some(holiday.clone()));
        if let Some(old) = shell.views.child_by_name("holiday") {
            shell.views.remove(&old);
        }
        shell.views.add_named(&state.nav, Some("holiday"));
        *shell.holiday.borrow_mut() = Some(state);
    }
    let view = drafts.view.clone();
    let resume_holiday = drafts.holiday.is_some() && view.as_deref() == Some("holiday");
    *shell.saved_drafts.borrow_mut() = Some(drafts);
    if resume_holiday {
        show_view(ctx, "holiday");
    }
}

/// Presents the window, building it if it was closed.
pub fn open_main_window(app: &adw::Application, ui: &Ui) {
    let existing = ui.current.borrow().clone();
    let ctx = existing.unwrap_or_else(|| build_window(app, ui, false));
    // Asked for, so it stays open after a ringing alarm.
    ctx.shell.opened_by_ring.set(false);
    ensure_views(&ctx);
    if !ctx.shell.ring.is_ringing() {
        ctx.shell.root.set_visible_child_name("main");
    }
    ctx.window.present();
}

/// Shows the ringing view, in front of other apps where the compositor allows.
pub fn show_ring(app: &adw::Application, ui: &Ui, alarm_id: Uuid) {
    let label = AlarmStore::load(&ui.path)
        .ok()
        .and_then(|store| store.get(alarm_id).map(|alarm| alarm.label.clone()))
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| "Alarm".to_string());
    let existing = ui.current.borrow().clone();
    if let Some(ctx) = existing {
        ctx.shell.ring.add(alarm_id, label);
        ctx.shell.close_dialogs();
        if ctx.window.is_active() {
            ctx.shell.root.set_visible_child_full("ring", gtk4::StackTransitionType::OverUp);
        } else {
            ctx.shell.root.set_visible_child_full("ring", gtk4::StackTransitionType::None);
            bring_to_front(&ctx.window);
        }
    } else {
        let ctx = build_window(app, ui, true);
        ctx.shell.ring.add(alarm_id, label);
        ctx.window.present();
    }
    watch_unlock(ui);
    Backend.ring_ui_ready(alarm_id);
}

/// Hides and shows the window. A compositor may ignore a request to raise a
/// window from an app the person is not using, but puts a newly shown one on
/// top.
fn bring_to_front(window: &adw::ApplicationWindow) {
    window.set_visible(false);
    let window = window.clone();
    glib::timeout_add_local_once(std::time::Duration::from_millis(100), move || window.present());
}

/// Brings the ringing view forward on unlock if another window is on top.
fn watch_unlock(ui: &Ui) {
    let current = ui.current.clone();
    glib::spawn_future_local(async move {
        let on_unlocked = {
            let current = current.clone();
            move || {
                let current = current.clone();
                // Leaves the compositor time to focus the window by itself.
                glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
                    let ctx = current.borrow().clone();
                    if let Some(ctx) = ctx {
                        if ctx.shell.ring.is_ringing() && !ctx.window.is_active() {
                            bring_to_front(&ctx.window);
                        }
                    }
                });
            }
        };
        let watch = cajole::lock_watch::watch_unlock(on_unlocked).await;
        let ctx = current.borrow().clone();
        if let Some(ctx) = ctx {
            if ctx.shell.ring.is_ringing() {
                *ctx.shell.unlock_watch.borrow_mut() = watch;
            }
        }
    });
}

/// Returns the freed heap to the OS once the window's widgets are gone.
fn release_freed_memory() {
    #[cfg(target_env = "gnu")]
    glib::timeout_add_seconds_local_once(1, || {
        // SAFETY: takes no pointers; only returns free heap pages to the OS.
        unsafe { libc::malloc_trim(0) };
    });
}

/// Makes sure the background process is running, so opening the app still
/// starts alarms. A message to its bus name starts it through the `.service`
/// file as its own process; spawning it from here would tie it to this
/// process's sandbox, which ends when the UI exits.
fn ensure_background_running(service_outdated: Rc<Cell<bool>>, refresh_list: RefreshFn) {
    glib::MainContext::default().spawn_local(async move {
        let Ok(conn) = gio::bus_get_future(gio::BusType::Session).await else {
            return;
        };
        match running_service(&conn).await {
            RunningService::Usable => return,
            RunningService::Older => {
                activate_remote_action(APP_ID, HAND_OVER_ACTION, None);
                return;
            }
            RunningService::Unversioned => {
                service_outdated.set(true);
                refresh_list();
                return;
            }
            RunningService::Unknown => {}
        }
        let reply = conn
            .call_future(
                Some(APP_ID),
                &dbus_object_path(APP_ID),
                "org.freedesktop.DBus.Peer",
                "Ping",
                None,
                None,
                gio::DBusCallFlags::NONE,
                -1,
            )
            .await;
        if let Err(err) = reply {
            tracing::warn!(%err, "bus activation of the background process failed");
            spawn_self(&["--hidden"]);
        }
    });
}

enum RunningService {
    /// The same version, or newer than a window left over from before an update.
    Usable,
    Older,
    /// Too old to report a version, or to be replaced.
    Unversioned,
    /// Not running, or not answering.
    Unknown,
}

async fn running_service(conn: &gio::DBusConnection) -> RunningService {
    let reply = conn
        .call_future(
            Some(APP_ID),
            &dbus_object_path(APP_ID),
            "org.gtk.Actions",
            "DescribeAll",
            None,
            Some(glib::VariantTy::new("(a{s(bgav)})").expect("valid type string")),
            gio::DBusCallFlags::NO_AUTO_START,
            5_000,
        )
        .await;
    let Ok(reply) = reply else {
        return RunningService::Unknown;
    };
    let version = reply.child_value(0).iter().find_map(|entry| {
        (entry.child_value(0).str() == Some(VERSION_ACTION))
            .then(|| entry.child_value(1).child_value(2).iter().next())
            .flatten()
            .map(|state| state.as_variant().unwrap_or(state))
            .and_then(|state| state.get::<String>())
    });
    match version.as_deref() {
        Some(version) if cajole::handover::is_older(version, env!("CARGO_PKG_VERSION")) => {
            RunningService::Older
        }
        Some(_) => RunningService::Usable,
        None => RunningService::Unversioned,
    }
}

pub fn run_ui() -> glib::ExitCode {
    // Registers the bundled bytes (compiled by build.rs) under their resource
    // paths. Display-independent, so it runs here, unlike `add_resource_path`
    // below, which needs a Display and waits for the first command line.
    let resource_bytes = include_bytes!(concat!(env!("OUT_DIR"), "/cajole.gresource"));
    let resource = gio::Resource::from_data(&glib::Bytes::from_static(resource_bytes))
        .expect("failed to load bundled cajole.gresource — build.rs should have compiled this");
    gio::resources_register(&resource);

    // Older GTK takes the window's app ID from the program name.
    glib::set_prgname(Some(APP_ID));

    // A separate application ID from the background process, which owns
    // `APP_ID` on the bus. `build_window` gives the window `APP_ID`.
    let app = adw::Application::builder()
        .application_id(UI_APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    let ui: Rc<RefCell<Option<Ui>>> = Rc::new(RefCell::new(None));
    app.connect_command_line(move |app, command_line| {
        // Every launch ends up here, including later ones forwarded from
        // another process: `--ring <id>` for a ringing alarm, nothing for a
        // plain open.
        let args = command_line.arguments();
        let ring = args
            .iter()
            .position(|arg| arg == "--ring")
            .and_then(|i| args.get(i + 1))
            .and_then(|arg| arg.to_str())
            .and_then(|arg| Uuid::parse_str(arg).ok());

        if ui.borrow().is_none() {
            let core = build_ui_core(app);
            ensure_background_running(core.service_outdated.clone(), core.refresh_list.clone());
            *ui.borrow_mut() = Some(core);
        }
        let Some(ui) = ui.borrow().clone() else {
            return 1;
        };

        match ring {
            Some(alarm_id) => window::show_ring(app, &ui, alarm_id),
            None => window::open_main_window(app, &ui),
        }
        0
    });

    // The UI process has no hold: it exits when its last window closes.
    app.run()
}

/// Sets up what the UI process needs before any window: the actions the
/// background process calls, the capability probe, and the Silent banner
/// subscription.
fn build_ui_core(app: &adw::Application) -> Ui {
    install_time_picker_css();
    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::IconTheme::for_display(&display).add_resource_path("/net/dunevent/Cajole/icons");
    }
    let path = store_path();

    // Probed once, since both are properties of the session and hardware.
    // Defaults to `true` until the check completes: briefly showing a control
    // that does nothing is a smaller problem than hiding a working one, and
    // existing vibration or glow settings should not vanish while the check
    // runs.
    let vibration_available: Rc<Cell<bool>> = Rc::new(Cell::new(true));
    let brightness_available: Rc<Cell<bool>> = Rc::new(Cell::new(true));
    let (probing, probed) = async_channel::bounded::<()>(1);
    glib::MainContext::default().spawn_local({
        let vibration_available = vibration_available.clone();
        let brightness_available = brightness_available.clone();
        async move {
            let _probing = probing;
            if let Ok(conn) = gio::bus_get_future(gio::BusType::Session).await {
                vibration_available.set(cajole::feedback::vibration_available(&conn).await);
                brightness_available.set(cajole::display::brightness_available(&conn).await);
            }
        }
    });

    let current: SharedCtx = Rc::new(RefCell::new(None));
    let refresh_list: RefreshFn = {
        let current = current.clone();
        Rc::new(move || {
            let shell = current.borrow().as_ref().map(|ctx| ctx.shell.clone());
            if let Some(shell) = shell {
                shell.refresh_alarms();
            }
        })
    };

    // Called by the background process when alarms changed under the UI.
    let refresh_action = gio::SimpleAction::new("refresh", None);
    refresh_action.connect_activate({
        let refresh_list = refresh_list.clone();
        move |_, _| refresh_list()
    });
    app.add_action(&refresh_action);

    // Called by the background process when an alarm stopped ringing without
    // this UI's buttons: dismissed from the notification, or ran out.
    let close_ring_action = gio::SimpleAction::new("close-ring", Some(glib::VariantTy::STRING));
    close_ring_action.connect_activate({
        let current = current.clone();
        move |_, parameter| {
            let Some(alarm_id) = parameter
                .and_then(|v| v.get::<String>())
                .and_then(|s| Uuid::parse_str(&s).ok())
            else {
                return;
            };
            let ctx = current.borrow().clone();
            if let Some(ctx) = ctx {
                if ctx.shell.ring.remove(alarm_id) {
                    ctx.shell.ring_ended();
                }
            }
        }
    });
    app.add_action(&close_ring_action);

    glib::MainContext::default().spawn_local({
        let current = current.clone();
        async move {
            let Ok(conn) = gio::bus_get_future(gio::BusType::Session).await else {
                return;
            };
            // Subscribed for the app's lifetime.
            let _subscription = conn.signal_subscribe(
                Some("org.sigxcpu.Feedback"),
                Some("org.freedesktop.DBus.Properties"),
                Some("PropertiesChanged"),
                Some("/org/sigxcpu/Feedback"),
                None,
                gio::DBusSignalFlags::NONE,
                move |_, _, _, _, _, _| {
                    let shell = current.borrow().as_ref().map(|ctx| ctx.shell.clone());
                    if let Some(shell) = shell {
                        shell.update_silent_banner();
                    }
                },
            );
        }
    });

    Ui {
        path,
        vibration_available,
        brightness_available,
        probed,
        sounds: Rc::default(),
        current,
        refresh_list,
        service_outdated: Rc::default(),
    }
}

/// If Cajole is not set to start at login and the prompt was not dismissed
/// before, asks whether to turn that on, explaining what happens without it.
fn maybe_prompt_for_autostart(ctx: &Ctx) {
    let marker = autostart_prompt_marker_path();

    if cajole::autostart::is_enabled() {
        return;
    }
    if cajole::autostart::prompt_dismissed_at(&marker) {
        return;
    }

    let dialog = adw::AlertDialog::builder()
        .heading("Start Cajole Automatically?")
        .body(
            "Cajole needs to be running in the background for your alarms to go off. If it \
             isn't started automatically when you log in, you'll need to open Cajole \
             yourself once after every login — otherwise your alarms won't ring.",
        )
        .build();
    dialog.add_response("not-now", "Not Now");
    dialog.add_response("enable", "Turn On");
    dialog.set_response_appearance("enable", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("enable"));
    dialog.set_close_response("not-now");

    let shell = ctx.shell.clone();
    dialog.connect_response(None, move |_, response| match response {
        "enable" => {
            glib::spawn_future_local(async {
                if let Err(err) = cajole::autostart::enable().await {
                    tracing::error!(%err, "failed to enable autostart");
                }
            });
        }
        // Closed by an alarm, not answered.
        _ if shell.ring.is_ringing() => {}
        _ => {
            if let Err(err) = cajole::autostart::dismiss_prompt_at(&marker) {
                tracing::warn!(%err, "failed to record autostart prompt dismissal");
            }
        }
    });

    dialog.present(Some(&ctx.window));
}
