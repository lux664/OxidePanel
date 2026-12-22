//! OxidePanel domain types.
//!
//! This crate holds everything that is true regardless of how it is shown or
//! how Windows is reached: categories, page ids, the searchable setting
//! entries and their targets, the fuzzy search, and the change/undo model.
//! It has no Win32 and no GPUI dependency and is fully unit-testable.

pub mod category;
pub mod change;
pub mod control_panel;
pub mod entry;
pub mod external;
pub mod index;
pub mod search;

pub use category::Category;
pub use change::{
    ApplyError, ChangeApplier, ChangeId, ChangeOp, ChangeRecord, ChangeState, NewChange,
    Reversibility, Scope, Timestamp, Value,
};
pub use control_panel::ControlPanelItem;
pub use entry::{
    AdminNeed, Availability, BuildRange, MsSettingsUri, PageId, SettingEntry, SettingTarget,
};
pub use external::{ControlPanelName, CplApplet, MscConsole, ProgramCommand, ProtocolUri};
pub use search::{SearchHit, SearchIndex};

/// The product name. Every user-visible mention and every on-disk location
/// (for example `%APPDATA%\OxidePanel`) derives from this one constant.
pub const PRODUCT_NAME: &str = "OxidePanel";
