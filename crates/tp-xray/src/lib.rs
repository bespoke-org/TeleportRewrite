//! Run Xray sessions, measure latency, sample traffic counters and check routes.

mod api;
mod geo;
pub mod probe;
mod process;

pub use api::XrayClient;
pub use geo::GeoData;
pub use process::{replace_rules, start, validate_config, DatapathSpec, RunningDatapath};

fn now_ms() -> u64 {
    tp_contract::model::timestamp_ms(std::time::SystemTime::now())
}
