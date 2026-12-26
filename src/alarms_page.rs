//! The Alarms view: the list, and the form to add or edit one.

use super::*;
use alarm_form::{open_alarm_form, FormRequest, FormSlot};
use cajole::draft::FormDraft;
use cajole::holiday::HolidaySettings;

pub struct AlarmsView {
    pub nav: adw::NavigationView,
    form: FormSlot,
    refresh: RefreshFn,
    silent_banner: adw::Banner,
    path: PathBuf,
}

impl AlarmsView {
    pub fn build(ctx: &Ctx) -> Self {
        let nav = adw::NavigationView::new();
        let form = FormSlot::default();

        let list_box = gtk4::ListBox::builder()
            .valign(gtk4::Align::Start)
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        // Holiday-only alarms get their own card, hidden with its title when
        // empty.
        let holiday_list_box = gtk4::ListBox::builder()
            .valign(gtk4::Align::Start)
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let holiday_group = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .margin_top(18)
            .visible(false)
            .build();
        holiday_group.append(
            &gtk4::Label::builder()
                .label("Holiday Alarms")
                .halign(gtk4::Align::Start)
                .margin_bottom(6)
                .margin_start(6)
                .css_classes(["heading"])
                .build(),
        );
        holiday_group.append(&holiday_list_box);

        let list_column = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .margin_top(18)
            .margin_bottom(FLOATING_BUTTON_CLEARANCE)
            .margin_start(12)
            .margin_end(12)
            .build();
        list_column.append(&list_box);
        list_column.append(&holiday_group);
        let scrolled = gtk4::ScrolledWindow::builder()
            .child(&adw::Clamp::builder().child(&list_column).build())
            .vexpand(true)
            .build();
        let add_button = floating_add_button("Add an Alarm");
        let list_view = gtk4::Overlay::builder().child(&scrolled).build();
        list_view.add_overlay(&add_button);

        let empty_add_button = gtk4::Button::builder()
            .label("Add Alarm…")
            .halign(gtk4::Align::Center)
            .css_classes(["suggested-action", "pill"])
            .build();
        let empty_view = adw::StatusPage::builder()
            .icon_name("net.dunevent.Cajole-symbolic")
            .title("No Alarms")
            .child(&empty_add_button)
            .build();
        let stack = gtk4::Stack::new();
        stack.add_named(&empty_view, Some("empty"));
        stack.add_named(&list_view, Some("list"));

        let banner = |title: &str, button: &str, view: &str| {
            adw::Banner::builder()
                .title(title)
                .button_label(button)
                .action_name("win.show-view")
                .action_target(&view.to_variant())
                .build()
        };
        let holiday_banner = banner("Holiday Mode is active", "Manage", "holiday");
        // Never shown together with the one above: `upcoming_holiday` returns
        // `None` once the holiday is active.
        let upcoming_banner = banner("Holiday Mode starts soon", "Manage", "holiday");
        let silent_banner =
            banner("Vibration is off while the phone is in Silent mode", "Settings", "settings");

        let update_banner =
            adw::Banner::new("Log out and back in to finish updating Cajole");

        let header = adw::HeaderBar::new();
        header.pack_start(&window::build_menu_button(ctx));
        ctx.toast_overlay.set_child(Some(&stack));
        let toolbar_view = adw::ToolbarView::builder().content(&ctx.toast_overlay).build();
        toolbar_view.add_top_bar(&header);
        for banner in [&update_banner, &holiday_banner, &upcoming_banner, &silent_banner] {
            toolbar_view.add_top_bar(banner);
        }
        nav.push(&adw::NavigationPage::builder().title("Alarms").child(&toolbar_view).build());

        let open_form: Rc<dyn Fn(Option<Alarm>)> = Rc::new({
            let ctx = ctx.clone();
            let nav = nav.clone();
            let form = form.clone();
            move |existing| open_form(&ctx, &nav, &form, existing, None)
        });
        for button in [&add_button, &empty_add_button] {
            let open_form = open_form.clone();
            button.connect_clicked(move |_| open_form(None));
        }

        let refresh: RefreshFn = Rc::new({
            let ctx = ctx.clone();
            let silent_banner = silent_banner.clone();
            move || {
                for list in [&list_box, &holiday_list_box] {
                    while let Some(row) = list.row_at_index(0) {
                        list.remove(&row);
                    }
                }
                sweep_holidays(&ctx.ui.path);
                let use_12h = system_uses_12h_clock();
                let settings = HolidaySettings::load(holiday_path()).unwrap_or_default();
                let now = chrono::Local::now();
                let holiday_active = settings.is_active_on(now.date_naive());
                let alarms = match AlarmStore::load(&ctx.ui.path) {
                    Ok(store) => store.alarms().to_vec(),
                    Err(err) => {
                        tracing::error!(%err, "failed to load alarm store for display");
                        Vec::new()
                    }
                };
                // Holiday-only alarms appear only while Holiday Mode is active.
                for alarm in alarms.iter().filter(|alarm| holiday_active || !alarm.holiday_only) {
                    let row = build_alarm_row(
                        alarm,
                        use_12h,
                        holiday_active,
                        {
                            let ctx = ctx.clone();
                            let id = alarm.id;
                            move |enabled| toggle_alarm(&ctx, id, enabled)
                        },
                        {
                            let open_form = open_form.clone();
                            let alarm = alarm.clone();
                            move || open_form(Some(alarm.clone()))
                        },
                    );
                    if alarm.holiday_only { &holiday_list_box } else { &list_box }.append(&row);
                }
                let has_regular = list_box.row_at_index(0).is_some();
                let has_holiday = holiday_list_box.row_at_index(0).is_some();
                list_box.set_visible(has_regular);
                holiday_group.set_visible(has_holiday);
                stack.set_visible_child_name(if has_regular || has_holiday { "list" } else { "empty" });

                holiday_banner.set_revealed(holiday_active);
                let upcoming = cajole::holiday::upcoming_holiday(&alarms, &settings, now);
                if let Some(info) = &upcoming {
                    upcoming_banner.set_title(&cajole::holiday::format_upcoming_holiday_banner(info));
                }
                upcoming_banner.set_revealed(upcoming.is_some());
                silent_banner.set_revealed(silent_banner_needed(&ctx.ui.path));
                update_banner.set_revealed(ctx.ui.service_outdated.get());
            }
        });
        refresh();

        Self { nav, form, refresh, silent_banner, path: ctx.ui.path.clone() }
    }

    pub fn refresh(&self) {
        (self.refresh)();
    }

    pub fn update_silent_banner(&self) {
        self.silent_banner.set_revealed(silent_banner_needed(&self.path));
    }

    pub fn form_draft(&self) -> Option<FormDraft> {
        let collect = self.form.borrow().clone();
        collect.and_then(|collect| collect())
    }

    /// Reopens a form that was left with unsaved changes.
    pub fn resume(&self, ctx: &Ctx, draft: FormDraft) {
        if self.form.borrow().is_some() {
            return;
        }
        // Deleted since, so saving it adds it again.
        let is_new = AlarmStore::load(&self.path)
            .map_or(draft.is_new, |store| store.get(draft.alarm.id).is_none());
        self.nav.set_animate_transitions(false);
        open_form(ctx, &self.nav, &self.form, None, Some(FormDraft { is_new, ..draft }));
        self.nav.set_animate_transitions(true);
    }
}

fn open_form(
    ctx: &Ctx,
    nav: &adw::NavigationView,
    slot: &FormSlot,
    existing: Option<Alarm>,
    draft: Option<FormDraft>,
) {
    let holiday_only = existing
        .as_ref()
        .or(draft.as_ref().map(|draft| &draft.alarm))
        .is_some_and(|alarm| alarm.holiday_only);
    let holiday_bounds = holiday_only
        .then(|| HolidaySettings::load(holiday_path()).unwrap_or_default())
        .and_then(|settings| settings.start.zip(settings.end));
    open_alarm_form(
        ctx,
        nav,
        slot,
        FormRequest {
            existing,
            draft,
            holiday_bounds,
            on_save: Rc::new({
                let ctx = ctx.clone();
                move |alarm| save_alarm(&ctx, alarm)
            }),
            on_delete: Rc::new({
                let ctx = ctx.clone();
                move |id| {
                    match AlarmStore::load(&ctx.ui.path) {
                        Ok(mut store) => {
                            if let Err(err) = store.remove(id) {
                                tracing::warn!(%err, "failed to delete alarm");
                            }
                        }
                        Err(err) => tracing::error!(%err, "failed to load alarm store to delete alarm"),
                    }
                    Backend.request_reschedule();
                    (ctx.ui.refresh_list)();
                }
            }),
        },
    );
}

/// Keeps the state that is not in the form as it is on disk now: the alarm may
/// have rung or been toggled while the form was open.
pub fn with_current_state(edited: Alarm, current: &Alarm) -> Alarm {
    Alarm {
        enabled: current.enabled,
        snoozed_until: current.snoozed_until,
        skip_through: current.skip_through,
        holiday_excluded: current.holiday_excluded,
        ..edited
    }
}

fn save_alarm(ctx: &Ctx, alarm: Alarm) {
    match AlarmStore::load(&ctx.ui.path) {
        Ok(mut store) => {
            let alarm = match store.get(alarm.id) {
                Some(current) => with_current_state(alarm, current),
                None => alarm,
            };
            if let Err(err) = store.upsert(alarm.clone()) {
                tracing::error!(%err, "failed to save alarm");
            } else {
                Backend.alarm_changed(alarm.id);
                if let Some(next) = cajole::next_trigger(&alarm, chrono::Local::now()) {
                    let when = cajole::schedule::format_time_until(chrono::Local::now(), next);
                    ctx.toast_overlay
                        .add_toast(adw::Toast::new(&format!("Alarm set for {when} from now")));
                }
            }
        }
        Err(err) => tracing::error!(%err, "failed to load alarm store to save alarm"),
    }
    // Deferred: rebuilding the list in the same frame as the page change is
    // the suspected cause of a freeze seen on phone hardware.
    let refresh_list = ctx.ui.refresh_list.clone();
    glib::idle_add_local_once(move || refresh_list());
}

fn toggle_alarm(ctx: &Ctx, id: Uuid, enabled: bool) {
    if let Ok(mut store) = AlarmStore::load(&ctx.ui.path) {
        if let Some(current) = store.get(id) {
            let updated = Alarm { enabled, ..current.clone() };
            let stays_off = enabled
                && updated.holiday_excluded
                && HolidaySettings::load(holiday_path())
                    .unwrap_or_default()
                    .is_active_on(chrono::Local::now().date_naive());
            if let Err(err) = store.upsert(updated) {
                tracing::error!(%err, "failed to toggle alarm enabled state");
            } else if stays_off {
                ctx.toast_overlay
                    .add_toast(adw::Toast::new("Enabled, but it stays off until Holiday Mode ends"));
            }
        }
    }
    Backend.request_reschedule();
    (ctx.ui.refresh_list)();
}

/// Builds one alarm row: a three-line layout (label, time, repeat summary),
/// status badges, and an inline enable switch.
pub fn build_alarm_row(
    alarm: &Alarm,
    use_12h: bool,
    holiday_active: bool,
    on_toggle: impl Fn(bool) + 'static,
    on_open: impl Fn() + 'static,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder().activatable(true).build();
    // Suspended by Holiday Mode: dimmed and labeled, separate from the enable
    // switch. Always `false` for a `holiday_only` alarm, since nothing sets
    // `holiday_excluded` on one.
    let suspended = alarm.holiday_excluded && holiday_active;
    if suspended {
        row.add_css_class("dim-label");
    }

    // Custom three-line layout in place of ActionRow's title/subtitle, as in
    // GNOME Clocks' alarm row: an optional bold name, the time as the large
    // dominant element, then the repeat summary in small dim text.
    let content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .valign(gtk4::Align::Center)
        .spacing(2)
        .margin_top(8)
        .margin_bottom(8)
        .build();
    if !alarm.label.trim().is_empty() {
        let title_label = gtk4::Label::builder()
            .label(&alarm.label)
            .halign(gtk4::Align::Start)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        content.append(&title_label);
    }
    let time_label = gtk4::Label::builder()
        .label(
            alarm
                .time
                .format(if use_12h { "%l:%M %p" } else { "%H:%M" })
                .to_string(),
        )
        .halign(gtk4::Align::Start)
        .css_classes(["cajole-alarm-time"])
        .build();
    content.append(&time_label);
    let repeat_label = gtk4::Label::builder()
        .label(if suspended {
            format!("{}, off during Holiday Mode", repeat_summary(&alarm.repeat))
        } else {
            repeat_summary(&alarm.repeat)
        })
        .halign(gtk4::Align::Start)
        .css_classes(["dim-label", "caption"])
        .build();
    content.append(&repeat_label);
    row.add_prefix(&content);

    // Status badges showing what the alarm will do without opening it: whether
    // it has a tone (not "(None)") and which parts of Gentle Wake are in play.
    // Vibration and glow reflect their own toggles; Gentle Wake mode only
    // decides whether an enabled one ramps or holds constant.
    let has_sound = alarm.play_sound && alarm.sound_file.is_some();
    let has_vibration = alarm.vibration_enabled;
    let has_glow = alarm.glow_enabled;
    // The Gentle Mode badge needs an effect behind it: vibration and glow
    // stand on their own, but volume ramping needs a sound. "Enabled with
    // nothing else on" and "only sound on, with no sound chosen" leave Gentle
    // Mode nothing to do.
    let gentle_mode_meaningful =
        alarm.gentle_wake_enabled && (has_vibration || has_glow || has_sound);
    let badges = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .valign(gtk4::Align::Center)
        .build();
    let add_badge = |icon_name: &str, tooltip: &str| {
        let icon = gtk4::Image::from_icon_name(icon_name);
        icon.set_tooltip_text(Some(tooltip));
        icon.add_css_class("dim-label");
        badges.append(&icon);
    };
    if gentle_mode_meaningful {
        add_badge("sentiment-satisfied-symbolic", "Gentle Mode");
    }
    if has_sound {
        add_badge("music-note-outline-symbolic", "Alarm tone set");
    }
    if has_vibration {
        add_badge("phone-vibrate-symbolic", "Vibration");
    }
    if has_glow {
        add_badge("image-adjust-brightness-symbolic", "Screen glow");
    }
    // No sound, vibration, or glow: a plain warning icon, without the error
    // styling of the edit form's "(None)" row, flagging that the alarm has
    // nothing to wake anyone with.
    if !has_sound && !has_vibration && !has_glow {
        add_badge(
            "dialog-warning-symbolic",
            "No sound, vibration, or glow set — this alarm won't wake you",
        );
    }
    row.add_suffix(&badges);

    // Inline enable switch, as in GNOME Clocks' alarm row, so a person can
    // toggle it without opening the edit screen.
    let enabled_switch = gtk4::Switch::builder()
        .active(alarm.enabled)
        .valign(gtk4::Align::Center)
        .tooltip_text("Enable Alarm")
        .build();
    row.add_suffix(&enabled_switch);

    enabled_switch.connect_state_set(move |_, enabled| {
        on_toggle(enabled);
        glib::Propagation::Proceed
    });
    row.connect_activated(move |_| on_open());
    row
}

/// Whether an enabled alarm vibrates, the Silent override is off, and
/// feedbackd is in the Silent profile.
fn silent_banner_needed(alarms_path: &std::path::Path) -> bool {
    if cajole::settings::AppSettings::load(settings_path())
        .unwrap_or_default()
        .vibrate_in_silent
    {
        return false;
    }
    let any_vibrating = AlarmStore::load(alarms_path)
        .map(|store| store.alarms().iter().any(|a| a.enabled && a.vibration_enabled))
        .unwrap_or(false);
    if !any_vibrating {
        return false;
    }
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return false;
    };
    cajole::silent_override::current_profile(&conn).as_deref() == Some("silent")
}
