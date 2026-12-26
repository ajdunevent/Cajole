//! Unsaved edits, kept on disk so closing the window does not lose them.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::holiday::HolidaySettings;
use crate::model::Alarm;

/// An alarm form that was open with unsaved changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormDraft {
    pub alarm: Alarm,
    pub is_new: bool,
}

/// Holiday Mode setup that was started and neither finished nor cancelled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HolidayDraft {
    pub settings: HolidaySettings,
    pub excluded: Vec<Uuid>,
    /// Holiday alarms added or edited.
    pub changed: Vec<Alarm>,
    /// Holiday alarms deleted.
    pub deleted: Vec<Uuid>,
    pub page: String,
    pub form: Option<FormDraft>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Drafts {
    pub alarm: Option<FormDraft>,
    pub holiday: Option<HolidayDraft>,
    /// The view that was showing.
    pub view: Option<String>,
}

impl Drafts {
    pub fn is_empty(&self) -> bool {
        self.alarm.is_none() && self.holiday.is_none()
    }

    /// An unreadable file counts as no drafts.
    pub fn load(path: impl AsRef<Path>) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Removes the file when there is nothing to keep.
    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        if self.is_empty() {
            return match std::fs::remove_file(path) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
                _ => Ok(()),
            };
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&temporary, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, NaiveTime};

    fn form() -> FormDraft {
        FormDraft {
            alarm: Alarm::new("Work", NaiveTime::from_hms_opt(6, 30, 0).unwrap()),
            is_new: true,
        }
    }

    #[test]
    fn drafts_round_trip_and_an_empty_save_removes_the_file() {
        let dir = std::env::temp_dir().join(format!("cajole-draft-{}", Uuid::new_v4()));
        let path = dir.join("drafts.json");
        let drafts = Drafts {
            alarm: Some(form()),
            holiday: Some(HolidayDraft {
                settings: HolidaySettings {
                    start: NaiveDate::from_ymd_opt(2027, 1, 2),
                    end: None,
                },
                excluded: vec![Uuid::new_v4()],
                changed: vec![form().alarm],
                deleted: vec![Uuid::new_v4()],
                page: "exclude".to_string(),
                form: Some(form()),
            }),
            view: Some("holiday".to_string()),
        };
        drafts.save(&path).unwrap();
        assert_eq!(Drafts::load(&path), drafts);

        Drafts::default().save(&path).unwrap();
        assert!(!path.exists());
        Drafts::default().save(&path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_file_loads_as_no_drafts() {
        let path = std::env::temp_dir().join(format!("cajole-draft-{}.json", Uuid::new_v4()));
        std::fs::write(&path, b"{\"alarm\": 3").unwrap();
        assert!(Drafts::load(&path).is_empty());
        std::fs::remove_file(path).unwrap();
    }
}
