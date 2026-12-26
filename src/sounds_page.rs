//! The sound manager page.

use super::*;
use cajole::sound_library::{SoundLibrary, SoundOrigin};

/// PID of a running download, shared so Stop can kill it. `None` once the
/// download has finished, failed, or been cancelled.
type DownloadCancelHandle = std::sync::Arc<std::sync::Mutex<Option<u32>>>;

/// Kills an in-flight download, if one is running under this handle. The
/// killed `curl` reports back through [`download_sound_async`]'s channel as a
/// failure (exit by signal), so the call sites' existing failure handling
/// reverts the row's icons and re-enables Download. There is no separate
/// cancelled path.
fn cancel_download(handle: &DownloadCancelHandle) {
    if let Some(pid) = handle.lock().unwrap().take() {
        // SAFETY: `pid` came from `Child::id()` moments ago and identifies a
        // process this app spawned. It is only signalled, never dereferenced;
        // signalling an already-exited pid is a defined error (ESRCH), not
        // undefined behavior.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
    }
}

/// Downloads `source_url` to `dest_path` on a background OS thread by shelling
/// out to `curl`, as the app does for `pactl`, `fbcli`, and `paplay`. curl uses
/// the system trust store and needs no `openssl-sys`/`native-tls` build
/// dependency. Being a subprocess, the download can be cancelled, see
/// [`cancel_download`].
///
/// `--max-time 30` makes a stalled connection fail instead of hanging.
/// `--fail` makes curl exit non-zero on an HTTP error status instead of
/// writing the error page to disk as the sound file.
///
/// Returns a receiver because the result crosses an OS thread boundary and
/// must be `Send`, which the plain `Result<(), String>` is and the caller's
/// `Rc`-based GTK state is not. The caller awaits it from a
/// `glib::MainContext::spawn_local` task (see the download button's click
/// handler), which runs on the main thread.
fn download_sound_async(
    source_url: String,
    dest_path: PathBuf,
) -> (async_channel::Receiver<Result<(), String>>, DownloadCancelHandle) {
    let (tx, rx) = async_channel::bounded(1);
    let cancel_handle: DownloadCancelHandle = std::sync::Arc::new(std::sync::Mutex::new(None));
    let cancel_handle_thread = cancel_handle.clone();
    std::thread::spawn(move || {
        let result = (|| -> Result<(), String> {
            if let Some(parent) = dest_path.parent() {
                std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            }
            let child = std::process::Command::new("curl")
                .args(["--fail", "--silent", "--show-error", "--location", "--max-time", "30"])
                .arg("--output")
                .arg(&dest_path)
                .arg(&source_url)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|err| format!("failed to run curl: {err}"))?;

            // Published right after spawn and cleared once curl exits. A Stop
            // click can only find and kill the process during this window.
            *cancel_handle_thread.lock().unwrap() = Some(child.id());
            let output = child
                .wait_with_output()
                .map_err(|err| format!("failed to wait for curl: {err}"))?;
            *cancel_handle_thread.lock().unwrap() = None;

            if !output.status.success() {
                // A killed or failed curl may have left a partial file at
                // `dest_path`. Best-effort removal; the file may not exist.
                let _ = std::fs::remove_file(&dest_path);
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!("download failed: {}", stderr.trim()));
            }

            // `--fail` catches only HTTP-level errors. A captive portal, a
            // misdirected redirect, or an HTML error page served under a 200
            // status would pass it. Every catalog sound is FLAC (GNOME Clocks)
            // or Ogg (AOSP, KDE Ocean, KDE Plasma Mobile), and both start with
            // a known magic signature, so the file's header is checked
            // directly.
            let header = std::fs::read(&dest_path)
                .map_err(|err| format!("failed to read downloaded file: {err}"))?;
            let is_flac = header.starts_with(b"fLaC");
            let is_ogg = header.starts_with(b"OggS");
            if !is_flac && !is_ogg {
                let _ = std::fs::remove_file(&dest_path);
                return Err(
                    "download did not return a recognizable audio file".to_string(),
                );
            }

            Ok(())
        })();
        let _ = tx.send_blocking(result);
    });
    (rx, cancel_handle)
}

/// Sound state shared by every sound page and alarm form in the window.
#[derive(Default)]
pub struct Sounds {
    downloads: RefCell<HashMap<Uuid, DownloadCancelHandle>>,
    preview: RefCell<Option<(Uuid, gio::Subprocess)>>,
    /// Called when a sound changes. One returning `false` is dropped.
    listeners: RefCell<Vec<Rc<dyn Fn() -> bool>>>,
}

impl Sounds {
    pub fn connect_changed(&self, listener: impl Fn() -> bool + 'static) {
        self.listeners.borrow_mut().push(Rc::new(listener));
    }

    fn notify(&self) {
        let listeners = self.listeners.borrow().clone();
        let gone: Vec<_> = listeners.iter().filter(|listener| !listener()).cloned().collect();
        self.listeners
            .borrow_mut()
            .retain(|listener| !gone.iter().any(|g| Rc::ptr_eq(g, listener)));
    }

    fn stop_preview(&self) {
        let preview = self.preview.borrow_mut().take();
        if let Some((_, subprocess)) = preview {
            subprocess.force_exit();
            self.notify();
        }
    }

    fn start_preview(self: &Rc<Self>, id: Uuid, path: &str) {
        self.stop_preview();
        match play_sound_preview(path) {
            Ok(subprocess) => {
                *self.preview.borrow_mut() = Some((id, subprocess.clone()));
                let sounds = self.clone();
                glib::spawn_future_local(async move {
                    let _ = subprocess.wait_check_future().await;
                    let ended = matches!(&*sounds.preview.borrow(), Some((_, p)) if *p == subprocess);
                    if ended {
                        sounds.preview.borrow_mut().take();
                        sounds.notify();
                    }
                });
            }
            Err(err) => tracing::warn!(%err, "failed to preview sound"),
        }
        self.notify();
    }

    fn start_download(self: &Rc<Self>, id: Uuid, source_url: String) {
        let dest_path = downloaded_sounds_dir().join(format!("{id}.audio"));
        let (receiver, cancel_handle) = download_sound_async(source_url, dest_path.clone());
        self.downloads.borrow_mut().insert(id, cancel_handle);
        self.notify();
        // Held so a download outlives a closed window and is still recorded.
        let hold = gio::Application::default().map(|app| app.hold());
        let sounds = self.clone();
        glib::spawn_future_local(async move {
            let _hold = hold;
            let result = receiver.recv().await;
            sounds.downloads.borrow_mut().remove(&id);
            match result {
                Ok(Ok(())) => {
                    let recorded = SoundLibrary::load(sound_library_path())
                        .and_then(|mut library| library.mark_downloaded(id, dest_path.to_string_lossy().to_string()));
                    if let Err(err) = recorded {
                        tracing::error!(%err, "failed to record downloaded sound");
                    }
                }
                Ok(Err(err)) => tracing::warn!(%err, "sound download failed or was cancelled"),
                Err(_) => {}
            }
            sounds.notify();
        });
    }

    fn is_downloading(&self, id: Uuid) -> bool {
        self.downloads.borrow().contains_key(&id)
    }

    fn is_playing(&self, id: Uuid) -> bool {
        matches!(&*self.preview.borrow(), Some((playing, _)) if *playing == id)
    }
}

struct SoundRow {
    row: adw::ActionRow,
    button: gtk4::Button,
    remove_button: gtk4::Button,
    source_url: Option<String>,
    file_path: RefCell<Option<String>>,
}

impl SoundRow {
    fn update(&self, sounds: &Sounds, id: Uuid) {
        let downloading = sounds.is_downloading(id);
        self.remove_button.set_sensitive(!downloading);
        if downloading {
            let spinner = gtk4::Spinner::builder()
                .spinning(true)
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .build();
            self.button.set_child(Some(&spinner));
            // Keeps the icon button's size.
            self.button.add_css_class("image-button");
            self.button.set_tooltip_text(Some("Cancel Download"));
            return;
        }
        let (icon, tooltip) = if sounds.is_playing(id) {
            ("media-playback-stop-symbolic", "Stop")
        } else if self.file_path.borrow().is_some() {
            ("media-playback-start-symbolic", "Play")
        } else {
            ("folder-download-symbolic", "Download")
        };
        self.button.set_icon_name(icon);
        self.button.set_tooltip_text(Some(tooltip));
    }
}

type SoundRows = Rc<RefCell<Vec<(Uuid, Rc<SoundRow>)>>>;

/// Builds the page. `leading` is the header's start button: the menu button
/// for the sidebar's page, or `None` when an alarm form opened it and the
/// header shows Back.
pub fn build_sounds_page(ctx: &Ctx, leading: Option<gtk4::Button>) -> adw::NavigationPage {
    let list_box = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["boxed-list"])
        .valign(gtk4::Align::Start)
        .margin_top(18)
        .margin_bottom(FLOATING_BUTTON_CLEARANCE)
        .margin_start(12)
        .margin_end(12)
        .build();
    let scrolled = gtk4::ScrolledWindow::builder()
        .child(&adw::Clamp::builder().child(&list_box).build())
        .vexpand(true)
        .build();
    let add_button = floating_add_button("Add a Custom Sound");
    let overlay = gtk4::Overlay::builder().child(&scrolled).build();
    overlay.add_overlay(&add_button);

    let restore_button = gtk4::Button::builder().label("Restore Defaults").build();
    let header = adw::HeaderBar::new();
    if let Some(button) = &leading {
        header.pack_start(button);
    }
    header.pack_end(&restore_button);
    let toolbar_view = adw::ToolbarView::builder().content(&overlay).build();
    toolbar_view.add_top_bar(&header);
    let page = adw::NavigationPage::builder().title("Sounds").child(&toolbar_view).build();

    let rows: SoundRows = Rc::new(RefCell::new(Vec::new()));
    let rebuild: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let list_box = list_box.clone();
        let restore_button = restore_button.clone();
        let rows = rows.clone();
        Rc::new(move || rebuild_rows(&ctx, &list_box, &restore_button, &rows))
    };
    rebuild();

    ctx.ui.sounds.connect_changed({
        let list_box = list_box.downgrade();
        let sounds = ctx.ui.sounds.clone();
        let rows = rows.clone();
        move || {
            if list_box.upgrade().is_none_or(|list| list.root().is_none()) {
                return false;
            }
            let Ok(library) = SoundLibrary::load(sound_library_path()) else {
                return true;
            };
            let paths: HashMap<Uuid, Option<String>> = library
                .sorted_visible_entries()
                .into_iter()
                .map(|entry| (entry.id, entry.file_path.clone()))
                .collect();
            for (id, row) in rows.borrow().iter() {
                *row.file_path.borrow_mut() = paths.get(id).cloned().flatten();
                row.update(&sounds, *id);
            }
            true
        }
    });
    list_box.connect_unmap({
        let sounds = ctx.ui.sounds.clone();
        move |_| sounds.stop_preview()
    });

    add_button.connect_clicked({
        let ctx = ctx.clone();
        let rebuild = rebuild.clone();
        move |_| add_custom_sound(&ctx, rebuild.clone())
    });
    restore_button.connect_clicked({
        let sounds = ctx.ui.sounds.clone();
        move |_| {
            let restored = SoundLibrary::load(sound_library_path())
                .and_then(|mut library| library.reset_defaults());
            if let Err(err) = restored {
                tracing::warn!(%err, "failed to restore default sounds");
            }
            rebuild();
            sounds.notify();
        }
    });
    page
}

fn rebuild_rows(ctx: &Ctx, list_box: &gtk4::ListBox, restore_button: &gtk4::Button, rows: &SoundRows) {
    rows.borrow_mut().clear();
    while let Some(row) = list_box.row_at_index(0) {
        list_box.remove(&row);
    }
    let Ok(library) = SoundLibrary::load(sound_library_path()) else {
        return;
    };
    restore_button.set_sensitive(library.has_removed_defaults());

    for entry in library.sorted_visible_entries() {
        let id = entry.id;
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&entry.label))
            .title_lines(1)
            .subtitle_lines(1)
            .build();
        let source_url = match &entry.origin {
            SoundOrigin::Custom => {
                row.set_subtitle("Source: User provided");
                None
            }
            SoundOrigin::Default { project, attribution, license, source_url } => {
                row.set_subtitle(&format!("Source: {}", glib::markup_escape_text(project)));
                row.add_suffix(&build_license_button(project, license, attribution));
                Some(source_url.clone())
            }
        };
        let is_default = source_url.is_some();

        let button = gtk4::Button::builder()
            .valign(gtk4::Align::Center)
            .css_classes(["flat"])
            .build();
        let remove_button = gtk4::Button::builder()
            .icon_name("user-trash-symbolic")
            .valign(gtk4::Align::Center)
            .tooltip_text("Remove")
            .css_classes(["flat"])
            .build();
        row.add_suffix(&button);
        row.add_suffix(&remove_button);

        let sound_row = Rc::new(SoundRow {
            row: row.clone(),
            button: button.clone(),
            remove_button: remove_button.clone(),
            source_url,
            file_path: RefCell::new(entry.file_path.clone()),
        });
        sound_row.update(&ctx.ui.sounds, id);

        button.connect_clicked({
            let sounds = ctx.ui.sounds.clone();
            let sound_row = sound_row.clone();
            move |_| {
                let cancel = sounds.downloads.borrow().get(&id).cloned();
                let path = sound_row.file_path.borrow().clone();
                if let Some(handle) = cancel {
                    cancel_download(&handle);
                } else if sounds.is_playing(id) {
                    sounds.stop_preview();
                } else if let Some(path) = path {
                    sounds.start_preview(id, &path);
                } else if let Some(source_url) = sound_row.source_url.clone() {
                    sounds.start_download(id, source_url);
                }
            }
        });
        remove_button.connect_clicked({
            let ctx = ctx.clone();
            let list_box = list_box.clone();
            let restore_button = restore_button.clone();
            let sound_row = sound_row.clone();
            move |_| {
                confirm_removal(&ctx, id, is_default, &list_box, &sound_row, &restore_button);
            }
        });

        rows.borrow_mut().push((id, sound_row));
        list_box.append(&row);
    }
}

fn build_license_button(project: &str, license: &str, attribution: &str) -> gtk4::MenuButton {
    let body = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(12)
        .margin_end(12)
        .build();
    for (text, classes) in [
        (project, &["heading"][..]),
        (license, &["dim-label", "caption"][..]),
        (attribution, &[][..]),
    ] {
        body.append(
            &gtk4::Label::builder()
                .label(text)
                .halign(gtk4::Align::Start)
                .xalign(0.0)
                .wrap(true)
                .max_width_chars(28)
                .css_classes(classes.iter().map(|c| c.to_string()).collect::<Vec<_>>())
                .build(),
        );
    }
    gtk4::MenuButton::builder()
        .icon_name("dialog-information-symbolic")
        .valign(gtk4::Align::Center)
        .tooltip_text("Source and license")
        .css_classes(["flat"])
        .popover(&gtk4::Popover::builder().child(&body).build())
        .build()
}

/// Removes a sound, asking first when an alarm uses it.
fn confirm_removal(
    ctx: &Ctx,
    id: Uuid,
    is_default: bool,
    list_box: &gtk4::ListBox,
    sound_row: &Rc<SoundRow>,
    restore_button: &gtk4::Button,
) {
    if ctx.ui.sounds.is_playing(id) {
        ctx.ui.sounds.stop_preview();
    }
    let file_path = sound_row.file_path.borrow().clone();
    let uses_sound = {
        let file_path = file_path.clone();
        move |alarm: &Alarm| file_path.is_some() && alarm.sound_file == file_path
    };
    let in_use_labels: Vec<String> = AlarmStore::load(&ctx.ui.path)
        .map(|store| {
            store
                .alarms()
                .iter()
                .filter(|alarm| uses_sound(alarm))
                .map(|alarm| match alarm.label.trim() {
                    "" => "Untitled Alarm".to_string(),
                    label => label.to_string(),
                })
                .collect()
        })
        .unwrap_or_default();

    let remove = {
        let sounds = ctx.ui.sounds.clone();
        let list_box = list_box.clone();
        let sound_row = sound_row.clone();
        let restore_button = restore_button.clone();
        move || {
            // The first press on a downloaded default deletes its file and
            // leaves the row, ready to download again.
            let keep_row = is_default && sound_row.file_path.borrow().is_some();
            let result = SoundLibrary::load(sound_library_path()).and_then(|mut library| {
                if keep_row {
                    library.clear_download(id)?;
                } else {
                    library.remove(id)?;
                }
                restore_button.set_sensitive(library.has_removed_defaults());
                Ok(())
            });
            if let Err(err) = result {
                tracing::warn!(%err, "failed to remove sound");
            } else if !keep_row {
                list_box.remove(&sound_row.row);
            }
            sounds.notify();
        }
    };
    if in_use_labels.is_empty() {
        remove();
        return;
    }

    let list_text = in_use_labels
        .iter()
        .map(|label| format!("\u{2022} {label}"))
        .collect::<Vec<_>>()
        .join("\n");
    let dialog = adw::AlertDialog::builder()
        .heading("Sound In Use")
        .body(format!(
            "This sound is used by:\n\n{list_text}\n\nRemoving it will reset those alarms to \
             \"(None)\" — they'll still ring, just without sound, until a new one is chosen for \
             them."
        ))
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("remove", "Remove Anyway");
    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, {
        let path = ctx.ui.path.clone();
        let refresh_list = ctx.ui.refresh_list.clone();
        move |_, response| {
            if response != "remove" {
                return;
            }
            if let Ok(mut store) = AlarmStore::load(&path) {
                for alarm in store.alarms().to_vec().into_iter().filter(|alarm| uses_sound(alarm)) {
                    let updated = Alarm { sound_file: None, ..alarm };
                    if let Err(err) = store.upsert(updated) {
                        tracing::warn!(%err, "failed to clear sound_file on affected alarm");
                    }
                }
            }
            remove();
            refresh_list();
        }
    });
    dialog.present(Some(&ctx.window));
}

/// Asks for a file and a label, copies the file into the app's sounds
/// directory, and registers it in the library.
fn add_custom_sound(ctx: &Ctx, rebuild: Rc<dyn Fn()>) {
    let ctx = ctx.clone();
    glib::spawn_future_local(async move {
        let file_dialog = gtk4::FileDialog::builder().title("Choose a sound file").build();
        let Ok(file) = file_dialog.open_future(Some(&ctx.window)).await else {
            return;
        };
        let Some(source_path) = file.path() else {
            return;
        };

        let entry = adw::EntryRow::builder().title("Label").activates_default(true).build();
        if let Some(guess) = source_path.file_stem().and_then(|stem| stem.to_str()) {
            entry.set_text(guess);
        }
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        list.append(&entry);
        let dialog = adw::AlertDialog::builder().heading("Name This Sound").extra_child(&list).build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("add", "Add");
        dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("add"));
        dialog.set_close_response("cancel");
        if dialog.choose_future(&ctx.window).await != "add" {
            return;
        }

        let label = match entry.text().trim() {
            "" => "Custom Sound".to_string(),
            label => label.to_string(),
        };
        let extension = source_path.extension().and_then(|e| e.to_str()).unwrap_or("audio");
        let dest_path = custom_sounds_dir().join(format!("{}.{extension}", Uuid::new_v4()));
        let _ = std::fs::create_dir_all(custom_sounds_dir());
        if let Err(err) = std::fs::copy(&source_path, &dest_path) {
            tracing::error!(%err, "failed to copy custom sound into place");
            return;
        }
        let added = SoundLibrary::load(sound_library_path())
            .and_then(|mut library| library.add_custom(label, dest_path.to_string_lossy().to_string()));
        if let Err(err) = added {
            tracing::error!(%err, "failed to save custom sound");
        }
        rebuild();
        ctx.ui.sounds.notify();
    });
}
