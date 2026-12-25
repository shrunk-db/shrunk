//! Time series database: series, compressed blocks, queries, aggregates, lifecycle, and v3 storage.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::block::{Block, Payload, BLOCK_HEADER_BYTES, MAX_BLOCK_POINTS, MAX_PAYLOAD_BYTES};
use crate::codec::Codec;
use crate::crc::crc32;
use crate::select::{BlockMatch, WhereExpr};
use crate::wal::{self, Wal};
use crate::Point;

#[cfg(all(unix, feature = "experimental-parallel-aggregate"))]
#[path = "aggregate_parallel.rs"]
mod aggregate_parallel;

#[cfg(test)]
#[path = "predictor_sampling_bench.rs"]
mod predictor_sampling_bench;

pub type Result<T> = std::result::Result<T, Error>;

const fn magic_for(v: u16) -> [u8; 8] {
    let (hi, lo) = (b'0' + (v / 10) as u8, b'0' + (v % 10) as u8);
    [b'S', b'H', b'R', b'U', b'N', b'K', hi, lo]
}

const VERSION_V1: u16 = 1;
const VERSION_V2: u16 = 2;
pub const FORMAT_VERSION: u16 = 3;
pub const FORMAT_MAGIC: [u8; 8] = magic_for(FORMAT_VERSION);
pub const DEFAULT_BLOCK_POINTS: usize = 1024;
const MAGIC_V1: [u8; 8] = magic_for(VERSION_V1);
const MAGIC_V2: [u8; 8] = magic_for(VERSION_V2);
const MAX_SERIES: usize = 1_000_000;
const MAX_SERIES_NAME: usize = 1024;
const MAX_BLOCK_SIZE: usize = MAX_BLOCK_POINTS as usize;
const MAX_DB_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_LEGACY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TOTAL_BLOCKS: usize = 1_000_000;
const MAX_BATCH_POINTS: usize = 1_000_000;
const MAX_QUERY_POINTS: usize = 16_000_000;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Io(std::io::Error),
    Format(String),
    InvalidInput(String),
    Limit(String),
    Locked(String),
    UnknownSeries(String),
    OutOfOrder { series: String, last: i64, got: i64 },
    Duplicate { series: String, ts: i64 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Format(m) => write!(f, "corrupt database: {m}"),
            Self::InvalidInput(m) | Self::Limit(m) | Self::Locked(m) => write!(f, "{m}"),
            Self::UnknownSeries(s) => write!(f, "unknown series: {s}"),
            Self::OutOfOrder { series, last, got } => {
                write!(f, "out-of-order {series}: {last}>{got}")
            }
            Self::Duplicate { series, ts } => write!(f, "duplicate ts {ts} in {series}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Predicate {
    Gt(f64),
    Ge(f64),
    Lt(f64),
    Le(f64),
    Eq(f64),
    Ne(f64),
}

impl Predicate {
    pub fn matches(self, v: f64) -> bool {
        match self {
            Self::Gt(x) => v > x,
            Self::Ge(x) => v >= x,
            Self::Lt(x) => v < x,
            Self::Le(x) => v <= x,
            Self::Eq(x) => v == x,
            Self::Ne(x) => v != x,
        }
    }

    pub(super) fn may_match(self, b: &Block) -> bool {
        if b.has_nan {
            return true;
        }
        match self {
            Self::Gt(x) => b.v_max > x,
            Self::Ge(x) => b.v_max >= x,
            Self::Lt(x) => b.v_min < x,
            Self::Le(x) => b.v_min <= x,
            Self::Eq(x) => x >= b.v_min && x <= b.v_max,
            Self::Ne(x) => !(b.v_min == b.v_max && b.v_min == x),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agg {
    Count,
    Sum,
    Min,
    Max,
    Avg,
}

impl Agg {
    pub fn parse(s: &str) -> Option<Agg> {
        match s {
            "count" => Some(Self::Count),
            "sum" => Some(Self::Sum),
            "min" => Some(Self::Min),
            "max" => Some(Self::Max),
            "avg" | "mean" => Some(Self::Avg),
            _ => None,
        }
    }
}

#[derive(Default)]
struct AggAcc {
    count: u64,
    sum: f64,
    extreme: Option<f64>,
    matched: bool,
}

impl AggAcc {
    fn fold(&mut self, agg: Agg, v: f64) {
        self.matched = true;
        match agg {
            Agg::Count => self.count += 1,
            Agg::Sum if !v.is_nan() => self.sum += v,
            Agg::Avg if !v.is_nan() => {
                self.sum += v;
                self.count += 1;
            }
            Agg::Min if !v.is_nan() => self.extreme = Some(self.extreme.map_or(v, |e| e.min(v))),
            Agg::Max if !v.is_nan() => self.extreme = Some(self.extreme.map_or(v, |e| e.max(v))),
            _ => {}
        }
    }

    fn fold_block(&mut self, agg: Agg, b: &Block) -> bool {
        match agg {
            Agg::Count => self.count += u64::from(b.count),
            Agg::Sum | Agg::Avg => {
                let Some(s) = b.sum else { return false };
                self.sum += s;
                self.count += u64::from(b.count);
            }
            Agg::Min if !b.has_nan => {
                self.extreme = Some(self.extreme.map_or(b.v_min, |e| e.min(b.v_min)));
            }
            Agg::Max if !b.has_nan => {
                self.extreme = Some(self.extreme.map_or(b.v_max, |e| e.max(b.v_max)));
            }
            _ => return false,
        }
        self.matched = true;
        true
    }

    fn finish(&self, agg: Agg) -> Option<f64> {
        match agg {
            Agg::Count if self.matched => Some(self.count as f64),
            Agg::Sum if self.matched => Some(self.sum),
            Agg::Avg if self.count > 0 => Some(self.sum / self.count as f64),
            Agg::Min | Agg::Max => self.extreme,
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct QueryStats {
    pub blocks_total: usize,
    pub blocks_visited: usize,
    pub blocks_decoded: usize,
    pub blocks_skipped_time: usize,
    pub blocks_skipped_value: usize,
    pub blocks_skipped_limit: usize,
    pub fast_blocks: usize,
    pub points_decoded: usize,
    pub pending_points: usize,
    pub bytes_decoded: usize,
}

impl QueryStats {
    pub fn compression_skips(&self) -> usize {
        self.blocks_skipped_time + self.blocks_skipped_value
    }
}

pub struct Query<'a> {
    pub series: &'a str,
    pub start: i64,
    pub end: i64,
    pub predicate: Option<Predicate>,
    pub limit: Option<usize>,
}

impl<'a> Query<'a> {
    pub fn new(series: &'a str, start: i64, end: i64) -> Self {
        Self {
            series,
            start,
            end,
            predicate: None,
            limit: None,
        }
    }
    pub fn filter(mut self, p: Predicate) -> Self {
        self.predicate = Some(p);
        self
    }
    pub fn limit(mut self, n: usize) -> Self {
        self.limit = Some(n);
        self
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ScanRange<'a> {
    pub start: i64,
    pub end: i64,
    pub predicates: &'a [Predicate],
    // Sorted timestamp exclusions from comparisons such as timestamp <> 10.
    pub excluded: &'a [i64],
    pub descending: bool,
    // Disjunctions that still need checking after the conjunctive bounds and filters.
    pub residual: &'a [WhereExpr],
}

impl<'a> ScanRange<'a> {
    fn new(start: i64, end: i64, predicates: &'a [Predicate]) -> Self {
        Self {
            start,
            end,
            predicates,
            excluded: &[],
            descending: false,
            residual: &[],
        }
    }

    fn covers(self, b: &Block, residual: BlockMatch) -> bool {
        let first = self.excluded.partition_point(|ts| *ts < b.t_min);
        self.predicates.is_empty()
            && self.start <= b.t_min
            && b.t_max <= self.end
            && self.excluded.get(first).is_none_or(|ts| *ts > b.t_max)
            && residual == BlockMatch::All
    }
}

enum ScanInput<'a> {
    Block(&'a Block, BlockMatch),
    Point(Point),
}

enum ScanStep {
    Continue,
    FoldedBlock,
    Stop,
}

#[derive(Debug)]
pub struct QueryResult {
    pub points: Vec<Point>,
    pub stats: QueryStats,
}

#[derive(Debug)]
pub struct AggResult {
    pub value: Option<f64>,
    pub stats: QueryStats,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeleteResult {
    pub points_deleted: u64,
    pub blocks_dropped: usize,
    pub blocks_rewritten: usize,
}

#[derive(Clone, Debug)]
pub struct CodecStat {
    pub codec: &'static str,
    pub blocks: usize,
    pub bytes: usize,
}

#[derive(Clone, Debug)]
pub struct SeriesSummary {
    pub name: String,
    pub points: u64,
    pub blocks: usize,
    pub payload_bytes: usize,
    pub stored_bytes: usize,
    pub raw_bytes: u64,
    pub codecs: Vec<CodecStat>,
}

impl SeriesSummary {
    pub fn ratio(&self) -> f64 {
        if self.stored_bytes == 0 {
            0.0
        } else {
            self.raw_bytes as f64 / self.stored_bytes as f64
        }
    }
    pub fn bits_per_point(&self) -> f64 {
        if self.points == 0 {
            0.0
        } else {
            self.stored_bytes as f64 * 8.0 / self.points as f64
        }
    }
}

#[derive(Debug)]
struct Series {
    name: String,
    blocks: Vec<Block>,
    pending: Vec<Point>,
    last_ts: Option<i64>,
}

impl Series {
    fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            blocks: Vec::new(),
            pending: Vec::new(),
            last_ts: None,
        }
    }

    fn oldest(&self) -> Option<i64> {
        self.blocks
            .first()
            .map(|b| b.t_min)
            .or_else(|| self.pending.first().map(|p| p.ts))
    }

    fn pending_from(&self, start: i64) -> &[Point] {
        &self.pending[self.pending.partition_point(|p| p.ts < start)..]
    }

    fn flush(&mut self, bs: usize) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        if self.blocks.last().is_some_and(|b| (b.count as usize) < bs) {
            let mut merged = self
                .blocks
                .last()
                .unwrap()
                .decode()
                .map_err(Error::Format)?;
            merged.append(&mut self.pending);
            self.blocks.pop();
            self.blocks.extend(merged.chunks(bs).map(Block::build));
        } else {
            self.blocks.push(Block::build(&self.pending));
            self.pending.clear();
        }
        Ok(())
    }

    fn point_count(&self) -> u64 {
        self.blocks.iter().map(|b| u64::from(b.count)).sum::<u64>() + self.pending.len() as u64
    }

    fn scan<F>(
        &self,
        range: ScanRange<'_>,
        limit_zero: bool,
        mut visit: F,
    ) -> Result<(QueryStats, bool)>
    where
        F: FnMut(ScanInput<'_>) -> Result<ScanStep>,
    {
        let mut st = QueryStats {
            blocks_total: self.blocks.len(),
            pending_points: self.pending.len(),
            ..Default::default()
        };
        let ScanRange {
            start,
            end,
            descending,
            predicates,
            ..
        } = range;
        if limit_zero || start > end {
            if limit_zero {
                st.blocks_skipped_limit = st.blocks_total;
            } else {
                st.blocks_skipped_time = st.blocks_total;
            }
            return Ok((st, limit_zero));
        }
        let candidates = if descending {
            &self.blocks[..self.blocks.partition_point(|b| b.t_min <= end)]
        } else {
            &self.blocks[self.blocks.partition_point(|b| b.t_max < start)..]
        };
        st.blocks_skipped_time = st.blocks_total - candidates.len();
        let step_point = |visit: &mut F, p| {
            visit(ScanInput::Point(p)).map(|step| matches!(step, ScanStep::Stop))
        };
        let scan_pending = |visit: &mut F| {
            let pending = self.pending_from(start);
            let points = &pending[..pending.partition_point(|p| p.ts <= end)];
            scan_points(points.iter().copied(), range, |p| step_point(visit, p))
        };
        let mut stopped = descending && scan_pending(&mut visit)?;
        let mut blocks = candidates.iter();
        while !stopped {
            let Some(b) = next_in_order(&mut blocks, descending) else {
                break;
            };
            if b.t_min > end || b.t_max < start {
                st.blocks_skipped_time += blocks.len() + 1;
                break;
            }
            let residual_match = WhereExpr::block_and(range.residual, b);
            // Even a skipped block can mark the end of the last requested bucket.
            match visit(ScanInput::Block(b, residual_match))? {
                ScanStep::Stop => {
                    stopped = true;
                    break;
                }
                ScanStep::FoldedBlock => {
                    st.blocks_visited += 1;
                    st.fast_blocks += 1;
                    continue;
                }
                ScanStep::Continue => {}
            }
            if residual_match == BlockMatch::NoneByTime {
                st.blocks_skipped_time += 1;
                continue;
            }
            st.blocks_visited += 1;
            if residual_match == BlockMatch::NoneByValue
                || predicates.iter().any(|p| !p.may_match(b))
            {
                st.blocks_skipped_value += 1;
                continue;
            }
            let pts = b.decode().map_err(Error::Format)?;
            st.blocks_decoded += 1;
            st.points_decoded += pts.len();
            st.bytes_decoded += b.payload.len();
            stopped = scan_points(pts.into_iter(), range, |p| step_point(&mut visit, p))?;
        }
        if !stopped && !descending {
            stopped = scan_pending(&mut visit)?;
        }
        st.blocks_skipped_limit = st
            .blocks_total
            .saturating_sub(st.blocks_visited + st.blocks_skipped_time);
        Ok((st, stopped))
    }
}

fn next_in_order<I: DoubleEndedIterator>(iter: &mut I, descending: bool) -> Option<I::Item> {
    if descending {
        iter.next_back()
    } else {
        iter.next()
    }
}

fn scan_points(
    mut points: impl DoubleEndedIterator<Item = Point>,
    range: ScanRange<'_>,
    mut visit: impl FnMut(Point) -> Result<bool>,
) -> Result<bool> {
    while let Some(p) = next_in_order(&mut points, range.descending) {
        if p.ts >= range.start
            && p.ts <= range.end
            && range.excluded.binary_search(&p.ts).is_err()
            && range.predicates.iter().all(|pr| pr.matches(p.value))
            && range.residual.iter().all(|expr| expr.matches(p))
            && visit(p)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug)]
pub struct Db {
    block_size: usize,
    format_version: u16,
    series: BTreeMap<String, Series>,
    path: Option<PathBuf>,
    wal: Option<Wal>,
}

impl Default for Db {
    fn default() -> Self {
        Self::new()
    }
}

impl Db {
    pub fn new() -> Self {
        Self::with_block_size(DEFAULT_BLOCK_POINTS)
    }

    pub fn with_block_size(block_size: usize) -> Self {
        let block_size = block_size.clamp(1, MAX_BLOCK_SIZE);
        Self {
            block_size,
            format_version: FORMAT_VERSION,
            series: BTreeMap::new(),
            path: None,
            wal: None,
        }
    }

    pub fn block_size(&self) -> usize {
        self.block_size
    }
    pub fn format_version(&self) -> u16 {
        self.format_version
    }
    pub fn series_names(&self) -> Vec<&str> {
        self.series.keys().map(String::as_str).collect()
    }
    pub fn point_count(&self) -> u64 {
        self.series.values().map(Series::point_count).sum()
    }
    pub fn oldest_timestamp(&self) -> Option<i64> {
        self.series.values().filter_map(Series::oldest).min()
    }

    pub fn write(&mut self, series: &str, ts: i64, value: f64) -> Result<()> {
        self.write_many(series, &[Point { ts, value }])
    }

    pub fn write_many(&mut self, series: &str, points: &[Point]) -> Result<()> {
        self.ensure_writable()?;
        if points.is_empty() {
            return Ok(());
        }
        if points.len() > MAX_BATCH_POINTS {
            return Err(Error::Limit("batch exceeds point limit".into()));
        }
        check_series(series, !self.series.contains_key(series), self.series.len())?;
        let mut prev = self.series.get(series).and_then(|s| s.last_ts);
        for p in points {
            if let Some(last) = prev {
                if p.ts < last {
                    return Err(Error::OutOfOrder {
                        series: series.into(),
                        last,
                        got: p.ts,
                    });
                }
                if p.ts == last {
                    return Err(Error::Duplicate {
                        series: series.into(),
                        ts: p.ts,
                    });
                }
            }
            prev = Some(p.ts);
        }
        self.apply_points(series, points)
    }

    fn apply_points(&mut self, series: &str, points: &[Point]) -> Result<()> {
        let bs = self.block_size;
        let cur_p = self.series.get(series).map_or(0, |s| s.pending.len());
        let cur_b: usize = self
            .series
            .values()
            .map(|s| s.blocks.len() + usize::from(!s.pending.is_empty()))
            .sum();
        let next = cur_b
            .saturating_sub(usize::from(cur_p > 0))
            .saturating_add((cur_p + points.len()).div_ceil(bs));
        if next > MAX_TOTAL_BLOCKS {
            return Err(Error::Limit("snapshot block budget exceeded".into()));
        }
        if let Some(wal) = self.wal.as_mut() {
            wal.append(series, points)?;
        }
        let s = self
            .series
            .entry(series.into())
            .or_insert_with(|| Series::new(series));
        s.last_ts = points.last().map(|p| p.ts);
        s.pending.extend_from_slice(points);
        let full = s.pending.len() / bs;
        if full > 0 {
            let tail = s.pending.split_off(full * bs);
            s.blocks
                .extend(s.pending.chunks_exact(bs).map(Block::build));
            s.pending = tail;
        }
        Ok(())
    }

    pub fn append(&mut self, series: &str, points: &[Point]) -> Result<()> {
        if self.wal.is_none() {
            return Err(Error::InvalidInput("append requires Db::open_rw".into()));
        }
        self.write_many(series, points)
    }

    pub fn flush(&mut self, series: &str) -> Result<()> {
        self.ensure_writable()?;
        let bs = self.block_size;
        self.series
            .get_mut(series)
            .ok_or_else(|| Error::UnknownSeries(series.into()))?
            .flush(bs)?;
        self.check_blocks()
    }

    pub fn flush_all(&mut self) -> Result<()> {
        self.ensure_writable()?;
        let bs = self.block_size;
        for s in self.series.values_mut() {
            s.flush(bs)?;
        }
        self.check_blocks()
    }

    fn check_blocks(&self) -> Result<()> {
        let n: usize = self.series.values().map(|s| s.blocks.len()).sum();
        if n > MAX_TOTAL_BLOCKS {
            return Err(Error::Limit("snapshot block budget exceeded".into()));
        }
        Ok(())
    }

    fn ensure_writable(&self) -> Result<()> {
        if let Some(wal) = &self.wal {
            wal.ensure_healthy()?;
        }
        Ok(())
    }

    fn get_series(&self, name: &str) -> Result<&Series> {
        self.series
            .get(name)
            .ok_or_else(|| Error::UnknownSeries(name.into()))
    }

    pub fn query(&self, q: &Query) -> Result<QueryResult> {
        let range = ScanRange::new(q.start, q.end, q.predicate.as_slice());
        let (points, stats) = self.query_projected(q.series, range, q.limit, |p| p)?;
        Ok(QueryResult { points, stats })
    }

    pub(crate) fn query_projected<T>(
        &self,
        series: &str,
        range: ScanRange<'_>,
        limit: Option<usize>,
        project: impl Fn(Point) -> T,
    ) -> Result<(Vec<T>, QueryStats)> {
        let s = self.get_series(series)?;
        let limit = limit.unwrap_or(usize::MAX);
        let mut out = Vec::new();
        let (stats, _) = s.scan(range, limit == 0, |input| {
            let ScanInput::Point(p) = input else {
                return Ok(ScanStep::Continue);
            };
            push_limited(&mut out, project(p))?;
            if out.len() == limit {
                Ok(ScanStep::Stop)
            } else {
                Ok(ScanStep::Continue)
            }
        })?;
        Ok((out, stats))
    }

    pub fn aggregate(
        &self,
        series: &str,
        start: i64,
        end: i64,
        agg: Agg,
        pred: Option<Predicate>,
    ) -> Result<AggResult> {
        self.aggregate_scan(
            series,
            ScanRange::new(start, end, pred.as_slice()),
            agg,
            false,
        )
    }

    pub(crate) fn aggregate_scan(
        &self,
        series: &str,
        range: ScanRange<'_>,
        agg: Agg,
        limit_zero: bool,
    ) -> Result<AggResult> {
        let s = self.get_series(series)?;
        let mut acc = AggAcc::default();
        #[cfg(all(unix, feature = "experimental-parallel-aggregate"))]
        let (start, end) = (range.start, range.end);
        #[cfg(all(unix, feature = "experimental-parallel-aggregate"))]
        let parallel_pred = match range.predicates {
            [pr] if start <= end
                && range.excluded.is_empty()
                && range.residual.is_empty()
                && !limit_zero =>
            {
                Some(*pr)
            }
            _ => None,
        };
        #[cfg(all(unix, feature = "experimental-parallel-aggregate"))]
        if let Some(pr) = parallel_pred {
            let first = s.blocks.partition_point(|b| b.t_max < start);
            if let Some(mut st) =
                aggregate_parallel::try_fold(&s.blocks[first..], start, end, pr, |p| {
                    acc.fold(agg, p.value);
                })?
            {
                for &p in s.pending_from(start).iter().take_while(|p| p.ts <= end) {
                    if pr.matches(p.value) {
                        acc.fold(agg, p.value);
                    }
                }
                (st.blocks_total, st.pending_points) = (s.blocks.len(), s.pending.len());
                st.blocks_skipped_time = s.blocks.len().saturating_sub(st.blocks_visited);
                return Ok(AggResult {
                    value: acc.finish(agg),
                    stats: st,
                });
            }
        }
        let (stats, _) = s.scan(range, limit_zero, |input| {
            match input {
                ScanInput::Block(b, residual)
                    if range.covers(b, residual) && acc.fold_block(agg, b) =>
                {
                    return Ok(ScanStep::FoldedBlock);
                }
                ScanInput::Point(p) => acc.fold(agg, p.value),
                ScanInput::Block(..) => {}
            }
            Ok(ScanStep::Continue)
        })?;
        Ok(AggResult {
            value: acc.finish(agg),
            stats,
        })
    }

    pub fn downsample(
        &self,
        s: &str,
        start: i64,
        end: i64,
        iv: i64,
        agg: Agg,
    ) -> Result<QueryResult> {
        self.downsample_impl(s, start, end, iv, agg, usize::MAX)
    }

    pub fn downsample_with_limit(
        &self,
        s: &str,
        start: i64,
        end: i64,
        iv: i64,
        agg: Agg,
        limit: usize,
    ) -> Result<QueryResult> {
        if limit > MAX_QUERY_POINTS {
            return Err(Error::Limit("downsample limit exceeded".into()));
        }
        self.downsample_impl(s, start, end, iv, agg, limit)
    }

    fn downsample_impl(
        &self,
        series: &str,
        start: i64,
        end: i64,
        iv: i64,
        agg: Agg,
        limit: usize,
    ) -> Result<QueryResult> {
        let range = ScanRange::new(start, end, &[]);
        let (points, stats) =
            self.aggregate_buckets(series, range, iv, agg, limit, |ts, value| {
                value.map(|v| Point::new(ts, v))
            })?;
        Ok(QueryResult { points, stats })
    }

    pub(crate) fn aggregate_buckets<T>(
        &self,
        series: &str,
        range: ScanRange<'_>,
        width: i64,
        agg: Agg,
        limit: usize,
        project: impl Fn(i64, Option<f64>) -> Option<T>,
    ) -> Result<(Vec<T>, QueryStats)> {
        if width <= 0 {
            return Err(Error::InvalidInput("interval must be positive".into()));
        }
        if range.descending {
            return Err(Error::InvalidInput(
                "bucket scans require ascending order".into(),
            ));
        }
        let s = self.get_series(series)?;
        let mut current = None::<(i64, AggAcc)>;
        let mut rows = Vec::new();
        let flush = |current: &mut Option<(i64, AggAcc)>, rows: &mut Vec<T>| -> Result<()> {
            if let Some((key, acc)) = current.take() {
                // The earliest bucket may begin below i64::MIN.
                if let Some(row) = project(key.saturating_mul(width), acc.finish(agg)) {
                    push_limited(rows, row)?;
                }
            }
            Ok(())
        };
        let (stats, stopped) = s.scan(range, limit == 0, |input| {
            let ts = match input {
                ScanInput::Block(b, _) => b.t_min,
                ScanInput::Point(p) => p.ts,
            };
            let key = ts.div_euclid(width);
            if current
                .as_ref()
                .is_some_and(|(previous, _)| *previous != key)
            {
                // Finish the previous bucket before counting it toward LIMIT.
                // The new input has not been folded yet.
                flush(&mut current, &mut rows)?;
                if rows.len() == limit {
                    return Ok(ScanStep::Stop);
                }
            }

            match input {
                ScanInput::Block(b, residual) => {
                    if key == b.t_max.div_euclid(width)
                        && range.covers(b, residual)
                        && current
                            .get_or_insert_with(|| (key, AggAcc::default()))
                            .1
                            .fold_block(agg, b)
                    {
                        return Ok(ScanStep::FoldedBlock);
                    }
                }
                ScanInput::Point(p) => current
                    .get_or_insert_with(|| (key, AggAcc::default()))
                    .1
                    .fold(agg, p.value),
            }
            Ok(ScanStep::Continue)
        })?;
        if !stopped {
            flush(&mut current, &mut rows)?;
        }
        Ok((rows, stats))
    }

    pub fn rollup(
        &mut self,
        src: &str,
        dst: &str,
        start: i64,
        end: i64,
        iv: i64,
        agg: Agg,
    ) -> Result<u64> {
        self.rollup_with_limit(src, dst, start..=end, iv, agg, MAX_QUERY_POINTS)
    }

    pub fn rollup_with_limit(
        &mut self,
        src: &str,
        dst: &str,
        range: std::ops::RangeInclusive<i64>,
        iv: i64,
        agg: Agg,
        max_b: usize,
    ) -> Result<u64> {
        if max_b == 0 || max_b > MAX_QUERY_POINTS || src == dst || self.series.contains_key(dst) {
            return Err(Error::InvalidInput(
                "invalid rollup target or bucket limit".into(),
            ));
        }
        check_series(dst, true, self.series.len())?;
        let res = self.downsample_impl(
            src,
            *range.start(),
            *range.end(),
            iv,
            agg,
            max_b.saturating_add(1),
        )?;
        if res.points.len() > max_b {
            return Err(Error::Limit("rollup bucket limit exceeded".into()));
        }
        let mut rep = Series::new(dst);
        rep.last_ts = res.points.last().map(|p| p.ts);
        rep.blocks
            .extend(res.points.chunks(self.block_size).map(Block::build));
        self.install(vec![(dst.into(), Some(rep))])?;
        Ok(res.points.len() as u64)
    }

    pub fn delete_range(&mut self, series: &str, start: i64, end: i64) -> Result<DeleteResult> {
        self.ensure_writable()?;
        let orig = self.get_series(series)?;
        if start > end {
            return Ok(DeleteResult::default());
        }
        let (rep, res) = del_series(orig, start, end, self.block_size)?;
        if res.points_deleted > 0 {
            self.install(vec![(series.into(), Some(rep))])?;
        }
        Ok(res)
    }

    pub fn delete_series(&mut self, series: &str) -> Result<u64> {
        let n = self.get_series(series)?.point_count();
        self.install(vec![(series.into(), None)])?;
        Ok(n)
    }

    pub fn retain_since(&mut self, cutoff: i64) -> Result<DeleteResult> {
        self.ensure_writable()?;
        if cutoff == i64::MIN {
            return Ok(DeleteResult::default());
        }
        let (mut changes, mut tot) = (Vec::new(), DeleteResult::default());
        for (name, s) in &self.series {
            if s.oldest().is_none_or(|o| o >= cutoff) {
                continue;
            }
            let (rep, r) = del_series(s, i64::MIN, cutoff - 1, self.block_size)?;
            if r.points_deleted > 0 {
                tot.points_deleted += r.points_deleted;
                tot.blocks_dropped += r.blocks_dropped;
                tot.blocks_rewritten += r.blocks_rewritten;
                changes.push((name.clone(), Some(rep)));
            }
        }
        if !changes.is_empty() {
            self.install(changes)?;
        }
        Ok(tot)
    }

    pub fn retain_window(&mut self, now: i64, window_ms: i64) -> Result<DeleteResult> {
        if window_ms <= 0 {
            return Err(Error::InvalidInput("window must be positive".into()));
        }
        self.retain_since(now.saturating_sub(window_ms))
    }

    fn install(&mut self, changes: Vec<(String, Option<Series>)>) -> Result<()> {
        self.ensure_writable()?;
        if self.wal.is_some() {
            self.checkpoint()?;
        }
        let mut origs = Vec::with_capacity(changes.len());
        for (name, rep) in changes {
            let old = match rep {
                Some(new) => self.series.insert(name.clone(), new),
                None => self.series.remove(&name),
            };
            origs.push((name, old));
        }
        let res = self.check_blocks().and_then(|()| {
            if let Some(p) = self.path.clone().filter(|_| self.wal.is_some()) {
                self.save(&p)
            } else {
                Ok(())
            }
        });
        if res.is_err() {
            for (name, old) in origs {
                if let Some(s) = old {
                    self.series.insert(name, s);
                } else {
                    self.series.remove(&name);
                }
            }
        }
        res
    }

    pub fn summaries(&self) -> Vec<SeriesSummary> {
        self.series
            .values()
            .map(|s| {
                let (mut pts, mut pb, mut sb) = (s.pending.len() as u64, 0, s.pending.len() * 16);
                let mut by_c: BTreeMap<Codec, (usize, usize)> = BTreeMap::new();
                for b in &s.blocks {
                    pts += u64::from(b.count);
                    pb += b.payload.len();
                    sb += b.stored_bytes();
                    let e = by_c.entry(b.codec).or_default();
                    (e.0, e.1) = (e.0 + 1, e.1 + b.stored_bytes());
                }
                let codecs = by_c
                    .into_iter()
                    .map(|(c, (blocks, bytes))| CodecStat {
                        codec: c.name(),
                        blocks,
                        bytes,
                    })
                    .collect();
                SeriesSummary {
                    name: s.name.clone(),
                    points: pts,
                    blocks: s.blocks.len(),
                    payload_bytes: pb,
                    stored_bytes: sb,
                    raw_bytes: pts * 16,
                    codecs,
                }
            })
            .collect()
    }

    pub fn save(&mut self, path: &Path) -> Result<()> {
        self.ensure_writable()?;
        let dest = resolve_dest(path)?;
        let path = dest.as_path();
        if self.wal.is_some() && self.path.as_deref() != Some(path) {
            return Err(Error::InvalidInput(
                "cannot save WAL-bound db elsewhere".into(),
            ));
        }
        if self.wal.is_none() && wal::wal_path(path).symlink_metadata().is_ok() {
            return Err(Error::InvalidInput(
                "destination has a WAL; open_rw and checkpoint".into(),
            ));
        }
        reject_symlink(path)?;
        self.flush_all()?;
        let fname = path
            .file_name()
            .ok_or_else(|| Error::InvalidInput("invalid path".into()))?;
        let (tmp, mut f) = loop {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = path.with_file_name(format!(
                ".{}.{}.{seq}.tmp",
                fname.to_string_lossy(),
                std::process::id()
            ));
            match wal::create_private(&tmp) {
                Ok(f) => break (tmp, f),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        };
        let res = (|| -> Result<()> {
            let mut w = BufWriter::with_capacity(64 * 1024, &mut f);
            write_db(self, &mut w)?;
            w.flush()?;
            drop(w);
            if f.metadata()?.len() > MAX_DB_BYTES {
                return Err(Error::Limit("snapshot exceeds byte limit".into()));
            }
            f.sync_all()?;
            fs::rename(&tmp, path)?;
            wal::sync_parent_dir(path)
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        res?;
        if let Some(wal) = self.wal.as_mut() {
            let snap = open_snapshot(path)?;
            wal.truncate()?;
            self.series = snap.series;
        }
        self.path = Some(path.to_path_buf());
        self.format_version = FORMAT_VERSION;
        Ok(())
    }

    pub fn checkpoint(&mut self) -> Result<()> {
        let p = self
            .path
            .clone()
            .ok_or_else(|| Error::InvalidInput("unbound database".into()))?;
        self.save(&p)
    }

    pub fn open(path: &Path) -> Result<Db> {
        reject_symlink(path)?;
        let wp = wal::wal_path(path);
        for _ in 0..16 {
            let (s0, w0) = (meta_id(path)?, meta_id(&wp)?);
            let res = match (&s0, &w0) {
                (None, None) => {
                    Err(std::io::Error::new(std::io::ErrorKind::NotFound, "not found").into())
                }
                (None, Some(_)) => {
                    let mut db = Db::new();
                    if let Some(bs) = wal::replay(&wp, None, &mut |sz, s, p| {
                        db.block_size = sz;
                        db.replay_rec(s, p)
                    })? {
                        db.block_size = bs;
                    }
                    Ok(db)
                }
                (Some(_), w) => {
                    let mut db = open_snapshot(path)?;
                    if w.is_some() {
                        wal::replay(&wp, Some(db.block_size), &mut |_, s, p| db.replay_rec(s, p))?;
                    }
                    Ok(db)
                }
            };
            let (s1, w1) = (meta_id(path)?, meta_id(&wp)?);
            let wal_ok = match (w0, w1) {
                (None, None) => true,
                (Some((d0, i0, l0)), Some((d1, i1, l1))) => d0 == d1 && i0 == i1 && l1 >= l0,
                _ => false,
            };
            if s0 == s1 && wal_ok {
                return res;
            }
        }
        Err(Error::Locked("database changed during open".into()))
    }

    pub fn open_rw(path: &Path) -> Result<Db> {
        Self::open_rw_with_block_size(path, DEFAULT_BLOCK_POINTS)
    }

    pub fn open_rw_with_block_size(path: &Path, block_size: usize) -> Result<Db> {
        let dest = resolve_dest(path)?;
        let path = dest.as_path();
        reject_symlink(path)?;
        let (mut wal, wlen) = Wal::lock_writer(&wal::wal_path(path))?;
        let has_snap = match path.symlink_metadata() {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        let mut db = if has_snap {
            wal::sync_parent_dir(path)?;
            let mut db = open_snapshot(path)?;
            wal.recover(wlen, Some(db.block_size), &mut |_, s, p| {
                db.replay_rec(s, p)
            })?;
            db
        } else {
            let mut db = Db::with_block_size(block_size);
            let exp = (wlen < wal::WAL_HEADER_BYTES).then_some(db.block_size);
            let sz = wal.recover(wlen, exp, &mut |sz, s, p| {
                db.block_size = sz;
                db.replay_rec(s, p)
            })?;
            db.block_size = sz;
            db
        };
        db.wal = Some(wal);
        db.path = Some(path.to_path_buf());
        Ok(db)
    }

    pub fn load_or_new(path: &Path) -> Result<Db> {
        Self::open_rw(path)
    }

    fn replay_rec(&mut self, series: &str, pts: &[Point]) -> Result<()> {
        if pts.windows(2).any(|p| p[0].ts >= p[1].ts) {
            return Err(Error::Format(
                "WAL timestamps not strictly increasing".into(),
            ));
        }
        let ex = self.series.get(series);
        let start = ex
            .and_then(|s| s.last_ts)
            .map_or(0, |l| pts.partition_point(|p| p.ts <= l));
        if start < pts.len() {
            check_series(series, ex.is_none(), self.series.len())?;
            self.apply_points(series, &pts[start..])?;
        }
        Ok(())
    }
}

fn del_series(orig: &Series, start: i64, end: i64, bs: usize) -> Result<(Series, DeleteResult)> {
    let (mut rep, mut res) = (Series::new(&orig.name), DeleteResult::default());
    for b in &orig.blocks {
        if b.t_max < start || b.t_min > end {
            rep.blocks.push(b.clone());
        } else if b.t_min >= start && b.t_max <= end {
            res.points_deleted += u64::from(b.count);
            res.blocks_dropped += 1;
        } else {
            let pts = b.decode().map_err(Error::Format)?;
            let kept: Vec<_> = pts
                .iter()
                .copied()
                .filter(|p| p.ts < start || p.ts > end)
                .collect();
            res.points_deleted += (pts.len() - kept.len()) as u64;
            res.blocks_rewritten += 1;
            rep.blocks.extend(kept.chunks(bs).map(Block::build));
        }
    }
    rep.pending = orig
        .pending
        .iter()
        .copied()
        .filter(|p| p.ts < start || p.ts > end)
        .collect();
    res.points_deleted += (orig.pending.len() - rep.pending.len()) as u64;
    rep.last_ts = rep
        .pending
        .last()
        .map(|p| p.ts)
        .or_else(|| rep.blocks.last().map(|b| b.t_max));
    Ok((rep, res))
}

fn push_limited<T>(out: &mut Vec<T>, p: T) -> Result<()> {
    if out.len() >= MAX_QUERY_POINTS {
        return Err(Error::Limit("query point limit exceeded".into()));
    }
    out.push(p);
    Ok(())
}

fn check_series(name: &str, is_new: bool, cur: usize) -> Result<()> {
    if name.len() > MAX_SERIES_NAME {
        return Err(Error::InvalidInput("series name too long".into()));
    }
    if is_new && cur >= MAX_SERIES {
        return Err(Error::Limit("series count limit reached".into()));
    }
    Ok(())
}

fn meta_id(path: &Path) -> Result<Option<(u64, u64, u64)>> {
    match path.symlink_metadata() {
        Ok(m) => {
            #[cfg(unix)]
            let (dev, ino) = (
                std::os::unix::fs::MetadataExt::dev(&m),
                std::os::unix::fs::MetadataExt::ino(&m),
            );
            #[cfg(not(unix))]
            let (dev, ino) = (0, 0);
            Ok(Some((dev, ino, m.len())))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn reject_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(Error::InvalidInput("symlink rejected".into())),
        #[cfg(unix)]
        Ok(m) if std::os::unix::fs::MetadataExt::nlink(&m) > 1 => {
            Err(Error::InvalidInput("hard-link rejected".into()))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn resolve_dest(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| Error::InvalidInput("no filename".into()))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(fs::canonicalize(parent)?.join(name))
}

fn write_db(db: &Db, out: &mut impl Write) -> Result<()> {
    if db.series.len() > MAX_SERIES {
        return Err(Error::Limit("series limit exceeded".into()));
    }
    db.check_blocks()?;
    out.write_all(&FORMAT_MAGIC)?;
    out.write_all(&FORMAT_VERSION.to_le_bytes())?;
    out.write_all(&0u16.to_le_bytes())?;
    out.write_all(&(db.block_size as u32).to_le_bytes())?;
    out.write_all(&(db.series.len() as u32).to_le_bytes())?;
    for s in db.series.values() {
        check_series(&s.name, false, 0)?;
        out.write_all(&(s.name.len() as u32).to_le_bytes())?;
        out.write_all(s.name.as_bytes())?;
        out.write_all(&(s.blocks.len() as u32).to_le_bytes())?;
        for b in &s.blocks {
            b.validate_meta().map_err(Error::Format)?;
            b.payload
                .with_bytes(|pl| -> Result<()> {
                    let pcrc = crc32(pl);
                    fmt_chk(b.payload_crc.is_none_or(|c| c == pcrc), "payload changed")?;
                    let mut h = [0u8; 50];
                    h[0] = b.codec as u8;
                    h[1] = u8::from(b.sum.is_some()) | (u8::from(b.has_nan) << 1);
                    h[2..6].copy_from_slice(&b.count.to_le_bytes());
                    h[6..14].copy_from_slice(&b.t_min.to_le_bytes());
                    h[14..22].copy_from_slice(&b.t_max.to_le_bytes());
                    h[22..30].copy_from_slice(&b.v_min.to_le_bytes());
                    h[30..38].copy_from_slice(&b.v_max.to_le_bytes());
                    h[38..46].copy_from_slice(&b.sum.unwrap_or(f64::NAN).to_le_bytes());
                    h[46..50].copy_from_slice(&(pl.len() as u32).to_le_bytes());
                    out.write_all(&h)?;
                    out.write_all(&crc32(&h).to_le_bytes())?;
                    out.write_all(pl)?;
                    out.write_all(&pcrc.to_le_bytes())?;
                    Ok(())
                })
                .map_err(Error::Format)??;
        }
    }
    Ok(())
}

fn fmt_chk(ok: bool, msg: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::Format(msg.into()))
    }
}

fn read_buf(r: &mut impl Read, pos: &mut u64, len: u64, buf: &mut [u8]) -> Result<()> {
    fmt_chk(
        buf.len() as u64 <= len.saturating_sub(*pos),
        "truncated snapshot",
    )?;
    r.read_exact(buf)
        .map_err(|e| Error::Format(e.to_string()))?;
    *pos += buf.len() as u64;
    Ok(())
}

fn read_vec(r: &mut impl Read, pos: &mut u64, len: u64, n: usize) -> Result<Vec<u8>> {
    fmt_chk(n as u64 <= len.saturating_sub(*pos), "truncated snapshot")?;
    let mut v = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|_| Error::Limit("alloc failed".into()))?;
    v.resize(n, 0);
    read_buf(r, pos, len, &mut v)?;
    Ok(v)
}

fn read_u32(r: &mut impl Read, pos: &mut u64, len: u64) -> Result<u32> {
    let mut b = [0u8; 4];
    read_buf(r, pos, len, &mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn open_snapshot(path: &Path) -> Result<Db> {
    let mut f = File::open(path)?;
    let (meta, mut magic) = (f.metadata()?, [0u8; 8]);
    let len = meta.len();
    fmt_chk(
        meta.is_file() && len <= MAX_DB_BYTES,
        "invalid snapshot file",
    )?;
    f.read_exact(&mut magic)
        .map_err(|_| Error::Format("truncated header".into()))?;
    let ver = match magic {
        m if m == FORMAT_MAGIC => FORMAT_VERSION,
        m if m == MAGIC_V2 => VERSION_V2,
        m if m == MAGIC_V1 => VERSION_V1,
        _ => return Err(Error::Format("bad magic".into())),
    };
    fmt_chk(
        ver == FORMAT_VERSION || len <= MAX_LEGACY_BYTES,
        "legacy snapshot too large",
    )?;
    let backing = (ver == FORMAT_VERSION).then(|| Arc::new(f.try_clone().expect("clone")));
    let (mut r, mut pos) = (BufReader::with_capacity(64 * 1024, f), 8u64);
    if ver >= VERSION_V2 {
        let mut vf = [0u8; 4];
        read_buf(&mut r, &mut pos, len, &mut vf)?;
        fmt_chk(
            u16::from_le_bytes([vf[0], vf[1]]) == ver && [vf[2], vf[3]] == [0, 0],
            "bad version/flags",
        )?;
    }
    let (bs, scount) = (
        read_u32(&mut r, &mut pos, len)? as usize,
        read_u32(&mut r, &mut pos, len)? as usize,
    );
    fmt_chk(
        (1..=MAX_BLOCK_SIZE).contains(&bs) && scount <= MAX_SERIES,
        "invalid block size or series count",
    )?;
    fmt_chk(
        scount as u64 <= (len - pos) / 8,
        "series count exceeds file",
    )?;
    let (mut db, mut total) = (Db::with_block_size(bs), 0usize);
    for _ in 0..scount {
        let nlen = read_u32(&mut r, &mut pos, len)? as usize;
        fmt_chk(nlen <= MAX_SERIES_NAME, "series name too long")?;
        let name = String::from_utf8(read_vec(&mut r, &mut pos, len, nlen)?)
            .map_err(|_| Error::Format("bad utf-8".into()))?;
        let bcount = read_u32(&mut r, &mut pos, len)? as usize;
        total = total
            .checked_add(bcount)
            .ok_or_else(|| Error::Limit("block overflow".into()))?;
        if total > MAX_TOTAL_BLOCKS {
            return Err(Error::Limit("snapshot block budget exceeded".into()));
        }
        fmt_chk(
            bcount as u64 <= (len - pos) / BLOCK_HEADER_BYTES as u64,
            "block count exceeds file",
        )?;
        let mut blocks = Vec::new();
        blocks
            .try_reserve_exact(bcount)
            .map_err(|_| Error::Limit("alloc failed".into()))?;
        let mut prev_t: Option<i64> = None;
        for _ in 0..bcount {
            let b = read_snap_block(&mut r, &mut pos, len, ver, backing.as_ref())?;
            fmt_chk(prev_t.is_none_or(|p| b.t_min > p), "overlapping blocks")?;
            prev_t = Some(b.t_max);
            blocks.push(b);
        }
        let last_ts = blocks.last().map(|b| b.t_max);
        let s = Series {
            name: name.clone(),
            blocks,
            pending: Vec::new(),
            last_ts,
        };
        fmt_chk(db.series.insert(name, s).is_none(), "duplicate series")?;
    }
    fmt_chk(pos == len, "trailing bytes")?;
    db.format_version = ver;
    Ok(db)
}

fn read_snap_block(
    r: &mut impl Read,
    pos: &mut u64,
    len: u64,
    ver: u16,
    backing: Option<&Arc<File>>,
) -> Result<Block> {
    let mut h = [0u8; 50];
    read_buf(r, pos, len, &mut h)?;
    fmt_chk(
        ver != FORMAT_VERSION || crc32(&h) == read_u32(r, pos, len)?,
        "header checksum mismatch",
    )?;
    let codec = Codec::from_u8(h[0]).ok_or_else(|| Error::Format("unknown codec".into()))?;
    fmt_chk(h[1] & !3 == 0, "unknown block flags")?;
    let plen = u32::from_le_bytes(h[46..50].try_into().unwrap()) as usize;
    fmt_chk(plen <= MAX_PAYLOAD_BYTES, "payload length exceeds limit")?;
    let offset = *pos;
    let bytes = read_vec(r, pos, len, plen)?;
    let crc = read_u32(r, pos, len)?;
    let payload = match backing {
        Some(file) => Payload::File {
            file: file.clone(),
            offset,
            len: plen as u32,
        },
        None => Payload::Memory(bytes.clone()),
    };
    let mut block = Block {
        codec,
        count: u32::from_le_bytes(h[2..6].try_into().unwrap()),
        t_min: i64::from_le_bytes(h[6..14].try_into().unwrap()),
        t_max: i64::from_le_bytes(h[14..22].try_into().unwrap()),
        v_min: f64::from_le_bytes(h[22..30].try_into().unwrap()),
        v_max: f64::from_le_bytes(h[30..38].try_into().unwrap()),
        has_nan: h[1] & 2 != 0,
        sum: (h[1] & 1 != 0).then(|| f64::from_le_bytes(h[38..46].try_into().unwrap())),
        payload,
        payload_crc: (ver == FORMAT_VERSION).then_some(crc),
    };
    if ver == VERSION_V1 {
        fmt_chk(crc32(&bytes) == crc, "v1 checksum mismatch")?;
        block.refresh_v1_metadata().map_err(Error::Format)?;
    } else {
        if ver == VERSION_V2 {
            let mut cov = Vec::with_capacity(50 + bytes.len());
            cov.extend_from_slice(&h);
            cov.extend_from_slice(&bytes);
            fmt_chk(crc32(&cov) == crc, "v2 checksum mismatch")?;
        }
        block
            .validate_meta()
            .and_then(|()| block.validate_snapshot_payload(&bytes))
            .map_err(Error::Format)?;
    }
    Ok(block)
}
