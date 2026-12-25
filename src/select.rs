//! Parser and execution for the read-only SELECT grammar.

use std::fmt;

use crate::block::Block;
use crate::db::ScanRange;
use crate::{Agg, Db, Error, Point, Predicate, QueryStats, Result};

const MAX_SELECT_BYTES: usize = 64 * 1024;
const MAX_SELECT_COMPARISONS: usize = 64;
const MAX_WHERE_DEPTH: usize = 32;

/// A numeric value supplied for a positional `?` in a SELECT statement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SelectParam {
    /// Exact signed integer for timestamps, bucket widths, and limits.
    /// Value comparisons convert it to `f64`.
    Integer(i64),
    /// Floating-point value for `value` comparisons. It must be finite.
    Real(f64),
}

/// Projected rows and storage work performed by a SELECT statement.
#[derive(Debug)]
pub struct SelectResult {
    pub rows: SelectRows,
    pub stats: QueryStats,
}

/// Each variant preserves the projection's column order and types.
#[derive(Debug)]
pub enum SelectRows {
    Timestamp(Vec<i64>),
    Value(Vec<f64>),
    TimestampValue(Vec<Point>),
    ValueTimestamp(Vec<(f64, i64)>),
    Aggregate {
        function: Agg,
        /// `None` means LIMIT 0. A NULL result is represented by `Some(SelectValue::Null)`.
        value: Option<SelectValue>,
    },
    /// A bucket start timestamp and aggregate value for each group, in timestamp order.
    Buckets {
        function: Agg,
        rows: Vec<(i64, SelectValue)>,
    },
}

/// The value in an aggregate result, including a bucket aggregate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SelectValue {
    Count(u64),
    Number(f64),
    Null,
}

impl SelectValue {
    fn from_aggregate(function: Agg, value: Option<f64>) -> Self {
        if function == Agg::Count {
            // The database's block budget keeps total points below f64's
            // exact integer limit.
            Self::Count(value.unwrap_or(0.0) as u64)
        } else {
            value.map_or(Self::Null, Self::Number)
        }
    }
}

impl fmt::Display for SelectValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Count(v) => v.fmt(f),
            Self::Number(v) => v.fmt(f),
            Self::Null => f.write_str("null"),
        }
    }
}

impl Db {
    /// Executes a read-only SELECT over one series.
    ///
    /// Project `*`, `timestamp`, `value`, both columns, or a single aggregate
    /// (`COUNT(*)` or `SUM`, `MIN`, `MAX`, `AVG` of `value`). After
    /// `FROM series`, add optional `WHERE` comparisons joined with `AND` or `OR`.
    /// `AND` binds before `OR`. Parentheses override that precedence. Compare
    /// timestamps with signed i64 Unix milliseconds or single-quoted UTC
    /// literals like `'2023-11-14T22:13:20.001Z'`. UTC literals use Gregorian dates
    /// in years 0001 through 9999 and allow either zero or three fractional digits.
    ///
    /// Use `GROUP BY time_bucket(width_ms)` for aggregates or
    /// `ORDER BY timestamp [ASC|DESC]` for point rows. A final `LIMIT n` caps
    /// emitted rows. Grouped rows carry each nonempty bucket's start timestamp
    /// in ascending order. Point rows also default to ascending order.
    /// Output timestamps are signed i64 milliseconds.
    ///
    /// # Errors
    ///
    /// Returns an error on unsupported syntax, unknown series, corrupt data, or
    /// a result that exceeds the query row budget. Statements can be up to
    /// 64 KiB long and contain up to 64 comparisons and 32 levels of nested
    /// WHERE parentheses.
    pub fn select(&self, sql: &str) -> Result<SelectResult> {
        self.select_with_params(sql, &[])
    }

    /// Executes a read-only SELECT with positional numeric parameters.
    ///
    /// See [`SelectStatement::parse`] for parameter positions, types, and limits.
    pub fn select_with_params(&self, sql: &str, params: &[SelectParam]) -> Result<SelectResult> {
        SelectStatement::parse(sql, params)?.execute(self)
    }
}

#[derive(Debug)]
enum Projection {
    Timestamp,
    Value,
    TimestampValue,
    ValueTimestamp,
    Aggregate(Agg),
}

/// A parsed SELECT with all positional parameters bound, ready to execute.
#[derive(Debug)]
pub struct SelectStatement {
    projection: Projection,
    series: String,
    start: i64,
    end: i64,
    predicates: Vec<Predicate>,
    excluded: Vec<i64>,
    residual: Vec<WhereExpr>,
    descending: bool,
    bucket_width: Option<i64>,
    limit: Option<usize>,
}

impl SelectStatement {
    /// Up to 64 comparisons, one bucket width, and one row limit can be bound.
    pub const MAX_PARAMS: usize = MAX_SELECT_COMPARISONS + 2;

    /// Parses a read-only SELECT and binds `?` placeholders from left to right.
    ///
    /// The right-hand operand of a timestamp comparison, the bucket width,
    /// and `LIMIT` require [`SelectParam::Integer`] when bound. Bucket widths
    /// must be positive. Limits must be nonnegative and fit in `usize`.
    /// Value comparisons accept either parameter type and compare as `f64`.
    /// Integers outside the range −2^53 through 2^53 may round during conversion.
    /// Each statement keeps its bound values. Parse again to change a parameter.
    ///
    /// # Errors
    ///
    /// Returns an error for unsupported SQL or missing, extra, or invalid
    /// parameters. Statements can be up to 64 KiB and contain up to 64
    /// comparisons and 32 levels of nested WHERE parentheses.
    pub fn parse(sql: &str, params: &[SelectParam]) -> Result<Self> {
        if sql.len() > MAX_SELECT_BYTES {
            return Err(Error::Limit("SELECT statement exceeds 64 KiB".into()));
        }
        if params.len() > Self::MAX_PARAMS {
            return Err(Error::Limit(format!(
                "SELECT exceeds {} parameters",
                Self::MAX_PARAMS
            )));
        }
        Parser::new(sql, params).parse()
    }

    /// The series name with any identifier quoting resolved.
    pub fn series(&self) -> &str {
        &self.series
    }

    /// The optional maximum number of emitted rows.
    pub fn limit(&self) -> Option<usize> {
        self.limit
    }

    /// Whether the statement projects a single ungrouped aggregate.
    pub fn is_scalar(&self) -> bool {
        matches!(self.projection, Projection::Aggregate(_)) && self.bucket_width.is_none()
    }

    /// Executes the statement against the given database.
    pub fn execute(&self, db: &Db) -> Result<SelectResult> {
        let range = ScanRange {
            start: self.start,
            end: self.end,
            predicates: &self.predicates,
            excluded: &self.excluded,
            descending: self.descending,
            residual: &self.residual,
        };
        let series = self.series();
        let limit = self.limit();
        let (rows, stats) = match self.projection {
            Projection::Timestamp => {
                let (rows, stats) = db.query_projected(series, range, limit, |p| p.ts)?;
                (SelectRows::Timestamp(rows), stats)
            }
            Projection::Value => {
                let (rows, stats) = db.query_projected(series, range, limit, |p| p.value)?;
                (SelectRows::Value(rows), stats)
            }
            Projection::TimestampValue => {
                let (rows, stats) = db.query_projected(series, range, limit, |p| p)?;
                (SelectRows::TimestampValue(rows), stats)
            }
            Projection::ValueTimestamp => {
                let (rows, stats) =
                    db.query_projected(series, range, limit, |p| (p.value, p.ts))?;
                (SelectRows::ValueTimestamp(rows), stats)
            }
            Projection::Aggregate(function) => {
                if let Some(width) = self.bucket_width {
                    let (rows, stats) = db.aggregate_buckets(
                        series,
                        range,
                        width,
                        function,
                        limit.unwrap_or(usize::MAX),
                        |ts, value| Some((ts, SelectValue::from_aggregate(function, value))),
                    )?;
                    (SelectRows::Buckets { function, rows }, stats)
                } else {
                    let result = db.aggregate_scan(series, range, function, limit == Some(0))?;
                    let value = (limit != Some(0))
                        .then(|| SelectValue::from_aggregate(function, result.value));
                    (SelectRows::Aggregate { function, value }, result.stats)
                }
            }
        };
        Ok(SelectResult { rows, stats })
    }

    fn filter(&mut self, expr: WhereExpr) {
        match expr {
            WhereExpr::Time(bounds) => self.intersect_time(bounds),
            WhereExpr::ExcludeTime(ts) => self.excluded.push(ts),
            WhereExpr::Value(predicate) => self.predicates.push(predicate),
            WhereExpr::And(children) => {
                for child in children {
                    self.filter(child);
                }
            }
            WhereExpr::Or(_) => {
                // A timestamp excluded by one branch can still match another.
                // Keep those exclusions in the residual, outside the global list.
                self.intersect_time(expr.time_bounds());
                self.residual.push(expr);
            }
        }
    }

    fn intersect_time(&mut self, bounds: TimeBounds) {
        self.start = self.start.max(bounds.start);
        self.end = self.end.min(bounds.end);
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TimeBounds {
    start: i64,
    end: i64,
}

impl TimeBounds {
    const ALL: Self = Self::new(i64::MIN, i64::MAX);
    const EMPTY: Self = Self::new(1, 0);

    const fn new(start: i64, end: i64) -> Self {
        Self { start, end }
    }

    fn intersect(self, other: Self) -> Self {
        Self::new(self.start.max(other.start), self.end.min(other.end))
    }

    fn hull(self, other: Self) -> Self {
        if self.start > self.end {
            other
        } else if other.start > other.end {
            self
        } else {
            Self::new(self.start.min(other.start), self.end.max(other.end))
        }
    }
}

#[derive(Debug)]
pub(crate) enum WhereExpr {
    Time(TimeBounds),
    ExcludeTime(i64),
    Value(Predicate),
    And(Vec<Self>),
    Or(Vec<Self>),
}

// Ordered from strongest rejection to strongest acceptance. AND uses min
// and OR uses max, considering only what each branch proves for the block.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BlockMatch {
    NoneByTime,
    NoneByValue,
    Partial,
    All,
}

impl WhereExpr {
    // An OR can leave gaps inside this hull. The residual keeps those gaps
    // and any value comparisons conditional on their original branch.
    fn time_bounds(&self) -> TimeBounds {
        match self {
            Self::Time(bounds) => *bounds,
            Self::ExcludeTime(_) | Self::Value(_) => TimeBounds::ALL,
            Self::And(children) => children.iter().fold(TimeBounds::ALL, |bounds, expr| {
                bounds.intersect(expr.time_bounds())
            }),
            Self::Or(children) => children.iter().fold(TimeBounds::EMPTY, |bounds, expr| {
                bounds.hull(expr.time_bounds())
            }),
        }
    }

    pub(crate) fn matches(&self, point: Point) -> bool {
        match self {
            Self::Time(bounds) => bounds.start <= point.ts && point.ts <= bounds.end,
            Self::ExcludeTime(ts) => point.ts != *ts,
            Self::Value(pred) => pred.matches(point.value),
            Self::And(children) => children.iter().all(|expr| expr.matches(point)),
            Self::Or(children) => children.iter().any(|expr| expr.matches(point)),
        }
    }

    pub(crate) fn block_and(expressions: &[Self], block: &Block) -> BlockMatch {
        let mut result = BlockMatch::All;
        for expr in expressions {
            result = result.min(expr.block_match(block));
            if result == BlockMatch::NoneByTime {
                break;
            }
        }
        result
    }

    fn block_match(&self, b: &Block) -> BlockMatch {
        use BlockMatch::*;

        match self {
            Self::Time(bounds) => {
                if bounds.start > bounds.end || b.t_max < bounds.start || b.t_min > bounds.end {
                    NoneByTime
                } else if bounds.start <= b.t_min && b.t_max <= bounds.end {
                    All
                } else {
                    Partial
                }
            }
            Self::ExcludeTime(ts) => {
                if b.t_min == *ts && b.t_max == *ts {
                    NoneByTime
                } else if *ts < b.t_min || *ts > b.t_max {
                    All
                } else {
                    Partial
                }
            }
            Self::Value(pred) => {
                if !pred.may_match(b) {
                    NoneByValue
                } else if b.has_nan {
                    Partial
                } else {
                    let all = match *pred {
                        Predicate::Gt(_) | Predicate::Ge(_) => pred.matches(b.v_min),
                        Predicate::Lt(_) | Predicate::Le(_) => pred.matches(b.v_max),
                        Predicate::Eq(_) => pred.matches(b.v_min) && pred.matches(b.v_max),
                        Predicate::Ne(value) => value < b.v_min || value > b.v_max,
                    };
                    if all {
                        All
                    } else {
                        Partial
                    }
                }
            }
            Self::And(children) => Self::block_and(children, b),
            Self::Or(children) => {
                let mut result = NoneByTime;
                for expr in children {
                    result = result.max(expr.block_match(b));
                    if result == All {
                        break;
                    }
                }
                result
            }
        }
    }
}

enum Comparison {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
}

impl Comparison {
    fn timestamp_predicate(self, ts: i64) -> WhereExpr {
        let bounds = match self {
            Self::Eq => TimeBounds::new(ts, ts),
            Self::Ne => return WhereExpr::ExcludeTime(ts),
            Self::Gt => ts
                .checked_add(1)
                .map_or(TimeBounds::EMPTY, |start| TimeBounds::new(start, i64::MAX)),
            Self::Ge => TimeBounds::new(ts, i64::MAX),
            Self::Lt => ts
                .checked_sub(1)
                .map_or(TimeBounds::EMPTY, |end| TimeBounds::new(i64::MIN, end)),
            Self::Le => TimeBounds::new(i64::MIN, ts),
        };
        WhereExpr::Time(bounds)
    }

    fn value_predicate(self, value: f64) -> Predicate {
        match self {
            Self::Eq => Predicate::Eq(value),
            Self::Ne => Predicate::Ne(value),
            Self::Gt => Predicate::Gt(value),
            Self::Ge => Predicate::Ge(value),
            Self::Lt => Predicate::Lt(value),
            Self::Le => Predicate::Le(value),
        }
    }
}

enum Numeric<'a> {
    Literal(&'a str),
    Bound(SelectParam),
}

impl Numeric<'_> {
    fn integer(self) -> Option<i64> {
        match self {
            Self::Literal(literal) => literal.parse().ok(),
            Self::Bound(SelectParam::Integer(value)) => Some(value),
            Self::Bound(SelectParam::Real(_)) => None,
        }
    }

    fn finite_value(self) -> Option<f64> {
        let value = match self {
            Self::Literal(literal) => literal.parse::<f64>().ok()?,
            Self::Bound(SelectParam::Integer(value)) => value as f64,
            Self::Bound(SelectParam::Real(value)) => value,
        };
        value.is_finite().then_some(value)
    }

    fn limit(self) -> Option<usize> {
        match self {
            Self::Literal(literal) if literal.bytes().all(|b| b.is_ascii_digit()) => {
                literal.parse().ok()
            }
            Self::Bound(SelectParam::Integer(value)) => usize::try_from(value).ok(),
            _ => None,
        }
    }
}

struct Parser<'a> {
    len: usize,
    rest: &'a str,
    params: &'a [SelectParam],
    next_param: usize,
    comparisons: usize,
}

impl<'a> Parser<'a> {
    fn new(sql: &'a str, params: &'a [SelectParam]) -> Self {
        Self {
            len: sql.len(),
            rest: sql,
            params,
            next_param: 0,
            comparisons: 0,
        }
    }

    fn parse(mut self) -> Result<SelectStatement> {
        self.keyword("SELECT")?;
        let projection = self.projection()?;
        self.keyword("FROM")?;
        let series = self.series_name()?;
        let mut query = SelectStatement {
            projection,
            series,
            start: i64::MIN,
            end: i64::MAX,
            predicates: Vec::new(),
            excluded: Vec::new(),
            residual: Vec::new(),
            descending: false,
            bucket_width: None,
            limit: None,
        };
        if self.take_keyword("WHERE") {
            query.filter(self.where_or(0)?);
            query.excluded.sort_unstable();
            query.excluded.dedup();
        }
        if self.take_keyword("GROUP") {
            if !matches!(query.projection, Projection::Aggregate(_)) {
                return Err(self.error("GROUP BY time_bucket requires an aggregate projection"));
            }
            self.keyword("BY")?;
            self.keyword("time_bucket")?;
            self.symbol("(")?;
            let width = self
                .numeric()?
                .integer()
                .filter(|&n| n > 0)
                .ok_or_else(|| self.error("expected a positive 64-bit integer bucket width"))?;
            self.symbol(")")?;
            query.bucket_width = Some(width);
        }
        if self.take_keyword("ORDER") {
            if matches!(query.projection, Projection::Aggregate(_)) {
                return Err(self.error("ORDER BY requires a point projection"));
            }
            self.keyword("BY")?;
            self.keyword("timestamp")?;
            if !self.take_keyword("ASC") {
                query.descending = self.take_keyword("DESC");
            }
        }
        if self.take_keyword("LIMIT") {
            query.limit = Some(
                self.numeric()?
                    .limit()
                    .ok_or_else(|| self.error("expected a nonnegative integer limit"))?,
            );
        }
        self.take(";");
        if !self.rest.trim_start().is_empty() {
            return Err(self.error("unexpected input after SELECT"));
        }
        if self.next_param != self.params.len() {
            return Err(self.error(&format!(
                "expected {} parameters, received {}",
                self.next_param,
                self.params.len()
            )));
        }
        Ok(query)
    }

    fn where_or(&mut self, depth: usize) -> Result<WhereExpr> {
        let first = self.where_and(depth)?;
        if !self.take_keyword("OR") {
            return Ok(first);
        }
        let mut operands = vec![first, self.where_and(depth)?];
        while self.take_keyword("OR") {
            operands.push(self.where_and(depth)?);
        }
        Ok(WhereExpr::Or(operands))
    }

    fn where_and(&mut self, depth: usize) -> Result<WhereExpr> {
        let first = self.where_atom(depth)?;
        if !self.take_keyword("AND") {
            return Ok(first);
        }
        let mut operands = vec![first, self.where_atom(depth)?];
        while self.take_keyword("AND") {
            operands.push(self.where_atom(depth)?);
        }
        Ok(WhereExpr::And(operands))
    }

    fn where_atom(&mut self, depth: usize) -> Result<WhereExpr> {
        if !self.take("(") {
            return self.where_comparison();
        }
        if depth == MAX_WHERE_DEPTH {
            return Err(Error::Limit(
                "SELECT WHERE exceeds 32 levels of nesting".into(),
            ));
        }
        let expr = self.where_or(depth + 1)?;
        self.symbol(")")?;
        Ok(expr)
    }

    fn where_comparison(&mut self) -> Result<WhereExpr> {
        if self.comparisons == MAX_SELECT_COMPARISONS {
            return Err(Error::Limit("SELECT WHERE exceeds 64 comparisons".into()));
        }
        self.comparisons += 1;
        let column = self.word();
        if column.eq_ignore_ascii_case("timestamp") {
            let op = self.comparison()?;
            let ts = self.timestamp()?;
            Ok(op.timestamp_predicate(ts))
        } else if column.eq_ignore_ascii_case("value") {
            let op = self.comparison()?;
            let value = self
                .numeric()?
                .finite_value()
                .ok_or_else(|| self.error("expected a finite numeric value"))?;
            Ok(WhereExpr::Value(op.value_predicate(value)))
        } else {
            Err(self.error("expected timestamp or value in WHERE"))
        }
    }

    fn projection(&mut self) -> Result<Projection> {
        if self.take("*") {
            return Ok(Projection::TimestampValue);
        }
        match self.word().to_ascii_lowercase().as_str() {
            "timestamp" if self.take(",") => {
                self.keyword("value")?;
                Ok(Projection::TimestampValue)
            }
            "value" if self.take(",") => {
                self.keyword("timestamp")?;
                Ok(Projection::ValueTimestamp)
            }
            "timestamp" => Ok(Projection::Timestamp),
            "value" => Ok(Projection::Value),
            name @ ("count" | "sum" | "min" | "max" | "avg") => {
                let agg = Agg::parse(name).expect("supported SELECT aggregate");
                self.symbol("(")?;
                if agg == Agg::Count {
                    self.symbol("*")?;
                } else {
                    self.keyword("value")?;
                }
                self.symbol(")")?;
                Ok(Projection::Aggregate(agg))
            }
            _ => Err(self.error("expected *, timestamp, value, or an aggregate")),
        }
    }

    fn series_name(&mut self) -> Result<String> {
        if !self.take("\"") {
            let name = self.word();
            if name
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            {
                return Ok(name.to_owned());
            }
            return Err(self.error("expected a series name"));
        }
        let mut name = String::new();
        while let Some((piece, rest)) = self.rest.split_once('"') {
            name.push_str(piece);
            if let Some(escaped) = rest.strip_prefix('"') {
                name.push('"');
                self.rest = escaped;
            } else {
                self.rest = rest;
                return Ok(name);
            }
        }
        Err(self.error("unterminated double-quoted series name"))
    }

    fn comparison(&mut self) -> Result<Comparison> {
        for (symbol, comparison) in [
            (">=", Comparison::Ge),
            ("<=", Comparison::Le),
            ("!=", Comparison::Ne),
            ("<>", Comparison::Ne),
            ("=", Comparison::Eq),
            (">", Comparison::Gt),
            ("<", Comparison::Lt),
        ] {
            if self.take(symbol) {
                return Ok(comparison);
            }
        }
        Err(self.error("expected a comparison operator"))
    }

    fn timestamp(&mut self) -> Result<i64> {
        if let Some(quoted) = self.rest.trim_start().strip_prefix('\'') {
            let (literal, tail) = quoted
                .split_once('\'')
                .ok_or_else(|| self.error("unterminated UTC timestamp literal"))?;
            let ts = parse_utc_millis(literal).ok_or_else(|| {
                self.error("expected a valid UTC timestamp YYYY-MM-DDTHH:MM:SS[.mmm]Z")
            })?;
            self.rest = tail;
            return Ok(ts);
        }
        self.numeric()?.integer().ok_or_else(|| {
            self.error("expected a signed 64-bit integer or single-quoted UTC timestamp")
        })
    }

    fn word(&mut self) -> &'a str {
        self.take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
    }

    fn numeric(&mut self) -> Result<Numeric<'a>> {
        let numeric = if self.take("?") {
            let index = self.next_param;
            let value = self
                .params
                .get(index)
                .ok_or_else(|| self.error(&format!("missing parameter {}", index + 1)))?;
            self.next_param += 1;
            Numeric::Bound(*value)
        } else {
            Numeric::Literal(
                self.take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')),
            )
        };
        if self
            .rest
            .chars()
            .next()
            .is_some_and(|c| !c.is_whitespace() && !matches!(c, ')' | ';'))
        {
            return Err(self.error("expected a delimiter after a number or parameter"));
        }
        Ok(numeric)
    }

    fn take_while(&mut self, keep: impl Fn(u8) -> bool) -> &'a str {
        let rest = self.rest.trim_start();
        let len = rest.bytes().take_while(|b| keep(*b)).count();
        let (taken, tail) = rest.split_at(len);
        self.rest = tail;
        taken
    }

    fn take(&mut self, symbol: &str) -> bool {
        self.rest = self.rest.trim_start();
        if let Some(rest) = self.rest.strip_prefix(symbol) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn take_keyword(&mut self, keyword: &str) -> bool {
        let rest = self.rest;
        if self.word().eq_ignore_ascii_case(keyword) {
            true
        } else {
            self.rest = rest;
            false
        }
    }

    fn keyword(&mut self, keyword: &str) -> Result<()> {
        if self.take_keyword(keyword) {
            Ok(())
        } else {
            Err(self.error(&format!("expected {keyword}")))
        }
    }

    fn symbol(&mut self, symbol: &str) -> Result<()> {
        if self.take(symbol) {
            Ok(())
        } else {
            Err(self.error(&format!("expected {symbol}")))
        }
    }

    fn error(&self, expected: &str) -> Error {
        let offset = self.len - self.rest.trim_start().len();
        Error::InvalidInput(format!("SELECT at byte {offset}: {expected}"))
    }
}

fn parse_utc_millis(literal: &str) -> Option<i64> {
    let (date, millis) = match literal.as_bytes() {
        [date @ .., b'Z'] if date.len() == 19 => (date, 0),
        [date @ .., b'.', a, b, c, b'Z'] if date.len() == 19 => (date, decimal(&[*a, *b, *c])?),
        _ => return None,
    };
    if date[4] != b'-'
        || date[7] != b'-'
        || date[10] != b'T'
        || date[13] != b':'
        || date[16] != b':'
    {
        return None;
    }
    let year = decimal(&date[..4])?;
    let month = decimal(&date[5..7])?;
    let day = decimal(&date[8..10])?;
    let hour = decimal(&date[11..13])?;
    let minute = decimal(&date[14..16])?;
    let second = decimal(&date[17..19])?;
    if year == 0 || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    const MONTH_STARTS: [i64; 13] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334, 365];
    let leap_year = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_start = MONTH_STARTS[(month - 1) as usize];
    let month_days =
        MONTH_STARTS[month as usize] - month_start + i64::from(leap_year && month == 2);
    if !(1..=month_days).contains(&day) {
        return None;
    }
    let days = days_before_year(year) - days_before_year(1970)
        + month_start
        + i64::from(leap_year && month > 2)
        + day
        - 1;
    Some(days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1_000 + millis)
}

fn decimal(bytes: &[u8]) -> Option<i64> {
    bytes.iter().try_fold(0, |value, &digit| {
        digit
            .is_ascii_digit()
            .then(|| value * 10 + i64::from(digit - b'0'))
    })
}

fn days_before_year(year: i64) -> i64 {
    let completed = year - 1;
    365 * completed + completed / 4 - completed / 100 + completed / 400
}
