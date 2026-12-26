//! The Holiday Mode view: dates, then which regular alarms to pause, then
//! holiday-only alarms. Nothing is written until Done.

use super::*;
use alarm_form::{open_alarm_form, FormRequest, FormSlot};
use alarms_page::{build_alarm_row, with_current_state};
use cajole::draft::{FormDraft, HolidayDraft};
use cajole::holiday::HolidaySettings;
use std::collections::HashSet;

const PAGES: [&str; 3] = ["dates", "exclude", "alarms"];

pub struct HolidayState {
    pub nav: adw::NavigationView,
    start: Rc<RefCell<Option<NaiveDate>>>,
    end: Rc<RefCell<Option<NaiveDate>>>,
    excluded: RefCell<HashSet<Uuid>>,
    /// Holiday alarms added or edited here.
    changed: RefCell<Vec<Alarm>>,
    deleted: RefCell<Vec<Uuid>>,
    form: FormSlot,
    /// The dates and paused alarms on disk when the view was built.
    original: (HolidaySettings, HashSet<Uuid>),
    /// Set by Done and Cancel.
    finished: Cell<bool>,
    exclude_list: gtk4::ListBox,
    alarms_list: gtk4::ListBox,
}

impl HolidayState {
    pub fn build(ctx: &Ctx, draft: Option<HolidayDraft>) -> Rc<Self> {
        let settings = HolidaySettings::load(holiday_path()).unwrap_or_default();
        let excluded: HashSet<Uuid> = AlarmStore::load(&ctx.ui.path)
            .map(|store| store.alarms().iter().filter(|a| a.holiday_excluded).map(|a| a.id).collect())
            .unwrap_or_default();
        let original = (settings.clone(), excluded.clone());
        let page = draft.as_ref().map(|draft| draft.page.clone());
        let form = draft.as_ref().and_then(|draft| draft.form.clone());
        let staged = draft.unwrap_or(HolidayDraft {
            settings,
            excluded: excluded.into_iter().collect(),
            changed: Vec::new(),
            deleted: Vec::new(),
            page: String::new(),
            form: None,
        });
        let list = || {
            gtk4::ListBox::builder()
                .selection_mode(gtk4::SelectionMode::None)
                .css_classes(["boxed-list"])
                .build()
        };
        let state = Rc::new(Self {
            nav: adw::NavigationView::new(),
            start: Rc::new(RefCell::new(staged.settings.start)),
            end: Rc::new(RefCell::new(staged.settings.end)),
            excluded: RefCell::new(staged.excluded.into_iter().collect()),
            changed: RefCell::new(staged.changed),
            deleted: RefCell::new(staged.deleted),
            form: FormSlot::default(),
            original,
            finished: Cell::new(false),
            exclude_list: list(),
            alarms_list: list(),
        });
        state.nav.add(&build_dates_page(ctx, &state));
        state.nav.add(&build_exclude_page(ctx, &state));
        state.nav.add(&build_alarms_page(ctx, &state));

        if let Some(index) = page.and_then(|page| PAGES.iter().position(|p| *p == page)) {
            state.fill_exclude_list(ctx);
            state.fill_alarms_list(ctx);
            state.nav.replace_with_tags(&PAGES[..=index]);
        }
        if let Some(form) = form {
            state.nav.set_animate_transitions(false);
            state.open_form(ctx, None, Some(form));
            state.nav.set_animate_transitions(true);
        }
        state
    }

    fn settings(&self) -> HolidaySettings {
        HolidaySettings { start: *self.start.borrow(), end: *self.end.borrow() }
    }

    /// The unfinished setup, or `None` when nothing was changed.
    pub fn draft(&self) -> Option<HolidayDraft> {
        if self.finished.get() {
            return None;
        }
        let collect = self.form.borrow().clone();
        let form = collect.and_then(|collect| collect());
        let settings = self.settings();
        let unchanged = form.is_none()
            && self.changed.borrow().is_empty()
            && self.deleted.borrow().is_empty()
            && settings == self.original.0
            && *self.excluded.borrow() == self.original.1;
        if unchanged {
            return None;
        }
        let stack = self.nav.navigation_stack();
        let page = (0..stack.n_items())
            .rev()
            .filter_map(|i| stack.item(i).and_downcast::<adw::NavigationPage>())
            .filter_map(|page| page.tag())
            .find(|tag| PAGES.contains(&tag.as_str()))
            .map_or_else(|| PAGES[0].to_string(), Into::into);
        let mut excluded: Vec<Uuid> = self.excluded.borrow().iter().copied().collect();
        excluded.sort();
        Some(HolidayDraft {
            settings,
            excluded,
            changed: self.changed.borrow().clone(),
            deleted: self.deleted.borrow().clone(),
            page,
            form,
        })
    }

    /// Leaves without writing anything.
    fn cancel(&self, ctx: &Ctx) {
        self.finished.set(true);
        window::show_view(ctx, "alarms");
    }

    fn commit(&self, ctx: &Ctx) {
        let settings = self.settings();
        if let Err(err) = settings.save(holiday_path()) {
            tracing::warn!(%err, "failed to save holiday dates");
        }
        if let Ok(mut store) = AlarmStore::load(&ctx.ui.path) {
            for id in self.deleted.borrow().iter() {
                if let Err(err) = store.remove(*id) {
                    tracing::warn!(%err, "failed to delete holiday alarm");
                }
            }
            for alarm in self.changed.borrow().iter() {
                if let Err(err) = store.upsert(alarm.clone()) {
                    tracing::warn!(%err, "failed to save holiday alarm");
                }
                Backend.alarm_changed(alarm.id);
            }
            let excluded = self.excluded.borrow();
            for alarm in store.alarms().to_vec() {
                let holiday_excluded = excluded.contains(&alarm.id);
                if alarm.holiday_excluded != holiday_excluded {
                    if let Err(err) = store.upsert(Alarm { holiday_excluded, ..alarm }) {
                        tracing::warn!(%err, "failed to save holiday exclusion");
                    }
                }
            }
            // The dates may have been narrowed after a holiday alarm was
            // added.
            if let Err(err) =
                cajole::holiday::prune_exhausted(&mut store, &settings, chrono::Local::now())
            {
                tracing::warn!(%err, "failed to prune exhausted holiday alarms");
            }
        }
        Backend.request_reschedule();
        self.finished.set(true);
        window::show_view(ctx, "alarms");
        // Deferred: rebuilding the list in the same frame as the page change is
        // the suspected cause of a freeze seen on phone hardware.
        let refresh_list = ctx.ui.refresh_list.clone();
        glib::idle_add_local_once(move || refresh_list());
    }

    fn fill_exclude_list(self: &Rc<Self>, ctx: &Ctx) {
        while let Some(row) = self.exclude_list.row_at_index(0) {
            self.exclude_list.remove(&row);
        }
        let Ok(store) = AlarmStore::load(&ctx.ui.path) else { return };
        for alarm in store.alarms().iter().filter(|alarm| !alarm.holiday_only) {
            let title = match alarm.label.trim() {
                "" => "(no label)",
                label => label,
            };
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(title))
                .subtitle(alarm.time.format("%H:%M").to_string())
                .build();
            let check = gtk4::CheckButton::builder()
                .active(self.excluded.borrow().contains(&alarm.id))
                .valign(gtk4::Align::Center)
                .build();
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            let id = alarm.id;
            let state = self.clone();
            check.connect_toggled(move |check| {
                let mut excluded = state.excluded.borrow_mut();
                if check.is_active() {
                    excluded.insert(id);
                } else {
                    excluded.remove(&id);
                }
            });
            self.exclude_list.append(&row);
        }
        self.exclude_list.set_visible(self.exclude_list.row_at_index(0).is_some());
    }

    /// The saved holiday alarms with this view's changes applied.
    fn holiday_alarms(&self, ctx: &Ctx) -> Vec<Alarm> {
        let mut alarms: Vec<Alarm> = AlarmStore::load(&ctx.ui.path)
            .map(|store| store.alarms().iter().filter(|a| a.holiday_only).cloned().collect())
            .unwrap_or_default();
        alarms.retain(|alarm| !self.deleted.borrow().contains(&alarm.id));
        for changed in self.changed.borrow().iter() {
            match alarms.iter_mut().find(|alarm| alarm.id == changed.id) {
                Some(alarm) => *alarm = changed.clone(),
                None => alarms.push(changed.clone()),
            }
        }
        alarms.sort_by_key(|alarm| alarm.time);
        alarms
    }

    fn stage(&self, alarm: Alarm) {
        let mut changed = self.changed.borrow_mut();
        match changed.iter_mut().find(|other| other.id == alarm.id) {
            Some(other) => *other = alarm,
            None => changed.push(alarm),
        }
    }

    fn fill_alarms_list(self: &Rc<Self>, ctx: &Ctx) {
        while let Some(row) = self.alarms_list.row_at_index(0) {
            self.alarms_list.remove(&row);
        }
        let use_12h = system_uses_12h_clock();
        for alarm in self.holiday_alarms(ctx) {
            let row = build_alarm_row(
                &alarm,
                use_12h,
                false,
                {
                    let state = self.clone();
                    let alarm = alarm.clone();
                    move |enabled| state.stage(Alarm { enabled, ..alarm.clone() })
                },
                {
                    let state = self.clone();
                    let ctx = ctx.clone();
                    let id = alarm.id;
                    move || {
                        let alarm = state.holiday_alarms(&ctx).into_iter().find(|a| a.id == id);
                        if alarm.is_some() {
                            state.open_form(&ctx, alarm, None);
                        }
                    }
                },
            );
            self.alarms_list.append(&row);
        }
        self.alarms_list.set_visible(self.alarms_list.row_at_index(0).is_some());
    }

    fn open_form(self: &Rc<Self>, ctx: &Ctx, existing: Option<Alarm>, draft: Option<FormDraft>) {
        let settings = self.settings();
        open_alarm_form(
            ctx,
            &self.nav,
            &self.form,
            FormRequest {
                existing,
                draft,
                holiday_bounds: settings.start.zip(settings.end),
                on_save: Rc::new({
                    let state = self.clone();
                    let ctx = ctx.clone();
                    move |alarm| {
                        let current = state.holiday_alarms(&ctx).into_iter().find(|a| a.id == alarm.id);
                        state.stage(match current {
                            Some(current) => with_current_state(alarm, &current),
                            None => alarm,
                        });
                        state.fill_alarms_list(&ctx);
                    }
                }),
                on_delete: Rc::new({
                    let state = self.clone();
                    let ctx = ctx.clone();
                    move |id| {
                        state.changed.borrow_mut().retain(|alarm| alarm.id != id);
                        // An alarm staged here and never saved has nothing on
                        // disk to delete.
                        let saved = AlarmStore::load(&ctx.ui.path).is_ok_and(|s| s.get(id).is_some());
                        if saved {
                            state.deleted.borrow_mut().push(id);
                        }
                        state.fill_alarms_list(&ctx);
                    }
                }),
            },
        );
    }
}

fn explainer(text: &str) -> gtk4::Label {
    gtk4::Label::builder().label(text).wrap(true).xalign(0.0).css_classes(["dim-label"]).build()
}

/// One step: its content, and a bar with Cancel and `forward`.
fn build_step(
    ctx: &Ctx,
    state: &Rc<HolidayState>,
    index: usize,
    children: &[&gtk4::Widget],
    forward: &gtk4::Button,
) -> adw::NavigationPage {
    let body = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(12)
        .margin_end(12)
        .build();
    for child in children {
        body.append(*child);
    }
    let scrolled = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&adw::Clamp::builder().child(&body).build())
        .vexpand(true)
        .build();

    let cancel_button = gtk4::Button::builder().label("Cancel").hexpand(true).halign(gtk4::Align::Start).build();
    cancel_button.connect_clicked({
        let ctx = ctx.clone();
        let state = state.clone();
        move |_| state.cancel(&ctx)
    });
    let bottom_bar = gtk4::Box::builder()
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .build();
    bottom_bar.append(&cancel_button);
    bottom_bar.append(forward);

    let header = adw::HeaderBar::new();
    if index == 0 {
        header.pack_start(&window::build_menu_button(ctx));
    }
    let toolbar_view = adw::ToolbarView::builder().content(&scrolled).build();
    toolbar_view.add_top_bar(&header);
    toolbar_view.add_bottom_bar(&bottom_bar);
    adw::NavigationPage::builder()
        .title(["Holiday Mode", "Pause Alarms", "Holiday Alarms"][index])
        .tag(PAGES[index])
        .child(&toolbar_view)
        .build()
}

fn build_dates_page(ctx: &Ctx, state: &Rc<HolidayState>) -> adw::NavigationPage {
    let today = chrono::Local::now().date_naive();
    let next_button = gtk4::Button::builder().css_classes(["suggested-action"]).build();
    let on_dates_changed: Rc<dyn Fn()> = Rc::new({
        let state = state.clone();
        let next_button = next_button.clone();
        move || {
            // With either date cleared Holiday Mode is off, so there are no
            // further steps.
            let both_set = state.settings().start.zip(state.settings().end).is_some();
            next_button.set_label(if both_set { "Next" } else { "Done" });
        }
    });
    let start_row =
        build_holiday_date_row("Holiday Start", state.start.clone(), move || today, on_dates_changed.clone());
    let end_row = build_holiday_date_row(
        "Holiday End",
        state.end.clone(),
        {
            let start = state.start.clone();
            move || start.borrow().map_or(today, |date| date.max(today))
        },
        on_dates_changed.clone(),
    );
    on_dates_changed();
    let dates_list = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    dates_list.append(&start_row.container);
    dates_list.append(&end_row.container);

    next_button.connect_clicked({
        let ctx = ctx.clone();
        let state = state.clone();
        move |_| {
            if state.settings().start.zip(state.settings().end).is_none() {
                state.commit(&ctx);
                return;
            }
            state.fill_exclude_list(&ctx);
            state.nav.push_by_tag(PAGES[1]);
        }
    });
    let text = explainer(
        "Holiday Mode pauses selected regular alarms and allows setting temporary holiday-only \
         ones. When the period ends, your normal schedule automatically resumes.",
    );
    build_step(ctx, state, 0, &[text.upcast_ref(), dates_list.upcast_ref()], &next_button)
}

fn build_exclude_page(ctx: &Ctx, state: &Rc<HolidayState>) -> adw::NavigationPage {
    let next_button =
        gtk4::Button::builder().label("Next").css_classes(["suggested-action"]).build();
    next_button.connect_clicked({
        let ctx = ctx.clone();
        let state = state.clone();
        move |_| {
            state.fill_alarms_list(&ctx);
            state.nav.push_by_tag(PAGES[2]);
        }
    });
    let text = explainer(
        "Select the regular alarms that should be paused for the duration of the Holiday Mode \
         period.",
    );
    build_step(ctx, state, 1, &[text.upcast_ref(), state.exclude_list.upcast_ref()], &next_button)
}

fn build_alarms_page(ctx: &Ctx, state: &Rc<HolidayState>) -> adw::NavigationPage {
    let add_button = gtk4::Button::builder()
        .label("+ Holiday Alarm")
        .halign(gtk4::Align::Center)
        .build();
    add_button.connect_clicked({
        let ctx = ctx.clone();
        let state = state.clone();
        move |_| state.open_form(&ctx, None, None)
    });
    let done_button =
        gtk4::Button::builder().label("Done").css_classes(["suggested-action"]).build();
    done_button.connect_clicked({
        let ctx = ctx.clone();
        let state = state.clone();
        move |_| state.commit(&ctx)
    });
    build_step(ctx, state, 2, &[add_button.upcast_ref(), state.alarms_list.upcast_ref()], &done_button)
}

/// Converts a `NaiveDate` to the `glib::DateTime` that `GtkCalendar` takes
/// (local midnight).
fn naive_to_glib_date(date: NaiveDate) -> glib::DateTime {
    glib::DateTime::from_local(date.year(), date.month() as i32, date.day() as i32, 0, 0, 0.0)
        .expect("a NaiveDate's own fields are always a valid GDateTime")
}

fn glib_date_to_naive(dt: &glib::DateTime) -> NaiveDate {
    NaiveDate::from_ymd_opt(dt.year(), dt.month() as u32, dt.day_of_month() as u32)
        .expect("GtkCalendar only ever selects a real day of a real month")
}

/// One of the two Holiday Mode date pickers: an `AdwActionRow` (title plus a
/// subtitle showing the staged value or "Not set") that opens a `GtkPopover`
/// containing the `GtkCalendar`, plus an `edit-clear-symbolic` suffix button.
/// A popover because two full calendars do not fit a phone-height screen
/// (confirmed on a real build), and it is the standard GNOME pattern.
struct HolidayDateRow {
    container: gtk4::Widget,
}

/// Builds one row around the caller's `staged` cell, so the page can read
/// both rows' values from one place to drive its Next button without either
/// row knowing the other. `min` is a closure so it reads the other row's
/// current value live; a pick below it snaps the calendar back to the nearest
/// valid date.
///
/// Only the checkmark button commits a date: it stages whatever the calendar
/// shows when pressed. `day-selected` still runs live, but only to snap an
/// out-of-range pick back to `min()`; it never stages or closes anything. Two
/// earlier designs were dropped. Committing on `day-selected` made tapping an
/// already-highlighted day do nothing, since `GtkCalendar` emits that signal
/// only on a change. `GtkCalendar`'s documented `day: 0` "unselect" state
/// would have made every first pick a change, but it panics at runtime in this
/// project's GTK4 version.
fn build_holiday_date_row(
    title: &str,
    staged: Rc<RefCell<Option<NaiveDate>>>,
    min: impl Fn() -> NaiveDate + 'static,
    on_change: Rc<dyn Fn()>,
) -> HolidayDateRow {
    let min: Rc<dyn Fn() -> NaiveDate> = Rc::new(min);
    let initial = *staged.borrow();
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(match initial {
            Some(date) => date.format("%B %-d, %Y").to_string(),
            None => "Not set".to_string(),
        })
        .activatable(true)
        .build();

    let calendar = gtk4::Calendar::builder().build();
    calendar.select_day(&naive_to_glib_date(initial.unwrap_or_else(&*min)));

    let confirm_button = gtk4::Button::builder()
        .icon_name("object-select-symbolic")
        .tooltip_text("Confirm")
        .valign(gtk4::Align::Center)
        .css_classes(["flat"])
        .build();
    let popover_content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .build();
    let confirm_bar = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .halign(gtk4::Align::End)
        .margin_top(4)
        .build();
    confirm_bar.append(&confirm_button);
    popover_content.append(&calendar);
    popover_content.append(&confirm_bar);
    let popover = gtk4::Popover::builder().child(&popover_content).build();
    popover.set_parent(&row);

    calendar.connect_day_selected({
        let min = min.clone();
        move |cal| {
            let picked = glib_date_to_naive(&cal.date());
            let floor = min();
            if picked < floor {
                // Re-enters this handler; the corrected date passes the check
                // above, so it does not recurse further.
                cal.select_day(&naive_to_glib_date(floor));
            }
        }
    });

    confirm_button.connect_clicked({
        let calendar = calendar.clone();
        let min = min.clone();
        let staged = staged.clone();
        let row = row.clone();
        let on_change = on_change.clone();
        let popover = popover.clone();
        move |_| {
            let picked = glib_date_to_naive(&calendar.date());
            // `day-selected` already snaps out-of-range picks back, so the
            // calendar cannot show an invalid day here. The floor is kept
            // because this reads the calendar's raw state, not the handler's
            // result.
            let date = picked.max(min());
            *staged.borrow_mut() = Some(date);
            row.set_subtitle(&date.format("%B %-d, %Y").to_string());
            on_change();
            popover.popdown();
        }
    });

    let clear_button = gtk4::Button::builder()
        .icon_name("edit-clear-symbolic")
        .tooltip_text(format!("Clear {title}"))
        .valign(gtk4::Align::Center)
        .css_classes(["flat"])
        .build();
    clear_button.connect_clicked({
        let staged = staged.clone();
        let row = row.clone();
        let on_change = on_change.clone();
        move |_| {
            *staged.borrow_mut() = None;
            row.set_subtitle("Not set");
            on_change();
        }
    });
    row.add_suffix(&clear_button);

    row.connect_activated({
        let popover = popover.clone();
        move |_| popover.popup()
    });

    HolidayDateRow {
        container: row.upcast(),
    }
}
