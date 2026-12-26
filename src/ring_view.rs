//! The ringing view, which covers the whole window while an alarm rings. The
//! notification's actions in the background process control the alarm too.

use super::*;

/// Long enough that a second tap meant for one alarm misses the next.
const SWITCH_GUARD: std::time::Duration = std::time::Duration::from_millis(700);

pub struct RingView {
    pub widget: adw::BreakpointBin,
    title: gtk4::Label,
    buttons: gtk4::Box,
    /// The alarms ringing now; the first is the one shown.
    queue: RefCell<Vec<(Uuid, String)>>,
}

impl RingView {
    /// `on_empty` runs after the last alarm leaves the view.
    pub fn new(on_empty: impl Fn() + 'static) -> Rc<Self> {
        let snooze_button = gtk4::Button::builder()
            .label("Snooze")
            .css_classes(["pill", "suggested-action", "cajole-ring-button"])
            .hexpand(true)
            .build();
        let dismiss_button = gtk4::Button::builder()
            .label("Dismiss")
            .css_classes(["pill", "cajole-ring-button"])
            .hexpand(true)
            .build();
        let buttons = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .homogeneous(true)
            .spacing(48)
            .build();
        buttons.append(&snooze_button);
        buttons.append(&dismiss_button);
        let button_clamp = adw::Clamp::builder().maximum_size(480).child(&buttons).build();

        let icon = gtk4::Image::builder()
            .icon_name("net.dunevent.Cajole-symbolic")
            .pixel_size(128)
            .css_classes(["dim-label"])
            .build();
        let title = gtk4::Label::builder()
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .justify(gtk4::Justification::Center)
            .css_classes(["title-1"])
            .build();
        let header = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(36)
            .halign(gtk4::Align::Center)
            .build();
        header.append(&icon);
        header.append(&title);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(60)
            .valign(gtk4::Align::Center)
            .margin_top(36)
            .margin_bottom(36)
            .margin_start(24)
            .margin_end(24)
            .build();
        content.append(&header);
        content.append(&button_clamp);
        let scroller = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .child(&content)
            .build();

        let widget = adw::BreakpointBin::builder()
            .width_request(280)
            .height_request(200)
            .css_classes(["background"])
            .child(&scroller)
            .build();
        let landscape = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxHeight,
            560.0,
            adw::LengthUnit::Sp,
        ));
        let horizontal = gtk4::Orientation::Horizontal.to_value();
        landscape.add_setter(&header, "orientation", Some(&horizontal));
        landscape.add_setter(&header, "spacing", Some(&18i32.to_value()));
        landscape.add_setter(&icon, "pixel-size", Some(&64i32.to_value()));
        landscape.add_setter(&content, "spacing", Some(&24i32.to_value()));
        landscape.add_setter(&buttons, "orientation", Some(&horizontal));
        landscape.add_setter(&buttons, "spacing", Some(&24i32.to_value()));
        landscape.add_setter(&button_clamp, "maximum-size", Some(&960i32.to_value()));
        landscape.add_setter(&button_clamp, "tightening-threshold", Some(&960i32.to_value()));
        widget.add_breakpoint(landscape);

        let view = Rc::new(Self { widget, title, buttons, queue: RefCell::default() });
        let on_empty = Rc::new(on_empty);
        for (button, action) in [(snooze_button, "snooze-alarm"), (dismiss_button, "dismiss-alarm")] {
            let view = Rc::downgrade(&view);
            let on_empty = on_empty.clone();
            button.connect_clicked(move |_| {
                let Some(view) = view.upgrade() else { return };
                let Some(alarm_id) = view.current() else { return };
                Backend.ring_action(action, alarm_id);
                if view.remove(alarm_id) {
                    on_empty();
                }
            });
        }
        view
    }

    fn current(&self) -> Option<Uuid> {
        self.queue.borrow().first().map(|(id, _)| *id)
    }

    pub fn is_ringing(&self) -> bool {
        !self.queue.borrow().is_empty()
    }

    pub fn add(&self, alarm_id: Uuid, label: String) {
        if self.queue.borrow().iter().any(|(id, _)| *id == alarm_id) {
            return;
        }
        self.queue.borrow_mut().push((alarm_id, label));
        self.show_first();
    }

    /// Takes an alarm off the view. Returns whether that emptied it.
    pub fn remove(&self, alarm_id: Uuid) -> bool {
        let was_shown = self.current() == Some(alarm_id);
        let before = self.queue.borrow().len();
        self.queue.borrow_mut().retain(|(id, _)| *id != alarm_id);
        let after = self.queue.borrow().len();
        if was_shown && after > 0 {
            self.show_first();
            self.buttons.set_sensitive(false);
            let buttons = self.buttons.clone();
            glib::timeout_add_local_once(SWITCH_GUARD, move || buttons.set_sensitive(true));
        }
        before > 0 && after == 0
    }

    pub fn take_all(&self) -> Vec<Uuid> {
        self.queue.take().into_iter().map(|(id, _)| id).collect()
    }

    fn show_first(&self) {
        if let Some((_, label)) = self.queue.borrow().first() {
            self.title.set_label(label);
        }
    }
}
