//! The add/edit alarm form, a page pushed onto a view.

use super::*;
use cajole::draft::FormDraft;

/// Returns the open form's unsaved changes, or `None` when there are none.
pub type FormSlot = Rc<RefCell<Option<Rc<dyn Fn() -> Option<FormDraft>>>>>;

pub struct FormRequest {
    /// `None` for a new alarm.
    pub existing: Option<Alarm>,
    /// Unsaved changes to resume, in place of `existing`.
    pub draft: Option<FormDraft>,
    /// Set for a holiday alarm. Weekdays absent from the range are disabled,
    /// since selecting one would leave the alarm nothing to ring for.
    pub holiday_bounds: Option<(NaiveDate, NaiveDate)>,
    pub on_save: Rc<dyn Fn(Alarm)>,
    pub on_delete: Rc<dyn Fn(Uuid)>,
}

/// Pushes the form onto `nav`. Only Cancel discards its changes, so the page
/// has no Back button or gesture.
pub fn open_alarm_form(ctx: &Ctx, nav: &adw::NavigationView, slot: &FormSlot, request: FormRequest) {
    let FormRequest { existing, draft, holiday_bounds, on_save, on_delete } = request;
    let resumed = draft.is_some();
    let is_new = draft.as_ref().map_or(existing.is_none(), |draft| draft.is_new);
    let is_blank = is_new && !resumed;
    let base = draft
        .map(|draft| draft.alarm)
        .or(existing)
        .unwrap_or_else(|| Alarm::new("", NaiveTime::from_hms_opt(7, 0, 0).unwrap()));
    let alarm_id = base.id;
    let vibration_available = ctx.ui.vibration_available.clone();
    let brightness_available = ctx.ui.brightness_available.clone();
    let toast_overlay = adw::ToastOverlay::new();

    let label_row = adw::EntryRow::builder()
        .title("Label")
        .text(base.label.clone())
        .build();

    let use_12h = system_uses_12h_clock();
    let time_picker = build_time_picker(base.time, use_12h);

    let day_toggles = build_day_toggles(base.repeat);

    // A day absent from the holiday window would create a `holiday_only` alarm
    // with nothing to ring for, so it is disabled up front. At most 7 days are
    // checked, which covers every weekday.
    if let Some((start, end)) = holiday_bounds {
        let mut present = RepeatDays::NONE;
        let mut day = start;
        for _ in 0..7 {
            if day > end {
                break;
            }
            present.insert(day.weekday());
            day = day.succ_opt().unwrap_or(day);
        }
        for (weekday, button) in &day_toggles.buttons {
            if !present.contains(*weekday) {
                button.set_active(false);
                button.set_sensitive(false);
            }
        }
    }

    let holiday_banner = holiday_bounds.map(|_| {
        adw::Banner::builder()
            .title("Holiday Alarms are deleted once Holiday Mode ends")
            .revealed(true)
            .build()
    });

    // The time picker and day toggles are plain `gtk4::Box` widgets, not
    // `AdwActionRow`-style rows. `AdwPreferencesGroup` does not render them
    // when mixed with rows in one group, though each renders as a group's only
    // child. Each stays in its own headerless group; the continuous-list look
    // comes from zero spacing on the body.
    let time_group = adw::PreferencesGroup::builder().build();
    time_group.add(&time_picker.container);
    let repeat_group = adw::PreferencesGroup::builder().build();
    repeat_group.add(&day_toggles.container);

    let general_group = adw::PreferencesGroup::builder().build();
    general_group.add(&label_row);

    let alarm_duration_row = adw::SpinRow::builder()
        .title("Alarm duration")
        .subtitle("Minutes")
        .adjustment(&gtk4::Adjustment::new(
            base.alarm_duration_minutes as f64,
            1.0,
            60.0,
            1.0,
            5.0,
            0.0,
        ))
        .build();
    set_spin_row_numeric_input(&alarm_duration_row);
    general_group.add(&alarm_duration_row);

    // Gentle Wake mode. Orthogonal to which of sound, vibration, and glow are
    // enabled: it only controls whether an enabled one ramps (start percent to
    // end percent over the duration) or holds one constant level while the
    // alarm rings. The duration row stays because ramping needs it, and is
    // hidden with everything else when the mode is off.
    let gentle_wake_enabled_row = adw::SwitchRow::builder()
        .title("Gentle wake mode")
        .active(base.gentle_wake_enabled)
        .build();
    general_group.add(&gentle_wake_enabled_row);
    let gentle_wake_duration_row = adw::SpinRow::builder()
        .title("Ramp duration")
        .subtitle("Seconds")
        .adjustment(&gtk4::Adjustment::new(
            base.gentle_wake_duration_secs as f64,
            1.0,
            600.0,
            1.0,
            10.0,
            0.0,
        ))
        .build();
    set_spin_row_numeric_input(&gentle_wake_duration_row);
    general_group.add(&gentle_wake_duration_row);

    // Play sound
    let play_sound_row = adw::SwitchRow::builder()
        .title("Play sound")
        .active(base.play_sound)
        .build();

    // The picker offers only sounds that have a local file ready to play. The
    // gear button next to it adds, downloads, or removes entries.
    let sound_paths: Rc<RefCell<Vec<Option<String>>>> = Rc::new(RefCell::new(Vec::new()));
    let sound_row = adw::ComboRow::builder().title("Sound").build();

    // A Play/Stop toggle, like the sound page's. Built before
    // `update_sound_warning` so that function can also control this button's
    // sensitivity alongside the warning icon and `.error` style, without a
    // second "is (None) selected" handler.
    let alarm_form_playing: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let alarm_form_previewing: Rc<RefCell<Option<gio::Subprocess>>> = Rc::new(RefCell::new(None));
    let preview_button = gtk4::Button::builder()
        .icon_name("media-playback-start-symbolic")
        .valign(gtk4::Align::Center)
        .tooltip_text("Preview")
        .css_classes(["flat"])
        .build();
    sound_row.add_suffix(&preview_button);

    // Flags "(None)" on the row itself: a warning glyph plus the row's
    // `.error` style (red; `.warning` is amber), updated live as the selection
    // changes. The preview button is disabled in that state, since there is
    // nothing to preview.
    //
    // The glyph is part of the title string because `title` on
    // `AdwActionRow`/`AdwComboRow` is a plain string with no slot for a widget
    // inline with the text. Prefix and suffix widgets land before the title
    // column or after the value, and a prefix icon reads as before the label.
    // The cost is a Unicode glyph instead of a themed symbolic icon.
    const SOUND_WARNING_GLYPH: &str = " \u{26a0}";
    let update_sound_warning = {
        let sound_row = sound_row.clone();
        let preview_button = preview_button.clone();
        move || {
            let is_none = sound_row.selected() == 0;
            sound_row.set_title(&if is_none {
                format!("Sound{SOUND_WARNING_GLYPH}")
            } else {
                "Sound".to_string()
            });
            if is_none {
                sound_row.add_css_class("error");
            } else {
                sound_row.remove_css_class("error");
            }
            preview_button.set_sensitive(!is_none);
        }
    };
    sound_row.connect_selected_notify({
        let update_sound_warning = update_sound_warning.clone();
        move |_| update_sound_warning()
    });

    let refresh_sound_model = {
        let sound_paths = sound_paths.clone();
        let sound_row = sound_row.clone();
        move || {
            // The current selection is captured before rebuilding, by resolved
            // file path (not index, since the model's order can change).
            // Swapping a `GtkStringList` model resets the row's selected index
            // to 0, which would otherwise reset the form's sound to "(None)"
            // whenever a sound changes.
            let currently_selected = sound_paths
                .borrow()
                .get(sound_row.selected() as usize)
                .cloned()
                .flatten();

            // "(None)" is always the first option: an explicit choice for an
            // alarm that rings without sound (vibration, glow, or notification
            // only).
            let mut labels: Vec<String> = vec!["(None)".to_string()];
            let mut paths: Vec<Option<String>> = vec![None];
            if let Ok(library) = cajole::sound_library::SoundLibrary::load(sound_library_path()) {
                for entry in library.sorted_visible_entries().into_iter().filter(|e| e.file_path.is_some()) {
                    labels.push(entry.label.clone());
                    paths.push(entry.file_path.clone());
                }
            }
            let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let model = gtk4::StringList::new(&label_refs);
            sound_row.set_model(Some(&model));

            // Updated before `set_selected` so the `selected-notify` handlers
            // (warning icon, preview button) see the new paths, not the
            // pre-rebuild ones.
            let restored_index = paths.iter().position(|p| *p == currently_selected).unwrap_or(0);
            *sound_paths.borrow_mut() = paths;
            sound_row.set_selected(restored_index as u32);
        }
    };
    refresh_sound_model();
    // A new alarm gets a random sound from those available instead of
    // "(None)". There is no single-sound special case, since a random pick
    // from one entry returns that entry. An existing alarm restores its own
    // sound (matched by resolved file path, since the order can change),
    // falling back to "(None)" if that sound was removed.
    //
    // `std::time`-based pseudo-randomness avoids the `rand` crate; this is a
    // UI default with no security requirement.
    let selected_index = if is_blank {
        let available_count = sound_paths.borrow().len() - 1; // excludes "(None)" at index 0
        if available_count == 0 {
            0
        } else {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            1 + (nanos as usize % available_count)
        }
    } else {
        sound_paths
            .borrow()
            .iter()
            .position(|p| *p == base.sound_file)
            .unwrap_or(0)
    };
    sound_row.set_selected(selected_index as u32);
    update_sound_warning();

    // Previews the selected sound, resolved from `sound_paths`. Added before
    // the gear button so it sits between the combo's value and "Manage
    // Sounds…".
    preview_button.connect_clicked({
        let sound_row = sound_row.clone();
        let sound_paths = sound_paths.clone();
        let playing = alarm_form_playing.clone();
        let previewing = alarm_form_previewing.clone();
        let preview_button = preview_button.clone();
        move |_| {
            if playing.get() {
                if let Some(subprocess) = previewing.borrow_mut().take() {
                    subprocess.force_exit();
                }
                playing.set(false);
                preview_button.set_icon_name("media-playback-start-symbolic");
                preview_button.set_tooltip_text(Some("Preview"));
                return;
            }

            let resolved = sound_paths
                .borrow()
                .get(sound_row.selected() as usize)
                .cloned()
                .flatten();
            let Some(resolved) = resolved else { return };

            match play_sound_preview(&resolved) {
                Ok(subprocess) => {
                    playing.set(true);
                    preview_button.set_icon_name("media-playback-stop-symbolic");
                    preview_button.set_tooltip_text(Some("Stop"));

                    let watch_subprocess = subprocess.clone();
                    let playing_watch = playing.clone();
                    let preview_button_watch = preview_button.clone();
                    let previewing_watch = previewing.clone();
                    glib::MainContext::default().spawn_local(async move {
                        let _ = watch_subprocess.wait_check_future().await;
                        if playing_watch.get() {
                            playing_watch.set(false);
                            preview_button_watch.set_icon_name("media-playback-start-symbolic");
                            preview_button_watch.set_tooltip_text(Some("Preview"));
                            previewing_watch.borrow_mut().take();
                        }
                    });

                    *previewing.borrow_mut() = Some(subprocess);
                }
                Err(err) => tracing::warn!(%err, "failed to preview sound"),
            }
        }
    });

    sound_row.connect_unmap({
        let previewing = alarm_form_previewing.clone();
        move |_| {
            if let Some(subprocess) = previewing.borrow().as_ref() {
                subprocess.force_exit();
            }
        }
    });

    // A gear button on the picker itself, so sound management is reachable
    // without knowing about the sidebar.
    let manage_sounds_button = gtk4::Button::builder()
        .icon_name("emblem-system-symbolic")
        .valign(gtk4::Align::Center)
        .tooltip_text("Manage Sounds…")
        .css_classes(["flat"])
        .build();
    sound_row.add_suffix(&manage_sounds_button);
    manage_sounds_button.connect_clicked({
        let ctx = ctx.clone();
        let nav = nav.clone();
        move |_| nav.push(&sounds_page::build_sounds_page(&ctx, None))
    });
    ctx.ui.sounds.connect_changed({
        let sound_row = sound_row.downgrade();
        move || {
            if sound_row.upgrade().is_none_or(|row| row.root().is_none()) {
                return false;
            }
            refresh_sound_model();
            true
        }
    });

    // Play on (destination). "Active Sink" and "All Sinks" come first, then
    // every available destination: plain sinks (Bluetooth and Null Output are
    // filtered out at the source) and, for hardware with several routes on one
    // sink, each route individually (earpiece vs. speaker). The destination is
    // per alarm.
    let play_on_options: Rc<Vec<OutputMode>> = Rc::new({
        let mut options = vec![OutputMode::ActiveSink, OutputMode::AllSinks];
        for info in cajole::settings::discover_destinations() {
            options.push(OutputMode::Specific(info.destination));
        }
        options
    });
    let play_on_labels: Vec<String> = {
        let mut labels = vec!["Active Sink".to_string(), "All Sinks".to_string()];
        for info in cajole::settings::discover_destinations() {
            labels.push(if info.is_internal {
                format!("{} (built-in)", info.description)
            } else {
                info.description.clone()
            });
        }
        labels
    };
    let play_on_label_refs: Vec<&str> = play_on_labels.iter().map(String::as_str).collect();
    let play_on_row = adw::ComboRow::builder()
        .title("Play on")
        .model(&gtk4::StringList::new(&play_on_label_refs))
        .build();
    play_on_row.set_selected(
        play_on_options
            .iter()
            .position(|m| *m == base.output_mode)
            .unwrap_or(0) as u32,
    );

    let volume_start_row = adw::SpinRow::builder()
        .title("Initial volume")
        .subtitle("Percent")
        .adjustment(&gtk4::Adjustment::new(
            base.volume_start_percent as f64,
            0.0,
            100.0,
            1.0,
            5.0,
            0.0,
        ))
        .build();
    set_spin_row_numeric_input(&volume_start_row);
    let volume_end_row = adw::SpinRow::builder()
        .title("Final volume")
        .subtitle("Percent")
        .adjustment(&gtk4::Adjustment::new(
            base.volume_end_percent as f64,
            0.0,
            100.0,
            1.0,
            5.0,
            0.0,
        ))
        .build();
    set_spin_row_numeric_input(&volume_end_row);

    // Added to the same `general_group` as above; everything from "Play sound"
    // onward continues the same list.
    general_group.add(&play_sound_row);
    general_group.add(&sound_row);
    general_group.add(&play_on_row);
    general_group.add(&volume_start_row);
    general_group.add(&volume_end_row);

    // Enable vibration
    let vibration_enabled_row = adw::SwitchRow::builder()
        .title("Enable vibration")
        .active(base.vibration_enabled)
        .build();

    const PATTERN_VALUES: [VibrationPattern; 4] = [
        VibrationPattern::RapidFire,
        VibrationPattern::SlowRoll,
        VibrationPattern::Heartbeat,
        VibrationPattern::Constant,
    ];
    let pattern_labels = ["Rapid Fire", "Slow Roll", "Heartbeat", "Constant"];
    let pattern_row = adw::ComboRow::builder()
        .title("Pattern")
        .model(&gtk4::StringList::new(&pattern_labels))
        .build();
    pattern_row.set_selected(
        PATTERN_VALUES
            .iter()
            .position(|p| *p == base.vibration_pattern)
            .unwrap_or(3) as u32,
    );

    // `play_segments` sends one `Vibrate` call per "on" segment (required on
    // real hardware, see its doc comment) and checks `should_continue` between
    // segments, so Stop can interrupt mid-pattern.
    let vibration_preview_playing: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let vibration_preview_continue: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let vibration_preview_button = gtk4::Button::builder()
        .icon_name("media-playback-start-symbolic")
        .valign(gtk4::Align::Center)
        .tooltip_text("Preview")
        .css_classes(["flat"])
        .build();
    pattern_row.add_suffix(&vibration_preview_button);
    vibration_preview_button.connect_clicked({
        let pattern_row = pattern_row.clone();
        let playing = vibration_preview_playing.clone();
        let should_continue = vibration_preview_continue.clone();
        let button = vibration_preview_button.clone();
        let toast_overlay = toast_overlay.clone();
        move |_| {
            if playing.get() {
                should_continue.set(false);
                playing.set(false);
                button.set_icon_name("media-playback-start-symbolic");
                button.set_tooltip_text(Some("Preview"));
                return;
            }
            let pattern = PATTERN_VALUES[pattern_row.selected() as usize];
            playing.set(true);
            should_continue.set(true);
            button.set_icon_name("media-playback-stop-symbolic");
            button.set_tooltip_text(Some("Stop"));

            let playing = playing.clone();
            let should_continue = should_continue.clone();
            let button = button.clone();
            let toast_overlay = toast_overlay.clone();
            glib::MainContext::default().spawn_local(async move {
                if let Ok(conn) = gio::bus_get_future(gio::BusType::Session).await {
                    let allowed = cajole::settings::AppSettings::load(settings_path())
                        .unwrap_or_default()
                        .vibrate_in_silent;
                    let _silent_override = cajole::silent_override::engage(&conn, allowed);
                    if _silent_override.is_none()
                        && cajole::silent_override::current_profile(&conn).as_deref()
                            == Some("silent")
                    {
                        toast_overlay.add_toast(adw::Toast::new(
                            "Vibration is off while the phone is in Silent mode",
                        ));
                    } else {
                        let segments = cajole::haptic::build_preview_segments(pattern);
                        cajole::haptic::play_segments(&conn, &segments, &should_continue).await;
                    }
                } else {
                    tracing::warn!("failed to connect to session bus for vibration preview");
                }
                if playing.get() {
                    playing.set(false);
                    button.set_icon_name("media-playback-start-symbolic");
                    button.set_tooltip_text(Some("Preview"));
                }
            });
        }
    });

    pattern_row.connect_unmap({
        let should_continue = vibration_preview_continue.clone();
        move |_| should_continue.set(false)
    });

    let vibration_start_row = adw::SpinRow::builder()
        .title("Initial intensity")
        .subtitle("Percent")
        .adjustment(&gtk4::Adjustment::new(
            base.vibration_start_percent as f64,
            0.0,
            100.0,
            1.0,
            5.0,
            0.0,
        ))
        .build();
    set_spin_row_numeric_input(&vibration_start_row);
    let vibration_end_row = adw::SpinRow::builder()
        .title("Final intensity")
        .subtitle("Percent")
        .adjustment(&gtk4::Adjustment::new(
            base.vibration_end_percent as f64,
            0.0,
            100.0,
            1.0,
            5.0,
            0.0,
        ))
        .build();
    set_spin_row_numeric_input(&vibration_end_row);

    // Appended to `general_group`, like the glow row below, and only when this
    // system can vibrate.
    if vibration_available.get() {
        general_group.add(&vibration_enabled_row);
        general_group.add(&pattern_row);
        general_group.add(&vibration_start_row);
        general_group.add(&vibration_end_row);
    }

    // Enable screen glow
    let glow_enabled_row = adw::SwitchRow::builder()
        .title("Enable screen glow")
        .active(base.glow_enabled)
        .build();
    let glow_start_row = adw::SpinRow::builder()
        .title("Initial brightness")
        .subtitle("Percent")
        .adjustment(&gtk4::Adjustment::new(
            base.glow_start_percent as f64,
            0.0,
            100.0,
            1.0,
            5.0,
            0.0,
        ))
        .build();
    set_spin_row_numeric_input(&glow_start_row);
    let glow_end_row = adw::SpinRow::builder()
        .title("Final brightness")
        .subtitle("Percent")
        .adjustment(&gtk4::Adjustment::new(
            base.glow_end_percent as f64,
            0.0,
            100.0,
            1.0,
            5.0,
            0.0,
        ))
        .build();
    set_spin_row_numeric_input(&glow_end_row);

    // The vibration and glow rows appear only when this system supports them,
    // since a control that can do nothing is worse than none. The widgets
    // still exist when hidden, so values from an existing alarm are preserved
    // and read on save.
    if brightness_available.get() {
        general_group.add(&glow_enabled_row);
        general_group.add(&glow_start_row);
        general_group.add(&glow_end_row);
    }

    for row in [
        gentle_wake_duration_row.upcast_ref::<gtk4::Widget>(),
        sound_row.upcast_ref(),
        play_on_row.upcast_ref(),
        volume_start_row.upcast_ref(),
        volume_end_row.upcast_ref(),
        pattern_row.upcast_ref(),
        vibration_start_row.upcast_ref(),
        vibration_end_row.upcast_ref(),
        glow_start_row.upcast_ref(),
        glow_end_row.upcast_ref(),
    ] {
        row.add_css_class("cajole-child-row");
    }

    // One function drives every show/hide and every "Initial"/"Final" to
    // plain-label rename in the form. All of it depends on three booleans
    // (gentle wake and each section's top-level toggle), so the rules live in
    // one place instead of several handlers that would need to stay in sync.
    let update_form_visibility = {
        let gentle_wake_enabled_row = gentle_wake_enabled_row.clone();
        let gentle_wake_duration_row = gentle_wake_duration_row.clone();
        let play_sound_row = play_sound_row.clone();
        let sound_row = sound_row.clone();
        let play_on_row = play_on_row.clone();
        let volume_start_row = volume_start_row.clone();
        let volume_end_row = volume_end_row.clone();
        let vibration_enabled_row = vibration_enabled_row.clone();
        let pattern_row = pattern_row.clone();
        let vibration_start_row = vibration_start_row.clone();
        let vibration_end_row = vibration_end_row.clone();
        let glow_enabled_row = glow_enabled_row.clone();
        let glow_start_row = glow_start_row.clone();
        let glow_end_row = glow_end_row.clone();
        let brightness_available = brightness_available.clone();
        let vibration_available = vibration_available.clone();
        move || {
            let gw_on = gentle_wake_enabled_row.is_active();
            gentle_wake_duration_row.set_visible(gw_on);

            let sound_on = play_sound_row.is_active();
            sound_row.set_visible(sound_on);
            play_on_row.set_visible(sound_on);
            volume_start_row.set_visible(sound_on && gw_on);
            volume_end_row.set_visible(sound_on);
            volume_end_row.set_title(if gw_on {
                "Final volume"
            } else {
                "Volume"
            });

            if vibration_available.get() {
                let vib_on = vibration_enabled_row.is_active();
                pattern_row.set_visible(vib_on);
                vibration_start_row.set_visible(vib_on && gw_on);
                vibration_end_row.set_visible(vib_on);
                vibration_end_row.set_title(if gw_on {
                    "Final intensity"
                } else {
                    "Intensity"
                });
            }

            if brightness_available.get() {
                let glow_on = glow_enabled_row.is_active();
                glow_start_row.set_visible(glow_on && gw_on);
                glow_end_row.set_visible(glow_on);
                glow_end_row.set_title(if gw_on {
                    "Final brightness"
                } else {
                    "Brightness"
                });
            }
        }
    };
    update_form_visibility();
    for row in [
        &gentle_wake_enabled_row,
        &play_sound_row,
        &vibration_enabled_row,
        &glow_enabled_row,
    ] {
        row.connect_active_notify({
            let update_form_visibility = update_form_visibility.clone();
            move |_| update_form_visibility()
        });
    }

    let snooze_row = adw::SpinRow::builder()
        .title("Snooze duration")
        .subtitle("Minutes")
        .adjustment(&gtk4::Adjustment::new(
            base.snooze_minutes as f64,
            1.0,
            60.0,
            1.0,
            5.0,
            0.0,
        ))
        .build();
    set_spin_row_numeric_input(&snooze_row);

    let early_dismissal_row = adw::SpinRow::builder()
        .title("Early dismissal window")
        .subtitle("Minutes; 0 to disable")
        .adjustment(&gtk4::Adjustment::new(
            base.early_dismissal_window_minutes as f64,
            0.0,
            120.0,
            1.0,
            5.0,
            0.0,
        ))
        .build();
    set_spin_row_numeric_input(&early_dismissal_row);
    general_group.add(&snooze_row);
    general_group.add(&early_dismissal_row);

    // The default `AdwPreferencesGroup` spacing (18px) applies here,
    // separating the time/day pickers from the rest of the form.
    let body = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(18)
        .build();
    body.append(&time_group);
    body.append(&repeat_group);
    body.append(&general_group);
    let clamp = adw::Clamp::builder()
        .child(&body)
        .maximum_size(480)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(12)
        .margin_end(12)
        .build();
    let scrolled = gtk4::ScrolledWindow::builder().child(&clamp).vexpand(true).build();

    let cancel_button = gtk4::Button::with_label("Cancel");
    let save_button = gtk4::Button::builder()
        .label("Save")
        .css_classes(["suggested-action"])
        .build();

    let header = adw::HeaderBar::new();
    header.pack_start(&cancel_button);
    header.pack_end(&save_button);

    toast_overlay.set_child(Some(&scrolled));
    let toolbar_view = adw::ToolbarView::builder().content(&toast_overlay).build();
    toolbar_view.add_top_bar(&header);
    if let Some(banner) = &holiday_banner {
        toolbar_view.add_top_bar(banner);
    }

    let leave: Rc<dyn Fn()> = Rc::new({
        let nav = nav.clone();
        let slot = slot.clone();
        let shell = ctx.shell.clone();
        move || {
            slot.borrow_mut().take();
            nav.pop();
            shell.save_drafts();
        }
    });

    if !is_new {
        let delete_button = gtk4::Button::builder()
            .label("Delete Alarm")
            // Matches GNOME Clocks' "Remove Alarm" row: `flat` +
            // `destructive-action` renders red text on the default background,
            // deliberately milder than the confirmed state below, since this
            // is only the first of two presses.
            .css_classes(["destructive-action", "flat"])
            .build();
        let bottom_bar = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .halign(gtk4::Align::Fill)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .build();
        delete_button.set_hexpand(true);
        bottom_bar.append(&delete_button);
        // A bottom bar instead of content inside the scroll area. This pins it
        // to the bottom regardless of the form's height; `vexpand` on the
        // scrolled area did not reliably do so, because the content box was
        // not always allocated the full window height.
        toolbar_view.add_bottom_bar(&bottom_bar);

        // Two presses: the first arms it
        // (relabels to "Confirm Delete" with solid-red styling), the second
        // while armed deletes.
        let delete_armed = Rc::new(std::cell::Cell::new(false));
        delete_button.connect_clicked({
            let delete_armed = delete_armed.clone();
            let leave = leave.clone();
            move |button| {
                if !delete_armed.get() {
                    delete_armed.set(true);
                    button.set_label("Confirm Delete");
                    button.remove_css_class("flat");
                    return;
                }
                leave();
                on_delete(alarm_id);
            }
        });
    }

    cancel_button.connect_clicked({
        let leave = leave.clone();
        move |_| leave()
    });

    let collect: Rc<dyn Fn() -> Alarm> = Rc::new({
        let base = base.clone();
        move || {
            // Commits digits typed but not yet confirmed.
            time_picker.hour.update();
            time_picker.minute.update();
            let is_pm = time_picker.am_pm.as_ref().map(|t| t.is_pm()).unwrap_or(false);
            let hour = hour_24_from_form(time_picker.hour.value() as u32, is_pm, use_12h);
            let minute = time_picker.minute.value() as u32;
            let time = NaiveTime::from_hms_opt(hour, minute, 0).unwrap_or(base.time);

            Alarm {
                id: alarm_id,
                // No fallback text: a blank label is valid, as in GNOME
                // Clocks' optional "Name" field.
                label: label_row.text().to_string(),
                time,
                repeat: collect_repeat_days(&day_toggles),
                // Not a form field: "Enabled" is an inline switch on the main
                // list, as in GNOME Clocks. The existing value is preserved on
                // edit.
                enabled: base.enabled,
                gentle_wake_enabled: gentle_wake_enabled_row.is_active(),
                gentle_wake_duration_secs: gentle_wake_duration_row.value() as u32,
                play_sound: play_sound_row.is_active(),
                sound_file: sound_paths
                    .borrow()
                    .get(sound_row.selected() as usize)
                    .cloned()
                    .flatten(),
                output_mode: play_on_options
                    .get(play_on_row.selected() as usize)
                    .cloned()
                    .unwrap_or(OutputMode::ActiveSink),
                volume_start_percent: volume_start_row.value() as u8,
                volume_end_percent: volume_end_row.value() as u8,
                vibration_enabled: vibration_enabled_row.is_active(),
                vibration_pattern: PATTERN_VALUES[pattern_row.selected() as usize],
                vibration_start_percent: vibration_start_row.value() as u8,
                vibration_end_percent: vibration_end_row.value() as u8,
                glow_enabled: glow_enabled_row.is_active(),
                glow_start_percent: glow_start_row.value() as u8,
                glow_end_percent: glow_end_row.value() as u8,
                alarm_duration_minutes: alarm_duration_row.value() as u32,
                snooze_minutes: snooze_row.value() as u32,
                early_dismissal_window_minutes: early_dismissal_row.value() as u32,
                // Not a form field: the Snooze button on the ringing view sets
                // it. Preserved so editing an alarm mid-snooze does not cancel
                // the snooze.
                snoozed_until: base.snoozed_until,
                // Preserved too. Unlike `snoozed_until`, this is a bare date
                // ("skip any occurrence on or before"), which stays correct
                // whatever the schedule is edited to.
                skip_through: base.skip_through,
                // Set only from Holiday Mode's alarm list.
                holiday_excluded: base.holiday_excluded,
                holiday_only: base.holiday_only || holiday_bounds.is_some(),
            }
        }
    });

    let unchanged = (!resumed).then(|| collect());
    *slot.borrow_mut() = Some(Rc::new({
        let collect = collect.clone();
        move || {
            let alarm = collect();
            (unchanged.as_ref() != Some(&alarm)).then_some(FormDraft { alarm, is_new })
        }
    }));
    save_button.connect_clicked(move |_| {
        let alarm = collect();
        leave();
        on_save(alarm);
    });

    nav.push(
        &adw::NavigationPage::builder()
            .title(if is_new { "New Alarm" } else { "Edit Alarm" })
            .child(&toolbar_view)
            .can_pop(false)
            .build(),
    );
}
