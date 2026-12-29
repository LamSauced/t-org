//! Calendar building blocks: iCalendar parsing/writing, time values,
//! recurrence expansion, and the event/task data model. No storage or I/O.

pub mod ical;
pub mod model;
pub mod recurrence;
pub mod time;
mod windows_zones;

pub use model::{Alarm, ItemData, ItemKind};
pub use recurrence::{Recurrence, RecurrenceError};
pub use time::{IcalDuration, When};
