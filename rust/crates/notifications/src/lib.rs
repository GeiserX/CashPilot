//! Notification policy and payloads. The caller supplies local time, catalog
//! data and configured channels, and owns persistence and all delivery I/O.

mod delivery;
mod preferences;
mod redact;

pub use delivery::{Alert, Channel, Channels, Payload, Plan, RowAction};
pub use preferences::{CONFIG_KEY, GROUPS, Group, LocalTime, Preferences, PushDecision, group_of};
pub use redact::{DeviceMasks, mask_device_id};
