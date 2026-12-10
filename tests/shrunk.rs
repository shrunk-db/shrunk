use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use shrunk::bits::{BitReader, BitWriter};
use shrunk::gen::{generate, Pattern};
use shrunk::{
    Agg, Block, Codec, Db, Error, Point, Predicate, Query, SelectRows, SelectValue, FORMAT_MAGIC,
    FORMAT_VERSION,
};

// A child can inherit a WAL lock between fork and exec while another test reopens the database.
static WAL_REOPEN: RwLock<()> = RwLock::new(());

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("shrunk-t-{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn p(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn bits_and_all_codecs_roundtrip_and_reject_corruption() {
    let mut w = BitWriter::new();
    w.write_bit(true);
    w.write_bits(0b1011, 4);
    w.write_signed(-3, 5);
    w.write_bits(u64::MAX, 64);
    let b = w.finish();
    let mut r = BitReader::new(&b);
    assert!(r.read_bit());
    assert_eq!(
        (r.read_bits(4), r.read_signed(5), r.read_bits(64)),
        (0b1011, -3, u64::MAX)
    );
    assert!(!r.overrun());

    let edge = vec![
        Point::new(i64::MIN, f64::NAN),
        Point::new(-1000, -0.0),
        Point::new(-10, 0.0),
        Point::new(0, f64::INFINITY),
        Point::new(10, f64::NEG_INFINITY),
        Point::new(1000, f64::MAX),
        Point::new(i64::MAX, f64::MIN_POSITIVE),
    ];
    let pats = [
        Pattern::Cpu,
        Pattern::Counter,
        Pattern::Constant,
        Pattern::Noise,
        Pattern::Saw,
        Pattern::Oscillating,
    ];
    let mut datasets = vec![edge];
    datasets.extend(pats.map(|p| generate(p, 1024, 1_700_000_000_000, 1000)));
    for pts in &datasets {
        for c in Codec::ALL {
            if let Some(enc) = c.encode(pts) {
                assert_eq!(c.decode(&enc, pts.len()).unwrap(), *pts, "{}", c.name());
            }
        }
        assert_eq!(Block::build(pts).decode().unwrap(), *pts);
    }
    assert_eq!(
        Block::build(&generate(Pattern::Constant, 256, 0, 1000)).codec,
        Codec::Rle
    );

    let mut bad_rle = vec![2, 0, 2, 1];
    bad_rle.extend_from_slice(&42.0f64.to_bits().to_le_bytes());
    bad_rle.extend_from_slice(&[
        2, 2, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1,
    ]);
    bad_rle.extend_from_slice(&42.0f64.to_bits().to_le_bytes());
    assert!(Codec::Rle.decode(&bad_rle, 2).is_err());
    let mut g = Codec::Gorilla.encode(&[Point::new(1, 1.0)]).unwrap();
    g.push(0);
    assert!(Codec::Gorilla.decode(&g, 1).is_err());
}

#[test]
fn query_aggregates_predicates_and_fast_blocks() {
    let mut db = Db::with_block_size(64);
    let pts = generate(Pattern::Cpu, 2000, 1_000_000, 1000);
    db.write_many("cpu", &pts).unwrap();
    assert!(matches!(
        db.write_many(
            "cpu",
            &[Point::new(9_000_000, 1.0), Point::new(9_000_000, 2.0)]
        ),
        Err(Error::Duplicate { .. })
    ));
    assert!(matches!(
        db.write("cpu", 1_000_000, 1.0),
        Err(Error::OutOfOrder { .. })
    ));
    assert_eq!(db.point_count(), 2000);

    let q = Query::new("cpu", 1_200_000, 1_500_000)
        .filter(Predicate::Gt(60.0))
        .limit(25);
    let res = db.query(&q).unwrap();
    let exp: Vec<_> = pts
        .iter()
        .copied()
        .filter(|p| (1_200_000..=1_500_000).contains(&p.ts) && p.value > 60.0)
        .take(25)
        .collect();
    assert_eq!(res.points, exp);
    assert!(res.stats.blocks_skipped_time > 0);

    for agg in [Agg::Count, Agg::Sum, Agg::Min, Agg::Max, Agg::Avg] {
        let a = db.aggregate("cpu", i64::MIN, i64::MAX, agg, None).unwrap();
        assert_eq!((a.stats.fast_blocks, a.stats.blocks_decoded), (31, 0));
        let want = match agg {
            Agg::Count => pts.len() as f64,
            Agg::Sum => pts.iter().map(|p| p.value).sum(),
            Agg::Min => pts.iter().map(|p| p.value).fold(f64::INFINITY, f64::min),
            Agg::Max => pts
                .iter()
                .map(|p| p.value)
                .fold(f64::NEG_INFINITY, f64::max),
            Agg::Avg => pts.iter().map(|p| p.value).sum::<f64>() / pts.len() as f64,
        };
        assert!((a.value.unwrap() - want).abs() < 1e-9);
    }

    let filt = db
        .aggregate(
            "cpu",
            i64::MIN,
            i64::MAX,
            Agg::Sum,
            Some(Predicate::Ge(50.0)),
        )
        .unwrap();
    let naive: f64 = pts
        .iter()
        .filter(|p| p.value >= 50.0)
        .map(|p| p.value)
        .sum();
    assert!((filt.value.unwrap() - naive).abs() < 1e-9);
}

#[test]
fn select_projections_filters_and_order_match_naive_rows() {
    let mut db = Db::with_block_size(8);
    let points: Vec<_> = (-20_i64..=20)
        .map(|ts| {
            let value = match ts.rem_euclid(7) {
                0 => f64::NAN,
                1 => f64::NEG_INFINITY,
                2 => f64::INFINITY,
                3 => -0.0,
                _ => (ts % 5) as f64,
            };
            Point::new(ts, value)
        })
        .collect();
    db.write_many("plant \"É\"", &points).unwrap();
    let matching: Vec<_> = points
        .iter()
        .copied()
        .filter(|p| (-10..=16).contains(&p.ts) && p.ts != 4 && p.value > -3.0 && p.value <= 4.0)
        .collect();
    let prefix = r#"FROM "plant ""É""" WHERE timestamp > -11 AND TIMESTAMP <= +16
        AND timestamp <> 4 AND value > -3e0 AND VALUE <= 4."#;
    for limit in [0, 1, 5, matching.len(), matching.len() + 1] {
        for descending in [false, true] {
            let order = if descending { "DESC" } else { "ASC" };
            let select = db
                .select(&format!(
                    "SeLeCt VaLuE, timestamp {prefix} ORDER BY Timestamp {order} LIMIT {limit};"
                ))
                .unwrap();
            let SelectRows::ValueTimestamp(rows) = select.rows else {
                panic!("expected value then timestamp columns");
            };
            let mut expected = matching.clone();
            if descending {
                expected.reverse();
            }
            expected.truncate(limit);
            let actual: Vec<_> = rows.into_iter().map(|(v, ts)| Point::new(ts, v)).collect();
            assert_eq!(actual, expected);
        }
    }

    let name = r#""plant ""É""""#;
    let select = db.select(&format!("SELECT value FROM {name}")).unwrap();
    let SelectRows::Value(values) = select.rows else {
        panic!("expected only values");
    };
    assert_eq!(
        values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        points.iter().map(|p| p.value.to_bits()).collect::<Vec<_>>()
    );
    let select = db
        .select(&format!("SELECT timestamp FROM {name} WHERE value != 0"))
        .unwrap();
    let SelectRows::Timestamp(timestamps) = select.rows else {
        panic!("expected only timestamps");
    };
    let expected: Vec<_> = points
        .iter()
        .filter(|p| p.value != 0.0)
        .map(|p| p.ts)
        .collect();
    assert_eq!(timestamps, expected);
}

#[test]
fn select_reuses_block_skips_and_metadata() {
    let mut db = Db::with_block_size(8);
    let points: Vec<_> = (0..65).map(|ts| Point::new(ts, (ts / 8) as f64)).collect();
    db.write_many("p.a", &points).unwrap();
    let latest = db
        .select("SELECT * FROM p.a ORDER BY timestamp DESC LIMIT 1")
        .unwrap();
    assert!(matches!(latest.rows, SelectRows::TimestampValue(p) if p == points[64..]));
    assert_eq!(latest.stats.blocks_decoded, 0);
    assert_eq!(latest.stats.blocks_skipped_limit, 8);

    let select = db
        .select(
            "SELECT * FROM p.a WHERE timestamp >= 8 AND timestamp <= 55 AND value < 4
             ORDER BY timestamp DESC LIMIT 2",
        )
        .unwrap();
    assert!(matches!(
        select.rows,
        SelectRows::TimestampValue(p) if p == vec![points[31],points[30]]
    ));
    assert_eq!(select.stats.blocks_skipped_time, 1);
    assert_eq!(select.stats.blocks_skipped_value, 3);
    assert_eq!(select.stats.blocks_skipped_limit, 3);
    assert_eq!(select.stats.blocks_decoded, 1);

    let select = db
        .select(
            "SELECT SUM(value) FROM p.a WHERE timestamp >= 8 AND timestamp <= 55 AND timestamp <> 23",
        )
        .unwrap();
    assert!(matches!(
        select.rows,
        SelectRows::Aggregate {
            function: Agg::Sum,
            value: Some(SelectValue::Number(166.0))
        }
    ));
    assert_eq!(select.stats.blocks_skipped_time, 2);
    assert_eq!(select.stats.fast_blocks, 5);
    assert_eq!(select.stats.blocks_decoded, 1);

    let select = db.select("SELECT COUNT(*) FROM p.a LIMIT 0").unwrap();
    assert!(matches!(
        select.rows,
        SelectRows::Aggregate {
            function: Agg::Count,
            value: None
        }
    ));
    assert_eq!(select.stats.blocks_skipped_limit, 8);
    assert_eq!(select.stats.blocks_visited, 0);
}

#[test]
fn select_timestamp_bounds_aggregate_semantics_and_syntax_errors() {
    let mut db = Db::with_block_size(2);
    let points = [
        Point::new(i64::MIN, f64::NAN),
        Point::new(-2, f64::NAN),
        Point::new(9_007_199_254_740_992, -0.0),
        Point::new(9_007_199_254_740_993, 0.0),
        Point::new(i64::MAX, f64::INFINITY),
    ];
    db.write_many("edge", &points).unwrap();
    db.write("empty", 0, 0.0).unwrap();
    db.delete_range("empty", 0, 0).unwrap();
    let select = db
        .select("SELECT * FROM edge WHERE timestamp = 9007199254740993")
        .unwrap();
    assert!(matches!(select.rows, SelectRows::TimestampValue(p) if p == points[3..4]));
    for (sql, value) in [
        ("COUNT(*) FROM edge", SelectValue::Count(5)),
        ("COUNT(*) FROM empty", SelectValue::Count(0)),
        (
            "COUNT(*) FROM edge WHERE timestamp < -9223372036854775808",
            SelectValue::Count(0),
        ),
        (
            "COUNT(*) FROM edge WHERE timestamp > 9223372036854775807",
            SelectValue::Count(0),
        ),
        (
            "COUNT(*) FROM edge WHERE timestamp <= -9223372036854775808",
            SelectValue::Count(1),
        ),
        (
            "COUNT(*) FROM edge WHERE timestamp >= 9223372036854775807",
            SelectValue::Count(1),
        ),
        (
            "COUNT(*) FROM edge WHERE timestamp >= -1 AND timestamp <= -2",
            SelectValue::Count(0),
        ),
        ("COUNT(*) FROM edge WHERE value <> 0", SelectValue::Count(3)),
        (
            "COUNT(*) FROM edge WHERE value = -0.0",
            SelectValue::Count(2),
        ),
        ("SUM(value) FROM empty", SelectValue::Null),
        (
            "SUM(value) FROM edge WHERE timestamp < 0",
            SelectValue::Number(0.0),
        ),
        (
            "MIN(value) FROM edge WHERE timestamp < 0",
            SelectValue::Null,
        ),
        ("MAX(value) FROM edge", SelectValue::Number(f64::INFINITY)),
        (
            "AVG(value) FROM edge WHERE timestamp <= 0",
            SelectValue::Null,
        ),
    ] {
        let select = db.select(&format!("SELECT {sql}")).unwrap();
        assert!(
            matches!(select.rows, SelectRows::Aggregate { value: Some(v), .. } if v == value),
            "{sql}: {:?}",
            select.rows,
        );
    }

    for sql in [
        "",
        "SELECT",
        "SELECT ts FROM edge",
        "SELECT timestamp, timestamp FROM edge",
        "SELECT COUNT(value) FROM edge",
        "SELECT AVG(*) FROM edge",
        "SELECT SUM(value), MAX(value) FROM edge",
        "SELECT * edge",
        "SELECT * FROM 'edge'",
        "SELECT * FROM \"unterminated",
        "SELECT * FROM edge WHERE timestamp < -9223372036854775809",
        "SELECT * FROM edge WHERE timestamp = 2.0",
        "SELECT * FROM edge WHERE value = NaN",
        "SELECT * FROM edge WHERE value = NULL",
        "SELECT * FROM edge WHERE value = 1e999",
        "SELECT * FROM edge WHERE value = 1 AND",
        "SELECT * FROM edge WHERE timestamp => 0",
        "SELECT * FROM edge WHERE value = 0 OR timestamp = 0",
        "SELECT * FROM edge ORDER BY value ASC",
        "SELECT COUNT(*) FROM edge ORDER BY timestamp",
        "SELECT * FROM edge LIMIT -1",
        "SELECT * FROM edge LIMIT 184467440737095516160",
        "SELECT * FROM edge LIMIT 1 ORDER BY timestamp",
        "SELECT * FROM edge; SELECT * FROM edge",
        "SELECT * FROM edge -- comment",
    ] {
        assert!(
            matches!(db.select(sql), Err(Error::InvalidInput(_))),
            "{sql}"
        );
    }
    assert!(matches!(
        db.select("SELECT * FROM Edge LIMIT 0"),
        Err(Error::UnknownSeries(s)) if s == "Edge"
    ));
}

#[test]
fn select_utc_timestamps_match_epoch_milliseconds() {
    let cases = [
        ("0001-01-01T00:00:00Z", -62_135_596_800_000),
        ("1582-10-10T00:00:00Z", -12_219_724_800_000),
        ("1600-02-29T00:00:00Z", -11_670_998_400_000),
        ("1900-03-01T00:00:00Z", -2_203_891_200_000),
        ("1969-12-31T23:59:59.999Z", -1),
        ("1970-01-01T00:00:00Z", 0),
        ("1970-01-01T00:00:00.001Z", 1),
        ("2000-02-29T12:34:56.789Z", 951_827_696_789),
        ("2023-11-14T22:13:20Z", 1_700_000_000_000),
        ("9999-12-31T23:59:59.999Z", 253_402_300_799_999),
    ];
    let mut db = Db::with_block_size(2);
    let points: Vec<_> = cases.iter().map(|&(_, ts)| Point::new(ts, 0.0)).collect();
    db.write_many("edge", &points).unwrap();
    for (literal, ts) in cases {
        let sql = format!("SELECT timestamp FROM edge WHERE timestamp = '{literal}'");
        let result = db.select(&sql).unwrap();
        assert!(
            matches!(&result.rows, SelectRows::Timestamp(rows) if rows == &[ts]),
            "{sql}: {:?}",
            result.rows
        );
    }

    let result = db
        .select(
            "SELECT timestamp FROM edge WHERE timestamp >= '1969-12-31T23:59:59.999Z'
             AND timestamp <= 1 AND timestamp <> '1970-01-01T00:00:00Z' ORDER BY timestamp DESC",
        )
        .unwrap();
    assert!(matches!(result.rows, SelectRows::Timestamp(rows) if rows == [1, -1]));
}

#[test]
fn select_rejects_malformed_utc_timestamps() {
    let mut db = Db::new();
    db.write("edge", 0, 1.0).unwrap();
    for literal in [
        "''",
        "'0'",
        "1970-01-01T00:00:00Z",
        "\"1970-01-01T00:00:00Z\"",
        "'1970-01-01T00:00:00Z",
        "'1970-01-01T00:00:00Z''",
        "' 1970-01-01T00:00:00Z'",
        "'1970-01-01T00:00:00Z '",
        "'1970-01-01'",
        "'1970-01-01T00:00:00'",
        "'1970-01-01 00:00:00Z'",
        "'1970-01-01t00:00:00Z'",
        "'1970-01-01T00:00:00z'",
        "'1970-01-01T00:00:00+00:00'",
        "'1970-01-01T00:00:00-01:00'",
        "'1970-01-01T00:00:00.Z'",
        "'1970-01-01T00:00:00.1Z'",
        "'1970-01-01T00:00:00.12Z'",
        "'1970-01-01T00:00:00.1234Z'",
        "'1970-01-01T00:00:00.1éZ'",
        "'1970-01-01Té:00:00Z'",
        "'0000-01-01T00:00:00Z'",
        "'10000-01-01T00:00:00Z'",
        "'1970-1-01T00:00:00Z'",
        "'1970-00-01T00:00:00Z'",
        "'1970-13-01T00:00:00Z'",
        "'1970-01-00T00:00:00Z'",
        "'1970-01-32T00:00:00Z'",
        "'1970-04-31T00:00:00Z'",
        "'1900-02-29T00:00:00Z'",
        "'2000-02-30T00:00:00Z'",
        "'2023-02-29T00:00:00Z'",
        "'1970-01-01T24:00:00Z'",
        "'1970-01-01T00:60:00Z'",
        "'2016-12-31T23:59:60Z'",
    ] {
        let sql = format!("SELECT * FROM edge WHERE timestamp = {literal}");
        assert!(
            matches!(db.select(&sql), Err(Error::InvalidInput(_))),
            "{sql}"
        );
    }
    assert!(matches!(
        db.select("SELECT * FROM edge WHERE value = '1970-01-01T00:00:00Z'"),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn select_pages_in_timestamp_order_through_integer_endpoints() {
    let times = [i64::MIN, -3, -2, -1, 0, 1, 2, i64::MAX];
    let points: Vec<_> = times.iter().map(|&ts| Point::new(ts, 1.0)).collect();
    let mut db = Db::with_block_size(3);
    db.write_many("edge", &points).unwrap();
    let mut reversed = times;
    reversed.reverse();
    for (order, op, expected) in [("ASC", ">", times), ("DESC", "<", reversed)] {
        let mut sql = format!("SELECT timestamp FROM edge ORDER BY timestamp {order} LIMIT 2");
        for page in expected.as_chunks::<2>().0 {
            let result = db.select(&sql).unwrap();
            let SelectRows::Timestamp(rows) = result.rows else {
                panic!("expected timestamp rows from {sql}");
            };
            assert_eq!(rows.as_slice(), page, "{sql}");
            let cursor = rows.last().unwrap();
            sql = format!(
                "SELECT timestamp FROM edge WHERE timestamp {op} {cursor} ORDER BY timestamp {order} LIMIT 2"
            );
        }
        let result = db.select(&sql).unwrap();
        assert!(
            matches!(result.rows, SelectRows::Timestamp(rows) if rows.is_empty()),
            "{sql}"
        );
        assert_eq!(result.stats.blocks_visited, 0);
    }
}

#[test]
fn select_continuation_reads_current_series() {
    let points: Vec<_> = (0..6).map(|ts| Point::new(ts, 1.0)).collect();
    let mut db = Db::with_block_size(2);
    db.write_many("cpu", &points).unwrap();

    let first = db
        .select("SELECT timestamp FROM cpu ORDER BY timestamp ASC LIMIT 2")
        .unwrap();
    assert!(matches!(first.rows, SelectRows::Timestamp(rows) if rows == [0, 1]));
    let first = db
        .select("SELECT timestamp FROM cpu ORDER BY timestamp DESC LIMIT 2")
        .unwrap();
    assert!(matches!(first.rows, SelectRows::Timestamp(rows) if rows == [5, 4]));

    db.delete_range("cpu", 2, 3).unwrap();
    db.write("cpu", 6, 1.0).unwrap();
    let next = db
        .select("SELECT timestamp FROM cpu WHERE timestamp > 1 ORDER BY timestamp ASC LIMIT 3")
        .unwrap();
    assert!(matches!(next.rows, SelectRows::Timestamp(rows) if rows == [4, 5, 6]));
    let next = db
        .select("SELECT timestamp FROM cpu WHERE timestamp < 4 ORDER BY timestamp DESC LIMIT 3")
        .unwrap();
    assert!(matches!(next.rows, SelectRows::Timestamp(rows) if rows == [1, 0]));
}

#[test]
fn select_limits_statement_bytes_and_comparisons() {
    let mut db = Db::new();
    db.write("s", 0, 1.0).unwrap();
    let mut statement = String::from("SELECT * FROM s");
    statement.push_str(&" ".repeat(64 * 1024 - statement.len()));
    assert!(db.select(&statement).is_ok());
    statement.push(' ');
    assert!(matches!(db.select(&statement), Err(Error::Limit(_))));

    let comparisons = ["timestamp >= 0", "value > -1"].repeat(32).join(" AND ");
    let mut statement = format!("SELECT * FROM s WHERE {comparisons}");
    assert!(db.select(&statement).is_ok());
    statement.push_str(" AND timestamp <= 9");
    assert!(matches!(db.select(&statement), Err(Error::Limit(_))));
}

#[test]
#[ignore = "release query microbenchmark"]
fn select_query_benchmark() {
    use std::hint::black_box;
    use std::time::Instant;

    fn measure<T>(label: &str, iterations: usize, mut run: impl FnMut() -> T) {
        let mut samples = [0.0; 7];
        black_box(run());
        for sample in &mut samples {
            let start = Instant::now();
            for _ in 0..iterations {
                black_box(run());
            }
            *sample = start.elapsed().as_secs_f64() * 1e6 / iterations as f64;
        }
        samples.sort_by(f64::total_cmp);
        println!("{label}: {:.3} µs", samples[3]);
    }

    let mut db = Db::new();
    let points = generate(Pattern::Cpu, 131_072, 0, 1);
    db.write_many("cpu", &points).unwrap();
    let forward = Query::new("cpu", 100_000, 105_000)
        .filter(Predicate::Gt(55.0))
        .limit(25);
    let forward_sql = "SELECT * FROM cpu WHERE timestamp >= 100000 AND timestamp <= 105000
        AND value > 55 LIMIT 25";
    let average_sql = "SELECT AVG(value) FROM cpu";
    let latest_sql = "SELECT * FROM cpu ORDER BY timestamp DESC LIMIT 10";
    let cursor_sql = "SELECT * FROM cpu WHERE timestamp < 65536 ORDER BY timestamp DESC LIMIT 10";
    let utc_cursor_sql = "SELECT * FROM cpu WHERE timestamp < '1970-01-01T00:01:05.536Z'
        ORDER BY timestamp DESC LIMIT 10";
    let all = Query::new("cpu", 0, 131_071);
    let legacy_latest = || {
        db.query(black_box(&all))
            .unwrap()
            .points
            .into_iter()
            .rev()
            .take(10)
            .collect::<Vec<_>>()
    };

    let result = db.select(forward_sql).unwrap();
    assert!(matches!(
        result.rows,
        SelectRows::TimestampValue(rows) if rows == db.query(&forward).unwrap().points
    ));
    let latest = db.select(latest_sql).unwrap();
    assert!(matches!(latest.rows, SelectRows::TimestampValue(rows) if rows == legacy_latest()));
    assert_eq!(
        (
            latest.stats.blocks_decoded,
            latest.stats.blocks_skipped_limit
        ),
        (1, 127)
    );
    let average = db.select(average_sql).unwrap();
    assert_eq!(
        (average.stats.fast_blocks, average.stats.blocks_decoded),
        (128, 0)
    );
    let expected_page: Vec<_> = points[65_526..65_536].iter().rev().copied().collect();
    for sql in [cursor_sql, utc_cursor_sql] {
        let page = db.select(sql).unwrap();
        assert!(matches!(page.rows, SelectRows::TimestampValue(rows) if rows == expected_page));
        assert_eq!(
            (
                page.stats.blocks_skipped_time,
                page.stats.blocks_decoded,
                page.stats.blocks_skipped_limit,
            ),
            (64, 1, 63)
        );
    }
    println!("Latest 10 decoded 1 block and skipped 127 by limit");
    println!("Full SELECT AVG used 128 metadata blocks");
    println!("Cursor page skipped 64 by time, decoded 1, and skipped 63 by limit");

    measure("query forward filter + limit 25", 700, || {
        db.query(black_box(&forward)).unwrap()
    });
    measure("SELECT forward filter + limit 25", 700, || {
        db.select(black_box(forward_sql)).unwrap()
    });
    measure("aggregate full average", 1500, || {
        db.aggregate(black_box("cpu"), 0, 131_071, Agg::Avg, None)
            .unwrap()
    });
    measure("SELECT full average", 1500, || {
        db.select(black_box(average_sql)).unwrap()
    });
    measure("query full scan then take latest 10", 30, legacy_latest);
    measure("SELECT latest 10", 700, || {
        db.select(black_box(latest_sql)).unwrap()
    });
    measure("SELECT cursor page, integer", 700, || {
        db.select(black_box(cursor_sql)).unwrap()
    });
    measure("SELECT cursor page, UTC literal", 700, || {
        db.select(black_box(utc_cursor_sql)).unwrap()
    });
}

#[test]
fn select_cli_csv_and_explain() {
    let _guard = WAL_REOPEN.read().unwrap();
    let dir = TempDir::new("select");
    let path = dir.p("select.shrunk");
    let mut db = Db::with_block_size(2);
    db.write_many("cpu", &[Point::new(-1, 42.0), Point::new(0, 3.0)])
        .unwrap();
    db.save(&path).unwrap();
    let run = |sql: &str| {
        Command::new(env!("CARGO_BIN_EXE_shrunk"))
            .arg("select")
            .arg(&path)
            .args([sql, "--csv", "--explain"])
            .output()
            .unwrap()
    };
    let out = run("SELECT value, timestamp FROM cpu ORDER BY timestamp DESC");
    assert!(out.status.success());
    assert_eq!(out.stdout, b"value,timestamp\n3,0\n42,-1\n");
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("blocks: 1 total"));
    let out = run("SELECT AVG(value) FROM cpu WHERE timestamp > 0");
    assert!(out.status.success());
    assert_eq!(out.stdout, b"avg(value)\nnull\n");
    let out = run("SELECT COUNT(*) FROM cpu LIMIT 0");
    assert!(out.status.success());
    assert_eq!(out.stdout, b"count(*)\n");
    let out = run("SELECT * FROM cpu; DROP TABLE cpu");
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unexpected input after SELECT"));
}

#[test]
fn snapshots_legacy_v1_v2_and_corruption() {
    let dir = TempDir::new("snap");
    let path = dir.p("db.shrunk");
    let mut db = Db::with_block_size(32);
    let pts = vec![
        Point::new(-10, f64::NAN),
        Point::new(-5, -0.0),
        Point::new(0, 0.0),
        Point::new(5, f64::INFINITY),
        Point::new(10, 42.5),
    ];
    db.write_many("edge", &pts).unwrap();
    db.save(&path).unwrap();
    let good = fs::read(&path).unwrap();
    assert_eq!(&good[..8], &FORMAT_MAGIC);
    let re = Db::open(&path).unwrap();
    assert_eq!(re.format_version(), FORMAT_VERSION);
    assert_eq!(
        re.query(&Query::new("edge", i64::MIN, i64::MAX))
            .unwrap()
            .points,
        pts
    );

    let muts: [fn(&mut Vec<u8>); 5] = [
        |b| b[35] ^= 1,
        |b| {
            let n = b.len();
            b[n - 1] ^= 1;
        },
        |b| b[12..16].copy_from_slice(&0u32.to_le_bytes()),
        |b| {
            b.pop();
        },
        |b| b.push(0),
    ];
    for m in muts {
        let mut bad = good.clone();
        m(&mut bad);
        fs::write(&path, bad).unwrap();
        assert!(Db::open(&path).is_err());
    }

    for (name, ver) in [("v1.shrunk", 1u16), ("v2.shrunk", 2u16)] {
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        let mut leg = Db::open(&src).unwrap();
        assert_eq!(leg.format_version(), ver);
        let up = dir.p(&format!("up-{ver}.shrunk"));
        leg.save(&up).unwrap();
        let v3 = Db::open(&up).unwrap();
        assert_eq!(
            (v3.format_version(), v3.point_count()),
            (FORMAT_VERSION, leg.point_count())
        );
    }
}

#[test]
fn wal_durability_locking_and_corruption() {
    let _guard = WAL_REOPEN.write().unwrap();
    let dir = TempDir::new("wal");
    let (path, wp) = (dir.p("db.shrunk"), dir.p("db.shrunk.wal"));
    let mut db = Db::open_rw_with_block_size(&path, 8).unwrap();
    assert!(matches!(Db::open_rw(&path), Err(Error::Locked(_))));
    db.append("s", &[Point::new(1, 10.0), Point::new(2, 20.0)])
        .unwrap();
    assert!(!path.exists());
    drop(db);

    OpenOptions::new()
        .append(true)
        .open(&wp)
        .unwrap()
        .write_all(&[0x55, 0x66, 0x77])
        .unwrap();
    let mut db = Db::open_rw(&path).unwrap();
    assert!(dir.p("db.shrunk.wal.torn").exists());
    db.append("s", &[Point::new(3, 30.0)]).unwrap();
    db.checkpoint().unwrap();
    assert_eq!(fs::metadata(&wp).unwrap().len(), 0);

    db.append("s", &[Point::new(4, 40.0)]).unwrap();
    db.append("s", &[Point::new(5, 50.0)]).unwrap();
    drop(db);
    assert_eq!(Db::open(&path).unwrap().point_count(), 5);

    let mut bytes = fs::read(&wp).unwrap();
    let rlen = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
    bytes[20 + rlen] ^= 1;
    fs::write(&wp, bytes).unwrap();
    assert!(Db::open(&path).is_err());
}

#[test]
fn lifecycle_and_cli_end_to_end() {
    let _guard = WAL_REOPEN.write().unwrap();
    let dir = TempDir::new("life");
    let path = dir.p("life.shrunk");
    let mut db = Db::open_rw_with_block_size(&path, 4).unwrap();
    let pts: Vec<_> = (-10..=10).map(|t| Point::new(t, t as f64)).collect();
    db.append("raw", &pts).unwrap();
    assert_eq!(db.oldest_timestamp(), Some(-10));
    let ds = db.downsample("raw", -10, 10, 10, Agg::Count).unwrap();
    assert_eq!(
        ds.points,
        vec![
            Point::new(-10, 10.0),
            Point::new(0, 10.0),
            Point::new(10, 1.0)
        ]
    );
    assert!(db
        .rollup_with_limit("raw", "roll", -10..=10, 10, Agg::Count, 2)
        .is_err());
    assert_eq!(
        db.rollup("raw", "roll", -10, 10, 10, Agg::Count).unwrap(),
        3
    );
    assert_eq!(db.delete_range("raw", -5, 4).unwrap().points_deleted, 10);
    assert_eq!(db.retain_window(10, 5).unwrap().points_deleted, 7);
    drop(db);

    let mut re = Db::open_rw(&path).unwrap();
    assert_eq!(re.oldest_timestamp(), Some(5));
    assert_eq!(re.delete_series("raw").unwrap(), 6);
    assert!(matches!(
        re.query(&Query::new("raw", 0, 10)),
        Err(Error::UnknownSeries(_))
    ));

    let (cli_db, csv) = (dir.p("cli.db"), dir.p("in.csv"));
    let run = |cmd: &str, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_shrunk"))
            .arg(cmd)
            .arg(&cli_db)
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(
        "seed",
        &[
            "--series",
            "raw",
            "--pattern",
            "counter",
            "--points",
            "21",
            "--start",
            "-10",
            "--interval",
            "1",
            "--block-size",
            "4"
        ]
    )
    .status
    .success());
    let out = run(
        "query",
        &[
            "--series", "raw", "--agg", "count", "--every", "10", "--csv",
        ],
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "timestamp,value\n-10,10\n0,10\n10,1\n"
    );
    assert!(run(
        "rollup",
        &["--series", "raw", "--target", "c", "--every", "10", "--agg", "count"]
    )
    .status
    .success());
    assert!(
        run("delete", &["--series", "raw", "--from", "-5", "--to", "4"])
            .status
            .success()
    );
    assert!(run("retain", &["--now", "10", "--window", "5"])
        .status
        .success());
    assert_eq!(
        String::from_utf8(run("query", &["--series", "raw", "--agg", "count"]).stdout).unwrap(),
        "6.000000\n"
    );
    assert!(run("delete", &["--series", "raw", "--drop-series"])
        .status
        .success());
    fs::write(
        &csv,
        "# hdr\ntimestamp,value\n1,0.000000125\n2,0.000000125\n",
    )
    .unwrap();
    assert!(run(
        "ingest",
        &["--series", "bad\nname", "--file", csv.to_str().unwrap()]
    )
    .status
    .success());
    assert_eq!(
        String::from_utf8(run("query", &["--series", "bad\nname", "--agg", "avg"]).stdout).unwrap(),
        "0.000000125\n"
    );
    assert!(String::from_utf8(run("stats", &[]).stdout)
        .unwrap()
        .contains(r"bad\nname"));
    assert!(!run("query", &["--series", "c", "--bogus"]).status.success());
}

#[test]
#[ignore = "run explicitly in release mode to measure checkpoint costs"]
fn checkpoint_after_small_append() {
    use std::time::Instant;

    const APPENDED: usize = 128;
    const TRIALS: usize = 5;
    const BLOCK: usize = shrunk::DEFAULT_BLOCK_POINTS;

    fn linux_write_counters() -> Option<(u64, u64)> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let io = fs::read_to_string("/proc/self/io").ok()?;
        let field = |prefix| io.lines().find_map(|line| line.strip_prefix(prefix));
        Some((
            field("wchar:")?.trim().parse().ok()?,
            field("write_bytes:")?.trim().parse().ok()?,
        ))
    }

    println!(
        "existing_points,appended_points,trial,old_snapshot_bytes,wal_bytes,new_snapshot_bytes,app_write_bytes,linux_write_bytes,\
         checkpoint_us,recovery_us,reopen_us,historical_query_us,recent_query_us"
    );
    for existing in [16_384, 131_072, 524_288, 2_097_152] {
        let dir = TempDir::new("checkpoint");
        let baseline = dir.p("baseline.db");
        let points = generate(Pattern::Cpu, existing + APPENDED, 0, 1);
        let (old, appended) = points.split_at(existing);
        let mut seed = Db::new();
        for batch in old.chunks(65_536) {
            seed.write_many("cpu", batch).unwrap();
        }
        seed.save(&baseline).unwrap();
        drop(seed);

        let middle = &old[existing / 2..][..BLOCK];
        let historical = Query::new("cpu", middle[0].ts, middle[BLOCK - 1].ts);
        let recent = Query::new("cpu", appended[0].ts, appended[APPENDED - 1].ts);

        for trial in 1..=TRIALS {
            let path = dir.p("run.db");
            let wal = dir.p("run.db.wal");
            let old_bytes = fs::copy(&baseline, &path).unwrap();
            OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .sync_all()
                .unwrap();
            let mut writer = Db::open_rw(&path).unwrap();
            writer.append("cpu", appended).unwrap();
            let wal_bytes = fs::metadata(&wal).unwrap().len();

            let timer = Instant::now();
            let recovered = Db::open(&path).unwrap();
            let recovery_us = timer.elapsed().as_micros();
            assert_eq!(fs::metadata(&wal).unwrap().len(), wal_bytes);
            assert_eq!(recovered.point_count(), points.len() as u64);
            assert_eq!(recovered.query(&recent).unwrap().points, appended);
            drop(recovered);

            let writes_before = linux_write_counters();
            let timer = Instant::now();
            writer.checkpoint().unwrap();
            let checkpoint_us = timer.elapsed().as_micros();
            let (app_write, linux_write) = match writes_before.zip(linux_write_counters()) {
                Some(((app_before, linux_before), (app_after, linux_after))) => (
                    (app_after - app_before).to_string(),
                    (linux_after - linux_before).to_string(),
                ),
                None => (String::new(), String::new()),
            };
            drop(writer);
            let new_bytes = fs::metadata(&path).unwrap().len();
            assert_eq!(fs::metadata(&wal).unwrap().len(), 0);

            let timer = Instant::now();
            let reopened = Db::open(&path).unwrap();
            let reopen_us = timer.elapsed().as_micros();
            assert_eq!(reopened.point_count(), points.len() as u64);

            let timer = Instant::now();
            let rows = reopened.query(&historical).unwrap().points;
            let historical_us = timer.elapsed().as_micros();
            assert_eq!(rows, middle);

            let timer = Instant::now();
            let rows = reopened.query(&recent).unwrap().points;
            let recent_us = timer.elapsed().as_micros();
            assert_eq!(rows, appended);

            println!(
                "{existing},{APPENDED},{trial},{old_bytes},{wal_bytes},{new_bytes},{app_write},{linux_write},\
                 {checkpoint_us},{recovery_us},{reopen_us},{historical_us},{recent_us}"
            );
            drop(reopened);
            fs::remove_file(&path).unwrap();
            fs::remove_file(&wal).unwrap();
        }
    }
}
