//! shrunk - a tiny time series database with queryable compression.
//!
//! ```no_run
//! use shrunk::{Db, Query};
//! let mut db = Db::new();
//! db.write("cpu", 1_700_000_000_000, 42.0).unwrap();
//! assert_eq!(db.query(&Query::new("cpu", 0, i64::MAX)).unwrap().points.len(), 1);
//! ```

pub mod bits;
pub mod block;
pub mod codec;
mod crc;
pub mod db;
pub mod gen;
mod select;
mod wal;

pub use block::{Block, BLOCK_HEADER_BYTES, BLOCK_RECORD_OVERHEAD, DOLPHIN_MIN_SKIP_RATE};
pub use codec::{Codec, PREDICTOR_SAMPLE_POINTS, PREDICTOR_SCRATCH_BYTES};
pub use db::{
    Agg, AggResult, CodecStat, Db, DeleteResult, Error, Predicate, Query, QueryResult, QueryStats,
    Result, SeriesSummary, DEFAULT_BLOCK_POINTS, FORMAT_MAGIC, FORMAT_VERSION,
};
pub use select::{SelectParam, SelectResult, SelectRows, SelectStatement, SelectValue};

/// One sample: a millisecond timestamp and an `f64` value.
#[derive(Clone, Copy, Debug)]
pub struct Point {
    pub ts: i64,
    pub value: f64,
}

impl Point {
    pub fn new(ts: i64, value: f64) -> Self {
        Self { ts, value }
    }
}

/// Bitwise equality so `NaN` values round-trip cleanly.
impl PartialEq for Point {
    fn eq(&self, other: &Self) -> bool {
        self.ts == other.ts && self.value.to_bits() == other.value.to_bits()
    }
}
