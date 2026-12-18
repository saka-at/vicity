//! The gate's judge as a library: a run's log read into a summary and a
//! verdict ([`report`]), the layer's performance log ([`perf`]) and the
//! leaderboards' figures of it ([`board`]), runs compared ([`compare`]) and
//! the scenario files ([`scenario`]). `vicity-gate` (src/main.rs) is its
//! command line; the launcher's Benchmark links it, so that a log gives the
//! same numbers in both (tools/gate/README.md).

pub mod board;
pub mod compare;
pub mod json;
pub mod perf;
pub mod report;
pub mod scenario;
pub mod suite;
