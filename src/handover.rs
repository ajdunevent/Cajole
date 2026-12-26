//! Restarts the background process as the newly installed version, since a
//! Flatpak update leaves the old one running.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use gio::prelude::*;

use crate::scheduler::SchedulerHandle;

/// Created by Flatpak in the running version's files once another version is
/// installed.
const UPDATED_MARKER: &str = "/app/.updated";

const FLATPAK_PORTAL: &str = "org.freedesktop.portal.Flatpak";
const FLATPAK_PATH: &str = "/org/freedesktop/portal/Flatpak";
const SPAWN_LATEST_VERSION: u32 = 2;

/// Flatpak is still finishing the update when the marker appears.
const SETTLE_TIME: Duration = Duration::from_secs(5);

/// How long the new version gets to take over before another attempt.
const TAKEOVER_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Handover {
    scheduler: SchedulerHandle,
    settling: Cell<bool>,
    wanted: Cell<bool>,
    starting: Cell<bool>,
    /// Stops watching when dropped.
    _marker_watch: Option<gio::FileMonitor>,
}

impl Handover {
    pub fn new(scheduler: SchedulerHandle) -> Rc<Self> {
        let this = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let watch = crate::sandbox::is_flatpak()
                .then(|| {
                    gio::File::for_path(UPDATED_MARKER)
                        .monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
                        .inspect_err(|err| tracing::warn!(%err, "cannot watch for updates"))
                        .ok()
                })
                .flatten();
            if let Some(watch) = &watch {
                let weak = weak.clone();
                watch.connect_changed(move |_, _, _, _| {
                    if let Some(this) = weak.upgrade() {
                        this.check_marker();
                    }
                });
            }
            Self {
                scheduler,
                settling: Cell::new(false),
                wanted: Cell::new(false),
                starting: Cell::new(false),
                _marker_watch: watch,
            }
        });
        // After the watch starts, so an update in between is not missed.
        this.check_marker();
        this
    }

    fn check_marker(self: &Rc<Self>) {
        if !Path::new(UPDATED_MARKER).exists() || self.settling.replace(true) {
            return;
        }
        let this = self.clone();
        glib::timeout_add_local_once(SETTLE_TIME, move || this.request());
    }

    /// Hands over now, or as soon as no alarm could be affected.
    pub fn request(self: &Rc<Self>) {
        if !crate::sandbox::is_flatpak() {
            return;
        }
        if !self.wanted.replace(true) {
            tracing::info!("another version is installed; restarting as it when no alarm is near");
        }
        self.retry();
    }

    /// Does nothing unless a handover is wanted. Called after every schedule
    /// check.
    pub fn retry(self: &Rc<Self>) {
        if !self.wanted.get() || self.starting.get() || !self.scheduler.is_safe_to_restart() {
            return;
        }
        self.starting.set(true);
        tracing::info!("starting the installed version");
        let this = self.clone();
        glib::spawn_future_local(async move {
            match spawn_latest().await {
                // This process quits when the new one takes its bus name.
                Ok(()) => glib::timeout_future(TAKEOVER_TIMEOUT).await,
                Err(err) => tracing::warn!(%err, "could not start the installed version"),
            }
            this.starting.set(false);
        });
    }
}

/// Whether `version` comes before `other`, comparing each number in turn. A
/// version that cannot be read is not older.
pub fn is_older(version: &str, other: &str) -> bool {
    let numbers = |version: &str| -> Option<Vec<u32>> {
        version.split('.').map(|part| part.parse().ok()).collect()
    };
    matches!((numbers(version), numbers(other)), (Some(a), Some(b)) if a < b)
}

async fn spawn_latest() -> Result<(), glib::Error> {
    // The portal takes NUL-terminated byte strings.
    let bytes = |text: &str| [text.as_bytes(), b"\0"].concat();
    let conn = gio::bus_get_future(gio::BusType::Session).await?;
    let parameters = glib::Variant::tuple_from_iter([
        bytes("/").to_variant(),
        ["cajole", "--hidden", "--gapplication-replace"].map(bytes).to_vec().to_variant(),
        HashMap::<u32, glib::variant::Handle>::new().to_variant(),
        HashMap::<String, String>::new().to_variant(),
        SPAWN_LATEST_VERSION.to_variant(),
        glib::VariantDict::new(None).end(),
    ]);
    conn.call_future(
        Some(FLATPAK_PORTAL),
        FLATPAK_PATH,
        FLATPAK_PORTAL,
        "Spawn",
        Some(&parameters),
        Some(glib::VariantTy::new("(u)").expect("valid type string")),
        gio::DBusCallFlags::NONE,
        10_000,
    )
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::is_older;

    #[test]
    fn versions_compare_by_number() {
        assert!(is_older("0.1.9", "0.1.10"));
        assert!(is_older("0.2.1", "0.3.0"));
        assert!(!is_older("0.1.10", "0.1.9"));
        assert!(!is_older("0.2.1", "0.2.1"));
        assert!(!is_older("1.0.0", "0.9.9"));
        assert!(!is_older("nightly", "0.2.1"));
    }
}
