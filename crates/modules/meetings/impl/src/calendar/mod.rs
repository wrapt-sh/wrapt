//! Calendar sync on the Meetings side (plan G6, ADR-0046 "Decision" and "As built (SV3b)"):
//! conference detection, the per-user event cache, identity and merge, series, the calendar
//! evidence for `held`, and the "Connect your Google Calendar" prompt.

mod cache;
pub mod conference;
pub(crate) mod connect;
mod held;
mod ingest;
mod merge;
pub(crate) mod resolve;
mod series;
mod zoom_host;

pub use held::{HELD_KIND, held_job, held_schedule};
pub(crate) use ingest::event_job_draft;
pub use ingest::{
    CALENDAR_CONNECTED_CONSUMER, CALENDAR_CONSUMER, CALENDAR_EVENT_KIND,
    calendar_connected_consumer, calendar_event_job, calendar_ingest_consumer,
};
pub use resolve::resolve_event_now;
pub use series::{
    EXPAND_KIND, SERIES_HORIZON_KIND, expand_series_job, series_horizon_job,
    series_horizon_schedule,
};
pub(crate) use zoom_host::known as zoom_host_known;
pub use zoom_host::{ZOOM_HOST_KIND, zoom_host_job};
