//! Re-exports Moon's [`TrustDialog`](crate::dialog::TrustDialog) under the legacy
//! [`SecurityModal`] path so existing workspace callers and tests resolve to the
//! canonical UC-10 / 04 C.13.3 trust dialog.

pub use crate::dialog::TrustDialog as SecurityModal;
