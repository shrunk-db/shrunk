//! Opt-in comparison of predictor admissions through the normal block encoder.

use std::hint::black_box;
use std::io::{self, BufRead};
use std::time::Instant;

use super::{write_db, Db, Query, Series};
use crate::codec::{predictor_is_promising, predictor_sample_sizes};
use crate::gen::{generate, Pattern};
use crate::{Block, Codec, Point, DEFAULT_BLOCK_POINTS};

const SERIES: &str = "samples";
const START: i64 = 1_700_000_000_000;
const STEP: i64 = 1_000;
const WORKLOADS: [&str; 9] = [
    "decimal",
    "irregular",
    "counter",
    "constant",
    "cpu",
    "saw",
    "oscillating",
    "noise",
    "mixed",
];

#[derive(Clone, Copy)]
enum Policy {
    Current,
    Head(usize),
    Middle,
    Split,
    Retry,
    Margin,
    Always,
    Exhaustive,
}

const POLICIES: [(&str, Policy); 11] = [
    ("current", Policy::Current),
    ("head32", Policy::Head(32)),
    ("head64", Policy::Head(64)),
    ("head256", Policy::Head(256)),
    ("head512", Policy::Head(512)),
    ("middle128", Policy::Middle),
    ("split64", Policy::Split),
    ("retry128", Policy::Retry),
    ("margin2", Policy::Margin),
    ("always", Policy::Always),
    ("exhaustive", Policy::Exhaustive),
];

fn sample_wins(sample: &[Point], margin_percent: usize) -> bool {
    if sample.len() < 8 {
        return false;
    }
    let (predictor, greedy) = predictor_sample_sizes(sample);
    predictor < greedy
        || (margin_percent != 0 && predictor * 100 <= greedy * (100 + margin_percent))
}

impl Policy {
    fn admits(self, points: &[Point]) -> bool {
        let n = points.len();
        match self {
            Self::Current => predictor_is_promising(points),
            Self::Head(size) => sample_wins(&points[..n.min(size)], 0),
            Self::Middle => {
                let size = n.min(128);
                let start = (n - size) / 2;
                sample_wins(&points[start..start + size], 0)
            }
            Self::Split if n >= 128 => {
                sample_wins(&points[..64], 0) || sample_wins(&points[n - 64..], 0)
            }
            Self::Retry if n >= 256 => {
                predictor_is_promising(points) || sample_wins(&points[n - 128..], 0)
            }
            Self::Split | Self::Retry => predictor_is_promising(points),
            Self::Margin => sample_wins(&points[..n.min(128)], 2),
            Self::Always | Self::Exhaustive => true,
        }
    }

    fn build(self, points: &[Point]) -> Block {
        match self {
            Self::Current => Block::build(points),
            Self::Exhaustive => Block::build_with_gate::<false>(points, |_| true),
            _ => Block::build_with_gate::<true>(points, |sample| self.admits(sample)),
        }
    }
}

fn workload(name: &str, count: usize) -> Vec<Point> {
    match name {
        "decimal" | "irregular" => decimal(count, name == "irregular"),
        "mixed" => {
            let mut points = generate(Pattern::Noise, count, START, STEP);
            let transitions = [32, 96, 128, 256, 384, 640, 896, 992];
            for (block, chunk) in points.chunks_mut(DEFAULT_BLOCK_POINTS).enumerate() {
                let change = transitions[block % transitions.len()];
                let ramp_first = (block / transitions.len()) % 2 == 1;
                for (idx, point) in chunk.iter_mut().enumerate() {
                    if (idx < change) == ramp_first {
                        point.value = (2 * (idx + block * DEFAULT_BLOCK_POINTS)) as f64;
                    }
                }
            }
            points
        }
        _ => generate(
            Pattern::parse(name).expect("unknown workload"),
            count,
            START,
            STEP,
        ),
    }
}

fn decimal(count: usize, irregular: bool) -> Vec<Point> {
    let mut ts = START;
    let mut jitter = 0x5EED_1234_ABCD_0001_u64;
    (0..count)
        .map(|i| {
            let phase = (i % 1200) as i64;
            let hundredths = 2050 + phase.min(1200 - phase) + (i % 13) as i64;
            let point = Point::new(ts, hundredths as f64 / 100.0);
            if irregular {
                jitter = jitter
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                ts += 750 + ((jitter >> 32) % 501) as i64;
                if i % 47 == 46 {
                    ts += 30_000;
                }
            } else {
                ts += STEP;
            }
            point
        })
        .collect()
}

fn read_csv(path: &std::path::Path) -> Vec<Point> {
    let reader = io::BufReader::new(std::fs::File::open(path).unwrap());
    let points: Vec<_> = reader
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let line = line.unwrap();
            if idx == 0 && line == "timestamp,value" {
                return None;
            }
            let (ts, value) = line.split_once(',').expect("expected timestamp,value");
            Some(Point::new(ts.parse().unwrap(), value.parse().unwrap()))
        })
        .collect();
    assert!(points.windows(2).all(|pair| pair[0].ts < pair[1].ts));
    points
}

// The actual v3 serializer writes all block records and file metadata to this sink.
#[derive(Default)]
struct CountBytes(usize);

impl io::Write for CountBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode(points: &[Point], block_size: usize, policy: Policy) -> Db {
    let mut db = Db::with_block_size(block_size);
    let mut series = Series::new(SERIES);
    series.blocks = points
        .chunks(block_size)
        .map(|chunk| policy.build(chunk))
        .collect();
    series.last_ts = points.last().map(|point| point.ts);
    db.series.insert(SERIES.into(), series);
    db
}

#[derive(Default)]
struct Measurements {
    encode_ns: Vec<u128>,
    decode_ns: Vec<u128>,
    blocks: Vec<(Codec, usize)>,
    snapshot_bytes: usize,
}

impl Measurements {
    fn measure(&mut self, points: &[Point], size: usize, policy: Policy, warmup: bool) {
        let start = Instant::now();
        let db = encode(black_box(points), size, policy);
        let encode_ns = start.elapsed().as_nanos();

        let query = Query::new(SERIES, i64::MIN, i64::MAX);
        let start = Instant::now();
        let decoded = black_box(db.query(&query).unwrap());
        let decode_ns = start.elapsed().as_nanos();
        assert_eq!(decoded.points, points);

        if !warmup {
            self.encode_ns.push(encode_ns);
            self.decode_ns.push(decode_ns);
        } else {
            self.blocks = db.series[SERIES]
                .blocks
                .iter()
                .map(|b| (b.codec, b.stored_bytes()))
                .collect();
            let mut byte_count = CountBytes::default();
            write_db(&db, &mut byte_count).unwrap();
            self.snapshot_bytes = byte_count.0;
        }
    }
}

fn median_per_point(values: &mut [u128], points: usize) -> f64 {
    values.sort_unstable();
    let low = values[(values.len() - 1) / 2];
    let high = values[values.len() / 2];
    (low + high) as f64 / (2 * points) as f64
}

fn analyze(
    points: &[Point],
    block_size: usize,
    policies: &[(&str, Policy)],
    measurements: &mut [Measurements],
) {
    let mut always = Vec::new();
    let mut exhaustive = Vec::new();
    let mut wins = Vec::new();
    for chunk in points.chunks(block_size) {
        let without = Block::build_with_gate::<true>(chunk, |_| false).stored_bytes();
        let with = Policy::Always.build(chunk).stored_bytes();
        let all = Policy::Exhaustive.build(chunk).stored_bytes();
        assert!(all <= with && with <= without);
        always.push(with);
        exhaustive.push(all);
        wins.push(with < without);
    }
    println!("policy,blocks,predictor_admitted,predictor_used,predictor_missed,predictor_missed_bytes,other_gate_missed_bytes,record_bytes,snapshot_bytes,encode_ns_per_point,decode_ns_per_point");
    for ((name, policy), result) in policies.iter().zip(measurements) {
        let mut admitted = 0;
        let mut used = 0;
        let mut misses = 0;
        let mut missed_bytes = 0;
        let mut other_bytes = 0;
        let mut record_bytes = 0;
        for (idx, (chunk, &(codec, bytes))) in
            points.chunks(block_size).zip(&result.blocks).enumerate()
        {
            admitted += usize::from(policy.admits(chunk));
            used += usize::from(codec == Codec::Predictor);
            record_bytes += bytes;
            assert!(bytes >= exhaustive[idx]);
            if bytes > always[idx] {
                assert!(wins[idx]);
                misses += 1;
                missed_bytes += bytes - always[idx];
            }
            if !matches!(policy, Policy::Exhaustive) {
                other_bytes += always[idx] - exhaustive[idx];
            }
        }
        let encode = median_per_point(&mut result.encode_ns, points.len());
        let decode = median_per_point(&mut result.decode_ns, points.len());
        let blocks = result.blocks.len();
        let snapshot = result.snapshot_bytes;
        println!("{name},{blocks},{admitted},{used},{misses},{missed_bytes},{other_bytes},{record_bytes},{snapshot},{encode:.2},{decode:.2}");
    }
}

fn number(var: &str, default: usize) -> usize {
    std::env::var(var).map_or(default, |s| s.parse().unwrap())
}

#[test]
#[ignore = "opt-in release benchmark"]
fn predictor_sampling() {
    let count = number("SHRUNK_SAMPLING_POINTS", 65_536);
    let block_size = number("SHRUNK_SAMPLING_BLOCK", DEFAULT_BLOCK_POINTS);
    let repeats = number("SHRUNK_SAMPLING_REPEATS", 9);
    assert!(count > 0 && (1..=super::MAX_BLOCK_SIZE).contains(&block_size) && repeats > 0);
    let workload_name = std::env::var("SHRUNK_SAMPLING_WORKLOAD").ok();
    let csv = std::env::var_os("SHRUNK_SAMPLING_CSV");
    let selected = std::env::var("SHRUNK_SAMPLING_POLICY").ok();
    let policies: Vec<_> = POLICIES
        .into_iter()
        .filter(|(name, _)| selected.as_deref().is_none_or(|s| s == *name))
        .collect();
    assert!(!policies.is_empty(), "unknown sampling policy");
    let names: Vec<_> = workload_name.as_deref().map_or_else(
        || {
            if csv.is_some() {
                vec!["csv"]
            } else {
                WORKLOADS.to_vec()
            }
        },
        |name| vec![name],
    );
    for name in names {
        let points = csv
            .as_deref()
            .map_or_else(|| workload(name, count), |path| read_csv(path.as_ref()));
        assert!(!points.is_empty() && points.len() <= super::MAX_QUERY_POINTS);
        println!(
            "workload={name},points={},block_size={block_size},repeats={repeats}",
            points.len()
        );
        let mut measurements: Vec<_> = (0..policies.len())
            .map(|_| Measurements::default())
            .collect();
        for run in 0..=repeats {
            for idx in (0..policies.len()).map(|idx| (idx + run) % policies.len()) {
                measurements[idx].measure(&points, block_size, policies[idx].1, run == 0);
            }
        }
        if selected.is_some() {
            // For process peak RSS, run one policy and skip the diagnostic encoders.
            let result = &mut measurements[0];
            let bytes = result.snapshot_bytes;
            let encode = median_per_point(&mut result.encode_ns, points.len());
            let decode = median_per_point(&mut result.decode_ns, points.len());
            println!("policy={},snapshot_bytes={bytes},encode_ns_per_point={encode:.2},decode_ns_per_point={decode:.2}", policies[0].0);
        } else {
            analyze(&points, block_size, &policies, &mut measurements);
        }
    }
}

#[test]
fn sampling_policies_use_valid_block_encodings() {
    let mut cases: Vec<_> = ["constant", "noise", "decimal", "mixed"]
        .into_iter()
        .map(|name| workload(name, DEFAULT_BLOCK_POINTS))
        .collect();
    cases.push(vec![
        Point::new(i64::MIN, -0.0),
        Point::new(-9, f64::INFINITY),
        Point::new(-3, f64::from_bits(0x7ff8_0000_0000_0042)),
        Point::new(1, f64::NEG_INFINITY),
        Point::new(i64::MAX, 0.0),
    ]);
    for points in &cases {
        for n in [1, 7, 8, 129, points.len()].map(|n| n.min(points.len())) {
            let sample = &points[..n];
            let expected = Codec::ALL
                .into_iter()
                .filter_map(|codec| codec.encode(sample))
                .map(|bytes| bytes.len())
                .min()
                .unwrap();
            let exhaustive = Policy::Exhaustive.build(sample);
            assert_eq!(exhaustive.payload.len(), expected);
            assert_eq!(exhaustive.decode().unwrap(), sample);
            for (_, policy) in POLICIES {
                let block = policy.build(sample);
                assert!(block.payload.len() >= expected);
                assert_eq!(block.decode().unwrap(), sample);
            }
        }
    }
}

#[test]
fn predictor_gate_can_miss_a_ramp_after_a_noisy_prefix() {
    let points = workload("mixed", 4 * DEFAULT_BLOCK_POINTS);
    let block = &points[3 * DEFAULT_BLOCK_POINTS..];
    assert!(!predictor_is_promising(block));
    let current = Block::build(block);
    let always = Policy::Always.build(block);
    let split = Policy::Split.build(block);
    assert_eq!(always.codec, Codec::Predictor);
    assert_eq!(split.codec, always.codec);
    assert_eq!(split.payload.len(), always.payload.len());
    assert!(always.payload.len() < current.payload.len());
}
