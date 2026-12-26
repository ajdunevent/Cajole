use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use cajole::model::{Alarm, OutputMode, RepeatDays, VibrationPattern};
use cajole::scheduler::{self, RingingMap, SharedTracker};
use cajole::{AlarmStore, TriggerTracker};
use chrono::{Datelike, NaiveDate, NaiveTime, Timelike, Weekday};
use uuid::Uuid;

mod alarm_form;
mod alarms_page;
mod holiday_page;
mod ring_view;
mod settings_page;
mod sounds_page;
mod window;

use window::{floating_add_button, Ctx, FLOATING_BUTTON_CLEARANCE};

const APP_ID: &str = cajole::APP_ID;

type RefreshFn = Rc<dyn Fn()>;

/// Asks the scheduler to recheck and reschedule its wake timer, after anything
/// that could change when it is next needed (an alarm saved, toggled, deleted,
/// or dismissed early). Does nothing before the `SchedulerHandle` exists,
/// which avoids unwrapping an `Option` at every call site.
fn request_reschedule(scheduler_handle_cell: &Rc<RefCell<Option<scheduler::SchedulerHandle>>>) {
    let Some(handle) = scheduler_handle_cell.borrow().clone() else {
        return;
    };
    glib::MainContext::default().spawn_local(async move {
        scheduler::check_and_reschedule(&handle).await;
    });
}

/// Where alarms live on disk: `~/.local/share/cajole/alarms.json`, per the XDG
/// convention for application state (`~/.config` is for hand-edited settings).
fn store_path() -> PathBuf {
    let base = xdg_data_dir();
    base.join("cajole").join("alarms.json")
}

fn xdg_data_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    std::path::Path::new(&home).join(".local").join("share")
}

fn sound_library_path() -> PathBuf {
    xdg_data_dir().join("cajole").join("sounds.json")
}

fn settings_path() -> PathBuf {
    xdg_data_dir().join("cajole").join("settings.json")
}

fn holiday_path() -> PathBuf {
    xdg_data_dir().join("cajole").join("holiday.json")
}

/// Where custom sounds are copied when added, in the app's directory so
/// moving, renaming, or deleting the original cannot break an alarm.
fn custom_sounds_dir() -> PathBuf {
    xdg_data_dir().join("cajole").join("sounds")
}

/// Where downloaded default sounds are cached, separate from
/// `custom_sounds_dir` so "Reset Defaults" and per-entry removal can delete
/// from it without touching a person's own sounds.
fn downloaded_sounds_dir() -> PathBuf {
    xdg_data_dir().join("cajole").join("sounds").join("downloaded")
}

/// Plays `path` through the default audio output with `paplay` (shipped with
/// `pactl`, already required for `SinkControl`; it decodes FLAC and Ogg Vorbis
/// through libsndfile).
///
/// Not routed through feedbackd/`fbcli`, whose theme-event override does not
/// consistently honor `--sound-file`, and not handed to whatever app the
/// desktop associates with audio files.
///
/// Returns the running subprocess so the caller can kill it before starting
/// the next preview.
fn play_sound_preview(path: &str) -> anyhow::Result<gio::Subprocess> {
    gio::Subprocess::newv(
        &[std::ffi::OsStr::new("paplay"), std::ffi::OsStr::new(path)],
        gio::SubprocessFlags::STDOUT_SILENCE | gio::SubprocessFlags::STDERR_SILENCE,
    )
    .map_err(|err| anyhow::anyhow!("failed to spawn paplay: {err}"))
}

/// Where the "not now" answer to the autostart prompt is remembered, so it is
/// not asked on every launch.
fn autostart_prompt_marker_path() -> PathBuf {
    xdg_data_dir()
        .join("cajole")
        .join("autostart_prompt_dismissed")
}

/// Stateful action holding the background process's version. Missing before
/// 0.2.1.
const VERSION_ACTION: &str = "version";
const HAND_OVER_ACTION: &str = "hand-over";

const UI_APP_ID: &str = "net.dunevent.Cajole.Ui";

fn dbus_object_path(app_id: &str) -> String {
    format!("/{}", app_id.replace('.', "/"))
}

/// Activates a GAction in the other Cajole process and does not wait.
/// `NO_AUTO_START` makes "not running" a quiet error instead of a launch.
fn activate_remote_action(
    app_id: &'static str,
    action: &'static str,
    parameter: Option<glib::Variant>,
) {
    // Held until the call finishes: the UI process exits when its last window
    // closes, which can be before the call is sent.
    let hold = gio::Application::default().map(|app| app.hold());
    glib::MainContext::default().spawn_local(async move {
        let _hold = hold;
        let Ok(conn) = gio::bus_get_future(gio::BusType::Session).await else {
            return;
        };
        let parameters: Vec<glib::Variant> = parameter.into_iter().collect();
        let call = (action, parameters, HashMap::<String, glib::Variant>::new()).to_variant();
        if let Err(err) = conn
            .call_future(
                Some(app_id),
                &dbus_object_path(app_id),
                "org.gtk.Actions",
                "Activate",
                Some(&call),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                -1,
            )
            .await
        {
            tracing::debug!(%err, action, "remote action not delivered");
        }
    });
}

/// Starts another copy of this binary, which keeps running after this process
/// exits.
fn spawn_self(args: &[&str]) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut argv: Vec<&std::ffi::OsStr> = vec![exe.as_os_str()];
    argv.extend(args.iter().map(std::ffi::OsStr::new));
    if let Err(err) = gio::Subprocess::newv(&argv, gio::SubprocessFlags::NONE) {
        tracing::warn!(%err, "failed to start {args:?}");
    }
}

/// Shows the main window, or the ringing view for `ring`, in the UI process.
fn launch_ui(ring: Option<Uuid>) {
    match ring {
        Some(id) => spawn_self(&["--ring", &id.to_string()]),
        None => spawn_self(&[]),
    }
}

/// The UI process's way to reach the scheduler in the background process.
#[derive(Clone)]
struct Backend;

impl Backend {
    /// Re-runs the schedule check after an alarm was saved, toggled, or deleted.
    fn request_reschedule(&self) {
        activate_remote_action(APP_ID, "check-schedule", None);
    }

    /// As `request_reschedule`, and drops the alarm's cached next trigger,
    /// which a changed time or repeat would not otherwise replace.
    fn alarm_changed(&self, alarm_id: Uuid) {
        activate_remote_action(APP_ID, "alarm-changed", Some(alarm_id.to_string().to_variant()));
    }

    /// Asks whether the alarm is still ringing; if not, the background process
    /// tells the UI to close its ringing view.
    fn ring_ui_ready(&self, alarm_id: Uuid) {
        activate_remote_action(APP_ID, "ring-ui-ready", Some(alarm_id.to_string().to_variant()));
    }

    /// Snoozes or dismisses a ringing alarm; `action` is `snooze-alarm` or
    /// `dismiss-alarm`.
    fn ring_action(&self, action: &'static str, alarm_id: Uuid) {
        activate_remote_action(APP_ID, action, Some(alarm_id.to_string().to_variant()));
    }
}

fn main() -> glib::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("cajole=info")),
        )
        .init();

    // `--hidden`: the background process, started at login by the autostart
    // entry. It runs the scheduler and the alarm notifications and never
    // creates a window, so it never loads the graphics driver. Anything else
    // is the UI process.
    if std::env::args().any(|arg| arg == "--hidden") {
        run_background()
    } else {
        window::run_ui()
    }
}

fn run_background() -> glib::ExitCode {
    // Plain GApplication: no GTK, no display connection.
    let app = gio::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::ALLOW_REPLACEMENT)
        .build();
    // Added before the app registers, so a window never sees a service that is
    // still starting as one too old to have a version.
    app.add_action(&gio::SimpleAction::new_stateful(
        VERSION_ACTION,
        None,
        &env!("CARGO_PKG_VERSION").to_variant(),
    ));
    let started = Rc::new(Cell::new(false));
    app.connect_activate(move |app| {
        // A second launch is forwarded here over D-Bus; only the first
        // builds anything or takes the hold.
        if started.replace(true) {
            return;
        }
        // Keeps the app alive with no window; releases on drop, so it is
        // forgotten.
        std::mem::forget(app.hold());

        // A previous run killed mid-alarm can leave automatic brightness off.
        cajole::auto_brightness::restore_pending();

        build_background(app);
    });

    // GApplication rejects unknown options such as `--hidden`.
    let args: Vec<String> = std::env::args()
        .enumerate()
        .filter(|(i, arg)| *i == 0 || arg == "--gapplication-replace")
        .map(|(_, arg)| arg)
        .collect();
    app.run_with_args(&args)
}

/// Holiday housekeeping that a list refresh also does.
fn sweep_holidays(path: &std::path::Path) {
    let settings = cajole::holiday::HolidaySettings::load(holiday_path()).unwrap_or_default();
    if let Ok(mut store) = AlarmStore::load(path) {
        if let Err(err) = cajole::holiday::sweep(&mut store, &settings, chrono::Local::now()) {
            tracing::warn!(%err, "holiday housekeeping failed");
        }
    }
}

/// Builds the scheduler, the alarm notification actions, and the wake-timer
/// hook, none of which need a window.
fn build_background(app: &gio::Application) {
    let path = store_path();

    let ringing: RingingMap = Rc::new(RefCell::new(HashMap::new()));
    // Filled in once the `SchedulerHandle` is built below, so actions defined
    // before that point can still ask for a reschedule through
    // `request_reschedule`, which handles the unset case.
    let scheduler_handle_cell: Rc<RefCell<Option<scheduler::SchedulerHandle>>> =
        Rc::new(RefCell::new(None));
    let tracker: SharedTracker = Rc::new(RefCell::new(TriggerTracker::new()));

    // After anything the open UI should show: holiday housekeeping, then a
    // reload request to the UI process, if one is running.
    let after_change: RefreshFn = {
        let path = path.clone();
        Rc::new(move || {
            sweep_holidays(&path);
            activate_remote_action(UI_APP_ID, "refresh", None);
        })
    };

    // These two are the alarm's controls, registered on the application so
    // they work from a notification's action buttons, including on the lock
    // screen with no window open (see `SchedulerEvent::Ringing` below, where
    // the notification is sent). Both call [`handle_alarm_dismissed`] and
    // [`handle_alarm_snoozed`], which the ringing view also calls.
    let dismiss_alarm_action = gio::SimpleAction::new("dismiss-alarm", Some(glib::VariantTy::STRING));
    dismiss_alarm_action.connect_activate({
        let app = app.clone();
        let path = path.clone();
        let ringing = ringing.clone();
        let after_change = after_change.clone();
        let scheduler_handle_cell = scheduler_handle_cell.clone();
        move |_, parameter| {
            let Some(id_str) = parameter.and_then(|v| v.get::<String>()) else {
                return;
            };
            let Ok(alarm_id) = Uuid::parse_str(&id_str) else {
                return;
            };
            let app = app.clone();
            let path = path.clone();
            let ringing = ringing.clone();
                let after_change = after_change.clone();
            let scheduler_handle = scheduler_handle_cell.borrow().clone();
            glib::MainContext::default().spawn_local(async move {
                handle_alarm_dismissed(
                    &app,
                    &path,
                    &ringing,
                    &after_change,
                    scheduler_handle,
                    alarm_id,
                )
                .await;
            });
        }
    });
    app.add_action(&dismiss_alarm_action);

    let snooze_alarm_action = gio::SimpleAction::new("snooze-alarm", Some(glib::VariantTy::STRING));
    snooze_alarm_action.connect_activate({
        let app = app.clone();
        let path = path.clone();
        let ringing = ringing.clone();
        let tracker = tracker.clone();
        let after_change = after_change.clone();
        let scheduler_handle_cell = scheduler_handle_cell.clone();
        move |_, parameter| {
            let Some(id_str) = parameter.and_then(|v| v.get::<String>()) else {
                return;
            };
            let Ok(alarm_id) = Uuid::parse_str(&id_str) else {
                return;
            };
            let app = app.clone();
            let path = path.clone();
            let ringing = ringing.clone();
            let tracker = tracker.clone();
                let after_change = after_change.clone();
            let scheduler_handle = scheduler_handle_cell.borrow().clone();
            glib::MainContext::default().spawn_local(async move {
                handle_alarm_snoozed(
                    &app,
                    &path,
                    &ringing,
                    &tracker,
                    &after_change,
                    scheduler_handle,
                    alarm_id,
                )
                .await;
            });
        }
    });
    app.add_action(&snooze_alarm_action);

    // Dismissing an alarm before it rings differs from dismissing a ringing
    // one: there is no `RingSession` to stop and nothing on screen to close. A
    // one-time alarm is turned off, as after it rings; a repeating alarm skips
    // today's occurrence through `Alarm::skip_through` (a date, because a
    // stored target time reverted time edits for that occurrence; see that
    // field).
    let dismiss_early_action =
        gio::SimpleAction::new("dismiss-alarm-early", Some(glib::VariantTy::STRING));
    dismiss_early_action.connect_activate({
        let app = app.clone();
        let path = path.clone();
        let tracker = tracker.clone();
        let after_change = after_change.clone();
        let scheduler_handle_cell = scheduler_handle_cell.clone();
        move |_, parameter| {
            let Some(id_str) = parameter.and_then(|v| v.get::<String>()) else {
                return;
            };
            let Ok(alarm_id) = Uuid::parse_str(&id_str) else {
                return;
            };
            let app = app.clone();
            let path = path.clone();
            let tracker = tracker.clone();
            let after_change = after_change.clone();
            let scheduler_handle_cell = scheduler_handle_cell.clone();
            glib::MainContext::default().spawn_local(async move {
                app.withdraw_notification(&format!("upcoming-{alarm_id}"));
                if let Ok(mut store) = AlarmStore::load(&path) {
                    if let Some(alarm) = store.get(alarm_id) {
                        let mut updated = alarm.clone();
                        if updated.repeat.is_empty() {
                            updated.enabled = false;
                        } else {
                            updated.skip_through = Some(chrono::Local::now().date_naive());
                        }
                        if let Err(err) = store.upsert(updated) {
                            tracing::warn!(%err, "failed to dismiss alarm early");
                        }
                        // Without this, the poll loop's cached next trigger
                        // stays at the skipped time until something
                        // invalidates it, since `sync` computes a value only
                        // for alarms it is not tracking. Same as
                        // `scheduler::snooze`'s `forget` call.
                        tracker.borrow_mut().forget(alarm_id);
                    }
                }
                request_reschedule(&scheduler_handle_cell);
                after_change();
            });
        }
    });
    app.add_action(&dismiss_early_action);


    // Starts the scheduler: one check immediately, then an infrequent fallback
    // poll. The primary wake mechanism is a `systemd --user` timer rescheduled
    // whenever the next needed time could change (see
    // `scheduler::SchedulerHandle`). No second thread or channel.
    //
    // Verifying and rescheduling the wake timer at startup is alarm
    // correctness, so it is first in line for the main loop.
    let last_status = Rc::new(RefCell::new(String::new()));
    let handover_cell: Rc<RefCell<Option<Rc<cajole::handover::Handover>>>> = Rc::default();
    let scheduler_handle = {
        let app = app.clone();
        let after_change = after_change.clone();
        let last_status = last_status.clone();
        let handover_cell = handover_cell.clone();
        scheduler::SchedulerHandle::new(path.clone(), ringing.clone(), tracker.clone(), move |event| {
            let on_ringing_app = &app;
            let on_ringing_after_change = &after_change;
            match event {
                scheduler::SchedulerEvent::Ringing { alarm_id, label } => {
                    // Clears a still-showing "upcoming" prompt for this alarm
                    // immediately instead of waiting for the next poll, which
                    // would also clear it. Withdrawing an already-gone
                    // notification is a no-op.
                    on_ringing_app.withdraw_notification(&format!("upcoming-{alarm_id}"));

                    // This is the alarm's always-working UI: notification
                    // actions run as app-level GActions with no window, so
                    // they work from the lock screen, as GNOME Clocks rings on
                    // Phosh. The `.desktop` file under `data/` must be
                    // installed (see `data/README.md`), or GNOME Shell silently
                    // drops the notification.
                    let title = if label.trim().is_empty() { "Alarm" } else { &label };
                    let notification = gio::Notification::new(title);
                    notification.set_body(Some("Ringing — snooze or dismiss below."));
                    notification.set_priority(gio::NotificationPriority::Urgent);
                    // Tapping the notification body opens the app. Forcing
                    // focus without user interaction is blocked by Wayland's
                    // focus-stealing prevention.
                    notification.set_default_action("app.open");
                    let id_variant = alarm_id.to_string().to_variant();
                    notification.add_button_with_target_value(
                        "Snooze",
                        "app.snooze-alarm",
                        Some(&id_variant),
                    );
                    notification.add_button_with_target_value(
                        "Dismiss",
                        "app.dismiss-alarm",
                        Some(&id_variant),
                    );
                    on_ringing_app.send_notification(Some(&alarm_id.to_string()), &notification);

                    // The ringing view lives in the UI process, so the GL driver is
                    // never loaded here. A locked phone relies on the notification.
                    launch_ui(Some(alarm_id));
                }
                scheduler::SchedulerEvent::AutoStopped { alarm_id } => {
                    on_ringing_app.withdraw_notification(&alarm_id.to_string());
                    activate_remote_action(UI_APP_ID, "close-ring", Some(alarm_id.to_string().to_variant()));
                    on_ringing_after_change();
                }
                scheduler::SchedulerEvent::NextAlarm(next) => {
                    let now = chrono::Local::now();
                    let message = cajole::schedule::next_alarm_message(
                        next.as_ref().map(|(label, at)| (label.as_str(), *at)),
                        now,
                        system_uses_12h_clock(),
                    );
                    if *last_status.borrow() != message {
                        cajole::sandbox::set_background_status(&message);
                        *last_status.borrow_mut() = message;
                    }
                    // Deferred until the check that sent this event is over.
                    let handover = handover_cell.borrow().clone();
                    if let Some(handover) = handover {
                        glib::idle_add_local_once(move || handover.retry());
                    }
                }
                scheduler::SchedulerEvent::UpcomingAlarmCleared { alarm_id } => {
                    on_ringing_app.withdraw_notification(&format!("upcoming-{alarm_id}"));
                }
                scheduler::SchedulerEvent::UpcomingAlarm { alarm_id, label, next_trigger } => {
                    let title = if label.trim().is_empty() { "Upcoming Alarm".to_string() } else { label };
                    // An absolute time, not "X minutes from now", which goes
                    // stale while the notification sits unread. AOSP's
                    // DeskClock uses the formatted time for the same reason.
                    let use_12h = system_uses_12h_clock();
                    let when = next_trigger
                        .format(if use_12h { "%l:%M %p" } else { "%H:%M" })
                        .to_string();
                    let when = when.trim_start();
                    let notification = gio::Notification::new(&title);
                    notification.set_body(Some(&format!("Scheduled for {when}.")));
                    notification.set_priority(gio::NotificationPriority::Normal);
                    let id_variant = alarm_id.to_string().to_variant();
                    notification.add_button_with_target_value(
                        "Dismiss Early",
                        "app.dismiss-alarm-early",
                        Some(&id_variant),
                    );
                    // A different notification id from the "ringing" one this
                    // alarm will get later: this one can be ignored and left
                    // to expire, the ringing one cannot, and a shared id could
                    // let one replace the other.
                    on_ringing_app.send_notification(
                        Some(&format!("upcoming-{alarm_id}")),
                        &notification,
                    );
                }
            }
        })
    };
    *scheduler_handle_cell.borrow_mut() = Some(scheduler_handle.clone());

    let handover = cajole::handover::Handover::new(scheduler_handle.clone());
    *handover_cell.borrow_mut() = Some(handover.clone());
    // Requested by a window from a newer version.
    let hand_over_action = gio::SimpleAction::new(HAND_OVER_ACTION, None);
    hand_over_action.connect_activate(move |_, _| handover.request());
    app.add_action(&hand_over_action);

    // Registered on the app, not tied to a window: the systemd wake timer's
    // command pokes it (`gdbus call ... org.gtk.Actions.Activate
    // check-schedule`), and anything else can force a recheck. Takes no
    // parameters; the check reads the alarm store fresh.
    let check_schedule_action = gio::SimpleAction::new("check-schedule", None);
    check_schedule_action.connect_activate({
        let scheduler_handle = scheduler_handle.clone();
        move |_, _| {
            let scheduler_handle = scheduler_handle.clone();
            glib::MainContext::default().spawn_local(async move {
                scheduler::check_and_reschedule(&scheduler_handle).await;
            });
        }
    });
    app.add_action(&check_schedule_action);

    glib::MainContext::default().spawn_local({
        let scheduler_handle = scheduler_handle.clone();
        async move {
            scheduler::run(scheduler_handle).await;
        }
    });


    // The UI edited an alarm: its cached next trigger is stale.
    let alarm_changed_action = gio::SimpleAction::new("alarm-changed", Some(glib::VariantTy::STRING));
    alarm_changed_action.connect_activate({
        let tracker = tracker.clone();
        let scheduler_handle_cell = scheduler_handle_cell.clone();
        move |_, parameter| {
            let Some(alarm_id) = parameter
                .and_then(|v| v.get::<String>())
                .and_then(|s| Uuid::parse_str(&s).ok())
            else {
                return;
            };
            tracker.borrow_mut().forget(alarm_id);
            request_reschedule(&scheduler_handle_cell);
        }
    });
    app.add_action(&alarm_changed_action);

    // A just-started ringing view missed any "close-ring" sent before it was
    // up, so it asks whether the alarm is still ringing.
    let ring_ui_ready_action = gio::SimpleAction::new("ring-ui-ready", Some(glib::VariantTy::STRING));
    ring_ui_ready_action.connect_activate({
        let ringing = ringing.clone();
        move |_, parameter| {
            let Some(alarm_id) = parameter
                .and_then(|v| v.get::<String>())
                .and_then(|s| Uuid::parse_str(&s).ok())
            else {
                return;
            };
            if !ringing.borrow().contains_key(&alarm_id) {
                activate_remote_action(UI_APP_ID, "close-ring", Some(alarm_id.to_string().to_variant()));
            }
        }
    });
    app.add_action(&ring_ui_ready_action);

    // Tapping a notification's body opens the app, on the ringing view if an
    // alarm still rings.
    let open_action = gio::SimpleAction::new("open", None);
    open_action.connect_activate({
        let ringing = ringing.clone();
        move |_, _| {
            let alarm_id = ringing.borrow().keys().next().copied();
            launch_ui(alarm_id);
        }
    });
    app.add_action(&open_action);
}

/// Handles an alarm being dismissed, from the ringing view's Dismiss button or
/// a notification's Dismiss action.
async fn handle_alarm_dismissed(
    app: &gio::Application,
    store_path: &std::path::Path,
    ringing: &RingingMap,
    after_change: &RefreshFn,
    scheduler_handle: Option<scheduler::SchedulerHandle>,
    alarm_id: Uuid,
) {
    app.withdraw_notification(&alarm_id.to_string());
    scheduler::dismiss(store_path, ringing, alarm_id).await;
    if let Some(handle) = scheduler_handle {
        scheduler::check_and_reschedule(&handle).await;
    }
    activate_remote_action(UI_APP_ID, "close-ring", Some(alarm_id.to_string().to_variant()));
    after_change();
}

/// Handles an alarm being snoozed, from the ringing view's Snooze button or a
/// notification's Snooze action.
async fn handle_alarm_snoozed(
    app: &gio::Application,
    store_path: &std::path::Path,
    ringing: &RingingMap,
    tracker: &SharedTracker,
    after_change: &RefreshFn,
    scheduler_handle: Option<scheduler::SchedulerHandle>,
    alarm_id: Uuid,
) {
    app.withdraw_notification(&alarm_id.to_string());
    scheduler::snooze(store_path, ringing, tracker, alarm_id).await;
    if let Some(handle) = scheduler_handle {
        scheduler::check_and_reschedule(&handle).await;
    }
    activate_remote_action(UI_APP_ID, "close-ring", Some(alarm_id.to_string().to_variant()));
    after_change();
}

/// Whether the desktop uses a 12-hour clock, from
/// `org.gnome.desktop.interface` `clock-format`, which the shell and other
/// GNOME apps honor. In a Flatpak the value comes from the Settings portal,
/// since GSettings returns the runtime default. The schema comes from
/// `gsettings-desktop-schemas`, present on GNOME and Phosh but not guaranteed
/// elsewhere; a missing schema falls back to 24h, because `gio::Settings::new`
/// aborts the process for a missing schema, so `SettingsSchemaSource` is
/// checked first.
fn system_uses_12h_clock() -> bool {
    if cajole::sandbox::is_flatpak() {
        if let Some(format) =
            cajole::sandbox::read_portal_setting("org.gnome.desktop.interface", "clock-format")
        {
            return format == "12h";
        }
    }
    let Some(source) = gio::SettingsSchemaSource::default() else {
        return false;
    };
    if source
        .lookup("org.gnome.desktop.interface", true)
        .is_none()
    {
        return false;
    }
    let settings = gio::Settings::new("org.gnome.desktop.interface");
    settings.string("clock-format") == "12h"
}

/// Converts a 24-hour `hour` (0-23) to what a spin row displays: unchanged in
/// 24h mode, or 1-12 in 12h mode (0 and 12 both display as 12).
fn display_hour(hour: u32, use_12h: bool) -> u32 {
    if !use_12h {
        return hour;
    }
    let h12 = hour % 12;
    if h12 == 0 {
        12
    } else {
        h12
    }
}

/// The inverse of [`display_hour`]: given the spin row's value (1-12 in 12h
/// mode, 0-23 in 24h mode) and, in 12h mode, whether PM is selected, computes
/// the 24-hour hour stored on the `Alarm`.
fn hour_24_from_form(displayed_hour: u32, is_pm: bool, use_12h: bool) -> u32 {
    if !use_12h {
        return displayed_hour;
    }
    match (displayed_hour, is_pm) {
        (12, false) => 0,  // 12 AM -> 00:xx
        (12, true) => 12,  // 12 PM -> 12:xx
        (h, false) => h,   // 1-11 AM -> 1-11
        (h, true) => h + 12, // 1-11 PM -> 13-23
    }
}

/// glibc's `_NL_TIME_FIRST_WEEKDAY` langinfo item. The `libc` crate does not
/// expose it (a glibc-internal locale extension), so the value comes from
/// glibc's macro `_NL_ITEM(LC_TIME, 104)` = 131176, checked by compiling a C
/// program against the system headers. A runtime check returned Sunday, Monday,
/// and Saturday for `en_US.UTF-8`, `de_DE.UTF-8`, and `ar_EG.UTF-8`.
const NL_TIME_FIRST_WEEKDAY: libc::c_int = 131176;

/// The effective first day of the week: the GNOME override if set, else the
/// locale default. Callers use this; [`locale_first_weekday`] and
/// [`gsettings_week_start_override`] are its building blocks.
fn first_weekday() -> Weekday {
    gsettings_week_start_override().unwrap_or_else(locale_first_weekday)
}

/// A user-set first day of the week from GNOME's `org.gnome.desktop.calendar`
/// `week-start-day` key (the Settings app's control), which takes precedence
/// over the locale. In a Flatpak it is read through the Settings portal. The
/// key is new, so the schema and key are checked before use. Any value that is
/// not a day name (including the unset default) means no override and falls
/// through to the locale value.
fn gsettings_week_start_override() -> Option<Weekday> {
    let day = if cajole::sandbox::is_flatpak() {
        cajole::sandbox::read_portal_setting("org.gnome.desktop.calendar", "week-start-day")
    } else {
        None
    };
    if let Some(day) = day {
        return weekday_from_name(&day);
    }
    let source = gio::SettingsSchemaSource::default()?;
    let schema = source.lookup("org.gnome.desktop.calendar", true)?;
    if !schema.has_key("week-start-day") {
        return None;
    }
    let settings = gio::Settings::new("org.gnome.desktop.calendar");
    weekday_from_name(settings.string("week-start-day").as_str())
}

/// Any value that is not a day name, such as the unset `default`, is no override.
fn weekday_from_name(name: &str) -> Option<Weekday> {
    match name.to_lowercase().as_str() {
        "monday" => Some(Weekday::Mon),
        "tuesday" => Some(Weekday::Tue),
        "wednesday" => Some(Weekday::Wed),
        "thursday" => Some(Weekday::Thu),
        "friday" => Some(Weekday::Fri),
        "saturday" => Some(Weekday::Sat),
        "sunday" => Some(Weekday::Sun),
        _ => None,
    }
}

/// The locale's first day of the week from glibc's `_NL_TIME_FIRST_WEEKDAY`
/// (as `GtkCalendar` does): a 1-7 index into the Sunday-based `DAY_1..DAY_7`
/// sequence (`1` = Sunday, `2` = Monday, ...). Out-of-range values fall back
/// to Monday (ISO 8601) instead of panicking.
fn locale_first_weekday() -> Weekday {
    // SAFETY: `nl_langinfo` returns a pointer into static glibc locale data;
    // one byte is read and the pointer is not kept.
    let value = unsafe {
        let ptr = libc::nl_langinfo(NL_TIME_FIRST_WEEKDAY);
        if ptr.is_null() {
            return Weekday::Mon;
        }
        *(ptr as *const u8)
    };
    match value {
        1 => Weekday::Sun,
        2 => Weekday::Mon,
        3 => Weekday::Tue,
        4 => Weekday::Wed,
        5 => Weekday::Thu,
        6 => Weekday::Fri,
        7 => Weekday::Sat,
        _ => Weekday::Mon,
    }
}

/// The seven weekdays in order starting from `first`. Pure (unlike
/// [`locale_first_weekday`]), so the rotation can be unit-tested without a
/// specific locale installed.
fn week_order_from(first: Weekday) -> [Weekday; 7] {
    let mut days = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ];
    let offset = days.iter().position(|d| *d == first).unwrap_or(0);
    days.rotate_left(offset);
    days
}

fn day_abbreviation(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "Mon",
        Weekday::Tue => "Tue",
        Weekday::Wed => "Wed",
        Weekday::Thu => "Thu",
        Weekday::Fri => "Fri",
        Weekday::Sat => "Sat",
        Weekday::Sun => "Sun",
    }
}

fn repeat_summary(repeat: &RepeatDays) -> String {
    if repeat.is_empty() {
        return "Once".to_string();
    }
    if *repeat == RepeatDays::EVERY_DAY {
        return "Every day".to_string();
    }
    if *repeat == RepeatDays::WEEKDAYS {
        return "Weekdays".to_string();
    }
    if *repeat == RepeatDays::WEEKENDS {
        return "Weekends".to_string();
    }
    week_order_from(first_weekday())
        .into_iter()
        .filter(|day| repeat.contains(*day))
        .map(day_abbreviation)
        .collect::<Vec<_>>()
        .join(", ")
}

struct DayToggles {
    container: gtk4::Box,
    buttons: Vec<(Weekday, gtk4::ToggleButton)>,
}

fn build_day_toggles(selected: RepeatDays) -> DayToggles {
    let days = [
        (Weekday::Mon, "M"),
        (Weekday::Tue, "T"),
        (Weekday::Wed, "W"),
        (Weekday::Thu, "T"),
        (Weekday::Fri, "F"),
        (Weekday::Sat, "S"),
        (Weekday::Sun, "S"),
    ];

    let container = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .halign(gtk4::Align::Center)
        .margin_top(6)
        .margin_bottom(6)
        .build();

    let buttons: Vec<(Weekday, gtk4::ToggleButton)> = days
        .into_iter()
        .map(|(day, label)| {
            let button = gtk4::ToggleButton::builder()
                .label(label)
                .active(selected.contains(day))
                .css_classes(["circular"])
                .tooltip_text(format!("{day}"))
                .build();
            container.append(&button);
            (day, button)
        })
        .collect();

    DayToggles { container, buttons }
}

fn collect_repeat_days(toggles: &DayToggles) -> RepeatDays {
    let mut repeat = RepeatDays::NONE;
    for (day, button) in &toggles.buttons {
        if button.is_active() {
            repeat.insert(*day);
        }
    }
    repeat
}

/// A port of GNOME Clocks' `AmPmToggleButton`: one button that swaps between
/// "AM" and "PM" on click, with no popup to open. Matching that interaction is
/// the point.
struct AmPmToggle {
    button: gtk4::Button,
    is_pm: Rc<std::cell::Cell<bool>>,
}

impl AmPmToggle {
    fn new(initially_pm: bool) -> Self {
        let am_label = gtk4::Label::new(Some("AM"));
        let pm_label = gtk4::Label::new(Some("PM"));
        let stack = gtk4::Stack::new();
        stack.add_child(&am_label);
        stack.add_child(&pm_label);

        let button = gtk4::Button::builder()
            .child(&stack)
            .css_classes(["cajole-ampm-toggle"])
            .valign(gtk4::Align::Center)
            .halign(gtk4::Align::Center)
            .build();

        let is_pm = Rc::new(std::cell::Cell::new(initially_pm));
        stack.set_visible_child(if initially_pm { &pm_label } else { &am_label });

        button.connect_clicked({
            let is_pm = is_pm.clone();
            let stack = stack.clone();
            let am_label = am_label.clone();
            let pm_label = pm_label.clone();
            move |_| {
                let new_value = !is_pm.get();
                is_pm.set(new_value);
                stack.set_visible_child(if new_value { &pm_label } else { &am_label });
            }
        });

        AmPmToggle { button, is_pm }
    }

    fn is_pm(&self) -> bool {
        self.is_pm.get()
    }
}

/// Formats a `GtkSpinButton`'s text with a leading zero (`"7"` -> `"07"`), as
/// GNOME Clocks' `show_leading_zeros` does, via the spin button's `output`
/// signal.
fn connect_leading_zeros(spin: &gtk4::SpinButton) {
    spin.connect_output(|spin| {
        spin.set_text(&format!("{:02}", spin.value() as i32));
        glib::Propagation::Stop
    });
}

/// Numeric on-screen keyboard instead of the alphanumeric one, for a duration
/// or percentage `AdwSpinRow` (the alarm's time picker, a bare
/// `GtkSpinButton`, gets it already). `input-purpose` is a property of
/// `GtkText`, and neither `AdwSpinRow` nor the `GtkSpinButton` it wraps
/// exposes it: `set_property` on either panics with "property not found".
/// Reaching the `GtkText` takes two `GtkEditable::delegate()` levels: the row
/// delegates to its `GtkSpinButton`, which delegates to its `GtkText`.
fn set_spin_row_numeric_input(row: &adw::SpinRow) {
    let row_editable: &gtk4::Editable = row.upcast_ref();
    let Some(spin_delegate) = row_editable.delegate() else {
        return;
    };
    let Ok(spin_editable) = spin_delegate.dynamic_cast::<gtk4::Editable>() else {
        return;
    };
    let Some(text_delegate) = spin_editable.delegate() else {
        return;
    };
    text_delegate.set_property("input-purpose", gtk4::InputPurpose::Digits);
}

/// Builds the Clocks-style time picker: two vertical `GtkSpinButton`s (the
/// +/number/- layout) joined by a colon, with an [`AmPmToggle`] appended when
/// `use_12h`. Returns the container and handles to read the values on save.
struct TimePicker {
    container: gtk4::Box,
    hour: gtk4::SpinButton,
    minute: gtk4::SpinButton,
    am_pm: Option<AmPmToggle>,
}

fn build_time_picker(base_time: NaiveTime, use_12h: bool) -> TimePicker {
    let hour_adjustment = gtk4::Adjustment::new(
        display_hour(base_time.hour(), use_12h) as f64,
        if use_12h { 1.0 } else { 0.0 },
        if use_12h { 12.0 } else { 23.0 },
        1.0,
        10.0,
        0.0,
    );
    let hour = gtk4::SpinButton::builder()
        .adjustment(&hour_adjustment)
        .orientation(gtk4::Orientation::Vertical)
        .numeric(true)
        .wrap(true)
        .xalign(0.5)
        .width_request(60)
        .tooltip_text("Hour")
        .css_classes(["cajole-alarm-setup-time"])
        .build();
    connect_leading_zeros(&hour);

    let minute_adjustment =
        gtk4::Adjustment::new(base_time.minute() as f64, 0.0, 59.0, 1.0, 10.0, 0.0);
    let minute = gtk4::SpinButton::builder()
        .adjustment(&minute_adjustment)
        .orientation(gtk4::Orientation::Vertical)
        .numeric(true)
        .wrap(true)
        .xalign(0.5)
        .width_request(60)
        .tooltip_text("Minute")
        .css_classes(["cajole-alarm-setup-time"])
        .build();
    connect_leading_zeros(&minute);

    let colon = gtk4::Label::builder()
        .label("\u{2236}") // U+2236 RATIO, the exact glyph Clocks itself uses
        .css_classes(["cajole-alarm-setup-time"])
        .build();

    let container = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .halign(gtk4::Align::Center)
        .margin_top(6)
        .margin_bottom(12)
        .build();
    // Forced left-to-right regardless of UI direction: this is an [hour] :
    // [minute] display, and RTL would read minute-then-hour. Clocks does the
    // same.
    container.set_direction(gtk4::TextDirection::Ltr);
    container.append(&hour);
    container.append(&colon);
    container.append(&minute);

    let am_pm = if use_12h {
        let toggle = AmPmToggle::new(base_time.hour() >= 12);
        container.append(&toggle.button);
        Some(toggle)
    } else {
        None
    };

    TimePicker {
        container,
        hour,
        minute,
        am_pm,
    }
}

/// Stylesheet mirroring GNOME Clocks' `.clocks-alarm-setup-time`,
/// `.clocks-ampm-toggle-button`, and `.alarm-time` classes, so the ported
/// widgets are as prominent as the originals.
const APP_CSS: &str = "
.cajole-alarm-setup-time { font-size: 32pt; }
spinbutton.cajole-alarm-setup-time { min-width: 84px; }
spinbutton.cajole-alarm-setup-time > button { min-height: 28px; border-left-width: 0; -gtk-icon-size: 24px; }
.cajole-ampm-toggle { font-size: 18pt; }
.cajole-alarm-time { font-size: 2.5em; font-weight: 300; }
.cajole-ring-button { min-height: 68px; font-size: 16pt; }
.cajole-floating-button { min-width: 56px; min-height: 56px; -gtk-icon-size: 22px; box-shadow: 0 1px 3px alpha(black, 0.3), 0 4px 14px alpha(black, 0.25); }
.cajole-alarm-toasts > toast { margin-bottom: 86px; }
.cajole-child-row { background-image: image(alpha(@card_shade_color, 0.5)); }
.cajole-child-row box.title { margin-left: 16px; }
";

fn install_time_picker_css() {
    let provider = gtk4::CssProvider::new();
    provider.load_from_data(APP_CSS);
    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        // Default for a bare or headless session with no icon theme set, where
        // symbolic icon lookups (including the empty-state icon) would fail. A
        // normal GNOME or Phosh session has a theme.
        if gtk4::IconTheme::for_display(&display).theme_name().is_empty() {
            gtk4::IconTheme::for_display(&display).set_theme_name(Some("Adwaita"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekday_names_map_and_default_is_no_override() {
        assert_eq!(weekday_from_name("Monday"), Some(Weekday::Mon));
        assert_eq!(weekday_from_name("sunday"), Some(Weekday::Sun));
        assert_eq!(weekday_from_name("default"), None);
        assert_eq!(weekday_from_name(""), None);
    }

    #[test]
    fn display_hour_passes_through_unchanged_in_24h_mode() {
        assert_eq!(display_hour(0, false), 0);
        assert_eq!(display_hour(13, false), 13);
        assert_eq!(display_hour(23, false), 23);
    }

    #[test]
    fn display_hour_converts_midnight_and_noon_to_twelve_in_12h_mode() {
        assert_eq!(display_hour(0, true), 12); // 00:xx -> 12 AM
        assert_eq!(display_hour(12, true), 12); // 12:xx -> 12 PM
    }

    #[test]
    fn display_hour_converts_ordinary_hours_in_12h_mode() {
        assert_eq!(display_hour(1, true), 1);
        assert_eq!(display_hour(13, true), 1);
        assert_eq!(display_hour(23, true), 11);
        assert_eq!(display_hour(11, true), 11);
    }

    #[test]
    fn hour_24_from_form_passes_through_unchanged_in_24h_mode() {
        assert_eq!(hour_24_from_form(0, false, false), 0);
        assert_eq!(hour_24_from_form(23, true, false), 23); // is_pm ignored in 24h mode
    }

    #[test]
    fn hour_24_from_form_handles_twelve_am_and_twelve_pm_correctly() {
        // 12 AM is midnight (hour 0), not 12; 12 PM is noon (hour 12), not 0
        // or 24.
        assert_eq!(hour_24_from_form(12, false, true), 0);
        assert_eq!(hour_24_from_form(12, true, true), 12);
    }

    #[test]
    fn hour_24_from_form_handles_ordinary_hours() {
        assert_eq!(hour_24_from_form(1, false, true), 1);
        assert_eq!(hour_24_from_form(1, true, true), 13);
        assert_eq!(hour_24_from_form(11, false, true), 11);
        assert_eq!(hour_24_from_form(11, true, true), 23);
    }

    #[test]
    fn display_hour_and_hour_24_from_form_round_trip_for_every_hour() {
        // Round trip: for every 24h hour, converting to a 12h display value
        // and back reproduces the original.
        for hour in 0..24u32 {
            let is_pm = hour >= 12;
            let displayed = display_hour(hour, true);
            let recovered = hour_24_from_form(displayed, is_pm, true);
            assert_eq!(recovered, hour, "round trip failed for hour {hour}");
        }
    }

    #[test]
    fn week_order_from_monday_is_the_standard_order() {
        assert_eq!(
            week_order_from(Weekday::Mon),
            [
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
                Weekday::Sat,
                Weekday::Sun,
            ]
        );
    }

    #[test]
    fn week_order_from_sunday_wraps_correctly() {
        assert_eq!(
            week_order_from(Weekday::Sun),
            [
                Weekday::Sun,
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
                Weekday::Sat,
            ]
        );
    }

    #[test]
    fn week_order_from_saturday_wraps_correctly() {
        assert_eq!(
            week_order_from(Weekday::Sat),
            [
                Weekday::Sat,
                Weekday::Sun,
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
            ]
        );
    }

    #[test]
    fn repeat_summary_orders_days_by_the_given_first_weekday() {
        let mut repeat = RepeatDays::NONE;
        repeat.insert(Weekday::Wed);
        repeat.insert(Weekday::Fri);
        repeat.insert(Weekday::Sun);
        // Verifies the rotation `repeat_summary` uses puts Sunday first when
        // the locale does.
        let order = week_order_from(Weekday::Sun);
        let expected: Vec<_> = order
            .into_iter()
            .filter(|d| repeat.contains(*d))
            .map(day_abbreviation)
            .collect();
        assert_eq!(expected, vec!["Sun", "Wed", "Fri"]);
    }
}
