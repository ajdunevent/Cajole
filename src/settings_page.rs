//! The Settings and About pages.

use super::*;
use window::root_page;

pub fn build_settings_page(ctx: &Ctx) -> adw::NavigationPage {
    let page = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::builder()
        .title("Startup")
        .build();

    let autostart_row = adw::SwitchRow::builder()
        .title("Run in Background at Login")
        .subtitle("Required for alarms to ring without opening Cajole first")
        .active(cajole::autostart::is_enabled())
        .build();
    // Set while the switch is reverted after a failure, so the revert does not
    // start another request.
    let reverting = Rc::new(Cell::new(false));
    autostart_row.connect_active_notify(move |row| {
        if reverting.get() {
            return;
        }
        let wanted = row.is_active();
        let row = row.clone();
        let reverting = reverting.clone();
        // The portal can wait on a permission dialog.
        row.set_sensitive(false);
        glib::spawn_future_local(async move {
            let result = if wanted {
                cajole::autostart::enable().await
            } else {
                cajole::autostart::disable().await
            };
            if let Err(err) = result {
                tracing::error!(%err, "failed to update autostart setting");
                reverting.set(true);
                row.set_active(!wanted);
                reverting.set(false);
            }
            row.set_sensitive(true);
        });
    });
    group.add(&autostart_row);
    page.add(&group);

    let settings_path = settings_path();
    let settings = Rc::new(RefCell::new(
        cajole::settings::AppSettings::load(&settings_path).unwrap_or_default(),
    ));

    // Same "(None)" pattern as the alarm sounds: an explicit choice instead of
    // an unset value.
    //
    // Each entry is a destination: a sink, or a specific port on a sink with
    // several audible routes (earpiece vs. speaker on one sink).
    let destinations = cajole::settings::discover_destinations();
    let mut destination_labels: Vec<String> = vec!["(None)".to_string()];
    let destinations_by_index: Rc<Vec<Option<cajole::settings::AudioDestination>>> = Rc::new({
        let mut items = vec![None];
        for d in &destinations {
            destination_labels.push(if d.is_internal {
                format!("{} (built-in)", d.description)
            } else {
                d.description.clone()
            });
            items.push(Some(d.destination.clone()));
        }
        items
    });
    let label_refs: Vec<&str> = destination_labels.iter().map(String::as_str).collect();

    // No "Speaker Destination" row: each alarm picks its own in its "Play on"
    // row. Only the backup, used when an alarm's chosen output is unavailable,
    // is global, since it is a standing preference about the device.
    let audio_group = adw::PreferencesGroup::builder().title("Audio").build();

    let backup_row = adw::ComboRow::builder()
        .title("Backup Sink")
        .subtitle(
            "Used when an alarm's configured sink is unavailable. A permanent, non-removable \
             device is recommended.",
        )
        .model(&gtk4::StringList::new(&label_refs))
        .build();
    backup_row.set_selected(
        destinations_by_index
            .iter()
            .position(|d| *d == settings.borrow().backup_sink)
            .unwrap_or(0) as u32,
    );
    backup_row.connect_selected_notify({
        let settings = settings.clone();
        let destinations_by_index = destinations_by_index.clone();
        let settings_path = settings_path.clone();
        move |row| {
            let mut s = settings.borrow_mut();
            s.backup_sink = destinations_by_index
                .get(row.selected() as usize)
                .cloned()
                .flatten();
            if let Err(err) = s.save(&settings_path) {
                tracing::error!(%err, "failed to save backup sink setting");
            }
        }
    });
    audio_group.add(&backup_row);

    page.add(&audio_group);

    // Hidden until feedbackd is confirmed present.
    let vibration_group = adw::PreferencesGroup::builder()
        .title("Vibration")
        .visible(false)
        .build();
    let silent_row = adw::SwitchRow::builder()
        .title("Vibrate Even in Silent Mode")
        .subtitle(
            "Switches the feedback profile from Silent to Quiet while an alarm vibrates or a \
             vibration is previewed, then restores it",
        )
        .active(settings.borrow().vibrate_in_silent)
        .build();
    silent_row.connect_active_notify({
        let settings = settings.clone();
        let settings_path = settings_path.clone();
        let ctx = ctx.clone();
        move |row| {
            let mut s = settings.borrow_mut();
            s.vibrate_in_silent = row.is_active();
            if let Err(err) = s.save(&settings_path) {
                tracing::error!(%err, "failed to save vibrate-in-silent setting");
            }
            drop(s);
            ctx.shell.update_silent_banner();
        }
    });
    vibration_group.add(&silent_row);
    page.add(&vibration_group);
    glib::spawn_future_local({
        let vibration_group = vibration_group.clone();
        async move {
            if let Ok(conn) = gio::bus_get_future(gio::BusType::Session).await {
                vibration_group.set_visible(cajole::feedback::vibration_available(&conn).await);
            }
        }
    });
    root_page(ctx, "Settings", &page)
}

const LINKS: [(&str, &str); 4] = [
    ("Website", "https://dev.dunevent.net/aj/Cajole"),
    ("Report an Issue", "https://dev.dunevent.net/aj/Cajole/issues"),
    ("Donate", "https://dunevent.net/donate"),
    ("License: GPL 3.0 or later", "https://www.gnu.org/licenses/gpl-3.0.html"),
];

/// Every sound source is an optional download. Nothing is bundled, so these
/// are thanks, not license notices for shipped files.
const THANKS: [(&str, &str); 4] = [
    ("GNOME Clocks", "Design and architecture reference, and an optional downloadable sound source"),
    ("AOSP (Android Open Source Project)", "An optional downloadable sound source"),
    ("KDE Plasma (Ocean Sound Theme)", "An optional downloadable sound source"),
    ("KDE Plasma Mobile", "An optional downloadable sound source"),
];

pub fn build_about_page(ctx: &Ctx) -> adw::NavigationPage {
    let intro = gtk4::Box::builder().orientation(gtk4::Orientation::Vertical).spacing(6).build();
    intro.append(&gtk4::Image::builder().icon_name(APP_ID).pixel_size(128).build());
    let label = |text: &str, class: &str| {
        gtk4::Label::builder()
            .label(text)
            .wrap(true)
            .justify(gtk4::Justification::Center)
            .css_classes([class])
            .build()
    };
    intro.append(&label("Cajole", "title-1"));
    intro.append(&label(env!("CARGO_PKG_VERSION"), "dim-label"));
    intro.append(&label("A gentle, mobile-first alarm clock for GNOME and Phosh", "body"));

    let links = adw::PreferencesGroup::new();
    for (title, uri) in LINKS {
        let row = adw::ActionRow::builder().title(title).activatable(true).build();
        row.add_suffix(&gtk4::Image::from_icon_name("adw-external-link-symbolic"));
        let window = ctx.window.clone();
        row.connect_activated(move |_| {
            gtk4::UriLauncher::new(uri).launch(Some(&window), gio::Cancellable::NONE, move |result| {
                if let Err(err) = result {
                    tracing::warn!(%err, uri, "failed to open link");
                }
            });
        });
        links.add(&row);
    }
    let thanks = adw::PreferencesGroup::builder().title("With Thanks To").build();
    for (title, subtitle) in THANKS {
        thanks.add(&adw::ActionRow::builder().title(title).subtitle(subtitle).build());
    }

    let body = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(24)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    body.append(&intro);
    body.append(&links);
    body.append(&thanks);
    body.append(&label("\u{a9} 2026 Cajole contributors", "dim-label"));
    let scrolled = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&adw::Clamp::builder().child(&body).build())
        .build();
    root_page(ctx, "About", &scrolled)
}
