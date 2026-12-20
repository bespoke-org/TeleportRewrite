//! Run Xray sessions, measure latency through temporary cores and sample traffic counters.

pub mod probe;
mod process;
mod stats;

pub use process::{read_version, start, validate_config, DatapathSpec, RunningDatapath};
pub use stats::StatsClient;

fn now_ms() -> u64 {
    tp_contract::model::timestamp_ms(std::time::SystemTime::now())
}
