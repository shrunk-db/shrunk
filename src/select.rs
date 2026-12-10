//! Parser and execution for the read-only SELECT grammar.

use crate::db::ScanRange;
use crate::{Agg, Db, Error, Point, Predicate, QueryStats, Result};

const MAX_SELECT_BYTES: usize = 64 * 1024;
const MAX_SELECT_COMPARISONS: usize = 64;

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
}

/// The cell in a single-row aggregate result.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SelectValue {
    Count(u64),
    Number(f64),
    Null,
}

impl Db {
    /// Executes a read-only SELECT over one series.
    ///
    /// Project `*`, `timestamp`, `value`, both columns, or a single aggregate
    /// (`COUNT(*)` or `SUM`, `MIN`, `MAX`, `AVG` of `value`). After
    /// `FROM series`, add optional `WHERE` comparisons joined with `AND`,
    /// `ORDER BY timestamp [ASC|DESC]` for point rows, and `LIMIT n`.
    /// Compare timestamps with signed i64 Unix milliseconds or single-quoted UTC
    /// literals like `'2023-11-14T22:13:20.001Z'`. UTC literals use Gregorian dates
    /// in years 0001 through 9999 and allow either zero or three fractional digits.
    /// Output timestamps are signed i64 milliseconds. Point order defaults to ascending.
    ///
    /// # Errors
    ///
    /// Returns an error on unsupported syntax, unknown series, corrupt data, or
    /// a point result that exceeds the query point budget. Statements can be up
    /// to 64 KiB long and contain up to 64 comparisons.
    pub fn select(&self, sql: &str) -> Result<SelectResult> {
        if sql.len() > MAX_SELECT_BYTES {
            return Err(Error::Limit("SELECT statement exceeds 64 KiB".into()));
        }
        let query = Parser::new(sql).parse()?;
        let range = ScanRange {
            start: query.start,
            end: query.end,
            predicates: &query.predicates,
            excluded: &query.excluded,
            descending: query.descending,
        };
        let series = &query.series;
        let limit = query.limit;
        let (rows, stats) = match query.projection {
            Projection::Timestamp => {
                let (rows, stats) = self.query_projected(series, range, limit, |p| p.ts)?;
                (SelectRows::Timestamp(rows), stats)
            }
            Projection::Value => {
                let (rows, stats) = self.query_projected(series, range, limit, |p| p.value)?;
                (SelectRows::Value(rows), stats)
            }
            Projection::TimestampValue => {
                let (rows, stats) = self.query_projected(series, range, limit, |p| p)?;
                (SelectRows::TimestampValue(rows), stats)
            }
            Projection::ValueTimestamp => {
                let (rows, stats) =
                    self.query_projected(series, range, limit, |p| (p.value, p.ts))?;
                (SelectRows::ValueTimestamp(rows), stats)
            }
            Projection::Aggregate(function) => {
                let result = self.aggregate_scan(series, range, function, limit == Some(0))?;
                let value = if limit == Some(0) {
                    None
                } else if function == Agg::Count {
                    // The database's block budget keeps total points below f64's
                    // exact integer limit.
                    Some(SelectValue::Count(result.value.unwrap_or(0.0) as u64))
                } else {
                    Some(result.value.map_or(SelectValue::Null, SelectValue::Number))
                };
                (SelectRows::Aggregate { function, value }, result.stats)
            }
        };
        Ok(SelectResult { rows, stats })
    }
}

enum Projection {
    Timestamp,
    Value,
    TimestampValue,
    ValueTimestamp,
    Aggregate(Agg),
}

struct Select {
    projection: Projection,
    series: String,
    start: i64,
    end: i64,
    predicates: Vec<Predicate>,
    excluded: Vec<i64>,
    descending: bool,
    limit: Option<usize>,
}

impl Select {
    fn filter_timestamp(&mut self, op: Comparison, ts: i64) {
        match (op, ts) {
            (Comparison::Gt, i64::MAX) | (Comparison::Lt, i64::MIN) => {
                (self.start, self.end) = (1, 0);
            }
            (Comparison::Eq, _) => {
                self.start = self.start.max(ts);
                self.end = self.end.min(ts);
            }
            (Comparison::Ne, _) => self.excluded.push(ts),
            (Comparison::Gt, _) => self.start = self.start.max(ts + 1),
            (Comparison::Ge, _) => self.start = self.start.max(ts),
            (Comparison::Lt, _) => self.end = self.end.min(ts - 1),
            (Comparison::Le, _) => self.end = self.end.min(ts),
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

struct Parser<'a> {
    len: usize,
    rest: &'a str,
}

impl<'a> Parser<'a> {
    fn new(sql: &'a str) -> Self {
        Self {
            len: sql.len(),
            rest: sql,
        }
    }

    fn parse(mut self) -> Result<Select> {
        self.keyword("SELECT")?;
        let projection = self.projection()?;
        self.keyword("FROM")?;
        let series = self.series_name()?;
        let mut query = Select {
            projection,
            series,
            start: i64::MIN,
            end: i64::MAX,
            predicates: Vec::new(),
            excluded: Vec::new(),
            descending: false,
            limit: None,
        };
        if self.take_keyword("WHERE") {
            for comparison in 0..MAX_SELECT_COMPARISONS {
                let column = self.word();
                if column.eq_ignore_ascii_case("timestamp") {
                    let op = self.comparison()?;
                    let ts = self.timestamp()?;
                    query.filter_timestamp(op, ts);
                } else if column.eq_ignore_ascii_case("value") {
                    let op = self.comparison()?;
                    let value = self
                        .number()
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| self.error("expected a finite numeric value"))?;
                    query.predicates.push(op.value_predicate(value));
                } else {
                    return Err(self.error("expected timestamp or value in WHERE"));
                }
                if !self.take_keyword("AND") {
                    break;
                }
                if comparison + 1 == MAX_SELECT_COMPARISONS {
                    return Err(Error::Limit("SELECT WHERE exceeds 64 comparisons".into()));
                }
            }
            query.excluded.sort_unstable();
            query.excluded.dedup();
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
                self.take_while(|b| b.is_ascii_digit())
                    .parse()
                    .map_err(|_| self.error("expected a nonnegative integer limit"))?,
            );
        }
        self.take(";");
        if !self.rest.trim_start().is_empty() {
            return Err(self.error("unexpected input after SELECT"));
        }
        Ok(query)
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
        self.number().parse().map_err(|_| {
            self.error("expected a signed 64-bit integer or single-quoted UTC timestamp")
        })
    }

    fn word(&mut self) -> &'a str {
        self.take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
    }

    fn number(&mut self) -> &'a str {
        self.take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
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
