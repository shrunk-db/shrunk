use std::collections::HashSet;
use std::env;
use std::fmt::Display;
use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use shrunk::gen::{generate, Pattern};
use shrunk::{
    Agg, Block, Codec, Db, Point, Predicate, Query, QueryStats, SelectParam, SelectRows,
    SelectStatement, DEFAULT_BLOCK_POINTS,
};

const MAX_GEN: usize = 16_000_000;
const MAX_CSV_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CSV_POINTS: usize = 1_000_000;
const PATS: [Pattern; 6] = [
    Pattern::Cpu,
    Pattern::Counter,
    Pattern::Constant,
    Pattern::Noise,
    Pattern::Saw,
    Pattern::Oscillating,
];

const HELP: &str = "shrunk - tiny time series database
usage:
  shrunk seed <db> --series NAME [--pattern NAME] [--points N] [--interval MS] [--start MS] [--block-size N]
  shrunk ingest <db> --series NAME --file PATH
  shrunk query <db> --series NAME [--from MS] [--to MS] [--agg A] [--gt|--ge|--lt|--le|--eq|--ne X] [--every MS] [--limit N] [--csv] [--explain]
  shrunk select <db> 'SELECT * FROM series [WHERE ...] [ORDER BY timestamp DESC] [LIMIT N]' [--params N[,N...]] [--csv] [--explain]
  shrunk select <db> 'SELECT AVG(value) FROM series [WHERE ...] GROUP BY time_bucket(MS) [LIMIT N]' [--params N[,N...]] [--csv] [--explain]
  shrunk delete <db> --series NAME [--from MS] [--to MS] [--drop-series]
  shrunk retain <db> --since MS | --now MS --window MS
  shrunk rollup <db> --series NAME --target NAME --every MS --agg A [--from MS] [--to MS]
  shrunk stats <db> | bench | codec-bench | segment-bench | demo
";

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

struct Args<'a>(&'a [String]);
impl<'a> Args<'a> {
    fn check(&self, pos: usize, val: &[&str], sw: &[&str]) -> Result<(), String> {
        if self.0.len() < pos {
            return Err("missing database path".into());
        }
        if let Some(a) = self.0.iter().take(pos).find(|a| a.starts_with('-')) {
            return Err(format!("unexpected {a}"));
        }
        let (mut seen, mut i) = (HashSet::new(), pos);
        while i < self.0.len() {
            let opt = self.0[i].as_str();
            if !opt.starts_with('-') || !seen.insert(opt) {
                return Err(format!("bad/duplicate option {opt}"));
            }
            if val.contains(&opt) {
                if self.0.get(i + 1).is_none_or(|v| v.starts_with("--")) {
                    return Err(format!("missing value for {opt}"));
                }
                i += 2;
            } else if sw.contains(&opt) {
                i += 1;
            } else {
                return Err(format!("unknown option {opt}"));
            }
        }
        Ok(())
    }
    fn db(&self) -> Result<PathBuf, String> {
        self.0
            .first()
            .filter(|s| !s.starts_with("--"))
            .map(PathBuf::from)
            .ok_or_else(|| "missing db".into())
    }
    fn opt(&self, k: &str) -> Option<&'a str> {
        self.0
            .iter()
            .position(|a| a == k)
            .and_then(|i| self.0.get(i + 1))
            .map(String::as_str)
    }
    fn req(&self, k: &str) -> Result<&'a str, String> {
        self.opt(k).ok_or_else(|| format!("missing {k}"))
    }
    fn has(&self, k: &str) -> bool {
        self.0.iter().any(|a| a == k)
    }
    fn num<T: FromStr>(&self, k: &str, def: T) -> Result<T, String>
    where
        T::Err: Display,
    {
        self.opt(k).map_or(Ok(def), |s| {
            s.parse().map_err(|e| format!("invalid {k}: {e}"))
        })
    }
    fn pts(&self, def: usize) -> Result<usize, String> {
        let n = self.num("--points", def)?;
        if n == 0 || n > MAX_GEN {
            Err("invalid --points".into())
        } else {
            Ok(n)
        }
    }
    fn bs(&self) -> Result<usize, String> {
        let n = self.num("--block-size", DEFAULT_BLOCK_POINTS)?;
        if n == 0 {
            Err("--block-size must be > 0".into())
        } else {
            Ok(n)
        }
    }
    fn pat(&self) -> Result<Pattern, String> {
        let s = self.opt("--pattern").unwrap_or("cpu");
        Pattern::parse(s).ok_or_else(|| format!("unknown pattern {s:?}"))
    }
}

fn es<T>(r: shrunk::Result<T>) -> Result<T, String> {
    r.map_err(|e| e.to_string())
}
fn parse_agg(s: &str) -> Result<Agg, String> {
    Agg::parse(s).ok_or_else(|| format!("unknown agg {s:?}"))
}

fn emit(line: impl Display) -> Result<bool, String> {
    match writeln!(io::stdout(), "{line}") {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

fn write_gen(db: &mut Db, s: &str, pts: &[Point]) -> Result<(), String> {
    for c in pts.chunks(1_000_000) {
        es(db.write_many(s, c))?;
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let raw: Vec<String> = env::args().skip(1).collect();
    if raw.is_empty() || matches!(raw[0].as_str(), "-h" | "--help") {
        print!("{HELP}");
        return Ok(());
    }
    let a = Args(&raw[1..]);
    match raw[0].as_str() {
        "seed" => cmd_seed(a),
        "ingest" => cmd_ingest(a),
        "delete" => cmd_delete(a),
        "retain" => cmd_retain(a),
        "rollup" => cmd_rollup(a),
        "query" => cmd_query(a),
        "select" => cmd_select(a),
        "stats" => {
            a.check(1, &[], &[])?;
            let path = a.db()?;
            let db = es(Db::open(&path))?;
            println!(
                "database: {} ({})",
                path.display(),
                hbytes(fs::metadata(&path).map(|m| m.len()).unwrap_or(0))
            );
            print_summaries(&db);
            Ok(())
        }
        "bench" => cmd_bench(a),
        "codec-bench" => cmd_codec_bench(a),
        "segment-bench" => cmd_segment_bench(a),
        "demo" => cmd_demo(a),
        c => Err(format!("unknown command {c:?}\n\n{HELP}")),
    }
}

fn cmd_seed(a: Args) -> Result<(), String> {
    a.check(
        1,
        &[
            "--series",
            "--pattern",
            "--points",
            "--interval",
            "--start",
            "--block-size",
        ],
        &[],
    )?;
    let path = a.db()?;
    if path.exists() {
        return Err("database already exists".into());
    }
    let (s, pat, n) = (
        a.opt("--series").unwrap_or("metric"),
        a.pat()?,
        a.pts(100_000)?,
    );
    let batch = generate(
        pat,
        n,
        a.num("--start", 1_700_000_000_000)?,
        a.num("--interval", 1000)?,
    );
    let mut db = Db::with_block_size(a.bs()?);
    let t0 = Instant::now();
    write_gen(&mut db, s, &batch)?;
    let t1 = Instant::now();
    es(db.save(&path))?;
    println!(
        "seeded {n} pts into {s:?} ({}) in {:.0} ms, saved in {:.0} ms",
        pat.name(),
        ms(t1 - t0),
        ms(t1.elapsed())
    );
    print_summaries(&db);
    Ok(())
}

fn cmd_ingest(a: Args) -> Result<(), String> {
    a.check(1, &["--series", "--file"], &[])?;
    let (path, s, file) = (a.db()?, a.req("--series")?, a.req("--file")?);
    let f = fs::File::open(file).map_err(|e| format!("open {file}: {e}"))?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_CSV_BYTES {
        return Err("CSV must be regular file <= 64 MiB".into());
    }
    let mut text = String::new();
    f.take(MAX_CSV_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() as u64 > MAX_CSV_BYTES {
        return Err("CSV exceeds 64 MiB".into());
    }
    let pts = parse_csv(&text)?;
    let mut db = es(Db::load_or_new(&path))?;
    let (before, t0) = (db.point_count(), Instant::now());
    es(db.write_many(s, &pts))?;
    es(db.save(&path))?;
    println!(
        "ingested {} pts into {s:?} in {:.0} ms",
        db.point_count() - before,
        ms(t0.elapsed())
    );
    print_summaries(&db);
    Ok(())
}

fn cmd_query(a: Args) -> Result<(), String> {
    a.check(
        1,
        &[
            "--series", "--from", "--to", "--agg", "--limit", "--gt", "--ge", "--lt", "--le",
            "--eq", "--ne", "--every",
        ],
        &["--csv", "--explain"],
    )?;
    let (path, s, from, to) = (
        a.db()?,
        a.req("--series")?,
        a.num("--from", i64::MIN)?,
        a.num("--to", i64::MAX)?,
    );
    let limit = a
        .opt("--limit")
        .map(|v| {
            v.parse::<usize>()
                .map_err(|_| String::from("invalid --limit"))
        })
        .transpose()?;
    let (explain, csv, db, pred) = (
        a.has("--explain"),
        a.has("--csv"),
        es(Db::open(&path))?,
        parse_pred(&a)?,
    );
    if let Some(ev) = a.opt("--every") {
        if pred.is_some() || limit.is_some() {
            return Err("--every forbids filter/--limit".into());
        }
        let iv: i64 = ev.parse().map_err(|_| "invalid --every")?;
        return print_points(
            &es(db.downsample(s, from, to, iv, parse_agg(a.req("--agg")?)?))?,
            csv,
            explain,
        );
    }
    if let Some(agg) = a.opt("--agg") {
        if limit.is_some() || csv {
            return Err("--agg forbids --limit/--csv".into());
        }
        let res = es(db.aggregate(s, from, to, parse_agg(agg)?, pred))?;
        let text = res.value.map_or_else(
            || "null".into(),
            |v| {
                let fx = format!("{v:.6}");
                if fx.parse::<f64>().is_ok_and(|r| r.to_bits() == v.to_bits()) {
                    fx
                } else {
                    v.to_string()
                }
            },
        );
        if emit(text)? && explain {
            print_stats(&res.stats)?;
        }
        return Ok(());
    }
    let mut q = Query::new(s, from, to);
    (q.predicate, q.limit) = (pred, limit);
    print_points(&es(db.query(&q))?, csv, explain)
}

fn print_points(res: &shrunk::QueryResult, csv: bool, explain: bool) -> Result<(), String> {
    if csv && !emit("timestamp,value")? {
        return Ok(());
    }
    let sep = if csv { ',' } else { ' ' };
    for p in &res.points {
        if !emit(format!("{}{sep}{}", p.ts, p.value))? {
            return Ok(());
        }
    }
    if explain {
        print_stats(&res.stats)?;
    }
    Ok(())
}

fn cmd_select(a: Args) -> Result<(), String> {
    let path = a.db()?;
    let sql =
        a.0.get(1)
            .filter(|sql| !sql.starts_with("--"))
            .ok_or("missing SELECT statement")?;
    a.check(2, &["--params"], &["--csv", "--explain"])?;
    let params = select_params(a.opt("--params"))?;
    let statement = es(SelectStatement::parse(sql, &params))?;
    let db = es(Db::open(&path))?;
    let result = es(statement.execute(&db))?;
    let csv = a.has("--csv");
    let sep = if csv { ',' } else { ' ' };
    if csv {
        let header = match &result.rows {
            SelectRows::Timestamp(_) => emit("timestamp"),
            SelectRows::Value(_) => emit("value"),
            SelectRows::TimestampValue(_) => emit("timestamp,value"),
            SelectRows::ValueTimestamp(_) => emit("value,timestamp"),
            SelectRows::Aggregate { function, .. } => emit(select_aggregate_name(*function)),
            SelectRows::Buckets { function, .. } => emit(format_args!(
                "timestamp,{}",
                select_aggregate_name(*function)
            )),
        };
        if !header? {
            return Ok(());
        }
    }
    let printed = match result.rows {
        SelectRows::Timestamp(rows) => emit_rows(rows, emit)?,
        SelectRows::Value(rows) => emit_rows(rows, emit)?,
        SelectRows::TimestampValue(rows) => {
            emit_rows(rows, |p| emit(format_args!("{}{sep}{}", p.ts, p.value)))?
        }
        SelectRows::ValueTimestamp(rows) => {
            emit_rows(rows, |(v, ts)| emit(format_args!("{v}{sep}{ts}")))?
        }
        SelectRows::Aggregate { value, .. } => emit_rows(value, emit)?,
        SelectRows::Buckets { rows, .. } => {
            emit_rows(rows, |(ts, v)| emit(format_args!("{ts}{sep}{v}")))?
        }
    };
    if printed && a.has("--explain") {
        print_stats(&result.stats)?;
    }
    Ok(())
}

fn select_params(list: Option<&str>) -> Result<Vec<SelectParam>, String> {
    let Some(list) = list else {
        return Ok(Vec::new());
    };
    list.split(',')
        .enumerate()
        .map(|(index, token)| {
            if index == SelectStatement::MAX_PARAMS {
                return Err(format!(
                    "--params accepts at most {} values",
                    SelectStatement::MAX_PARAMS
                ));
            }
            let value = if token.contains(['.', 'e', 'E']) {
                token
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(SelectParam::Real)
            } else {
                token.parse::<i64>().ok().map(SelectParam::Integer)
            };
            value.ok_or_else(|| format!("invalid numeric --params value {}", index + 1))
        })
        .collect()
}

fn select_aggregate_name(function: Agg) -> &'static str {
    match function {
        Agg::Count => "count(*)",
        Agg::Sum => "sum(value)",
        Agg::Min => "min(value)",
        Agg::Max => "max(value)",
        Agg::Avg => "avg(value)",
    }
}

fn emit_rows<T>(
    rows: impl IntoIterator<Item = T>,
    mut write: impl FnMut(T) -> Result<bool, String>,
) -> Result<bool, String> {
    for row in rows {
        if !write(row)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn cmd_delete(a: Args) -> Result<(), String> {
    a.check(1, &["--series", "--from", "--to"], &["--drop-series"])?;
    let (path, s, drop) = (a.db()?, a.req("--series")?, a.has("--drop-series"));
    if drop && (a.opt("--from").is_some() || a.opt("--to").is_some()) {
        return Err("--drop-series forbids --from/--to".into());
    }
    let mut db = es(Db::open_rw(&path))?;
    let n = if drop {
        es(db.delete_series(s))?
    } else {
        es(db.delete_range(s, a.num("--from", i64::MIN)?, a.num("--to", i64::MAX)?))?.points_deleted
    };
    println!("deleted {n} points from {s:?}");
    Ok(())
}

fn cmd_retain(a: Args) -> Result<(), String> {
    a.check(1, &["--since", "--now", "--window"], &[])?;
    let cutoff = match (a.opt("--since"), a.opt("--window")) {
        (Some(s), None) if a.opt("--now").is_none() => {
            s.parse::<i64>().map_err(|_| "invalid --since")?
        }
        (None, Some(w)) => {
            let w: i64 = w
                .parse()
                .ok()
                .filter(|&v| v > 0)
                .ok_or("--window must be > 0")?;
            a.req("--now")?
                .parse::<i64>()
                .map_err(|_| "invalid --now")?
                .saturating_sub(w)
        }
        _ => return Err("use --since MS or --now MS --window MS".into()),
    };
    let mut db = es(Db::open_rw(&a.db()?))?;
    println!(
        "deleted {} points; retained timestamps >= {cutoff}",
        es(db.retain_since(cutoff))?.points_deleted
    );
    Ok(())
}

fn cmd_rollup(a: Args) -> Result<(), String> {
    a.check(
        1,
        &["--series", "--target", "--every", "--agg", "--from", "--to"],
        &[],
    )?;
    let (src, dst) = (a.req("--series")?, a.req("--target")?);
    let iv: i64 = a.req("--every")?.parse().map_err(|_| "invalid --every")?;
    let mut db = es(Db::open_rw(&a.db()?))?;
    let n = es(db.rollup(
        src,
        dst,
        a.num("--from", i64::MIN)?,
        a.num("--to", i64::MAX)?,
        iv,
        parse_agg(a.req("--agg")?)?,
    ))?;
    println!("materialized {n} buckets from {src:?} into {dst:?}");
    Ok(())
}

fn cmd_bench(a: Args) -> Result<(), String> {
    a.check(0, &["--points", "--pattern", "--block-size"], &[])?;
    let (n, pat, bs, path) = (a.pts(1_000_000)?, a.pat()?, a.bs()?, tmp_path("bench"));
    let (st, iv, end) = (
        1_700_000_000_000i64,
        1000i64,
        1_700_000_000_000 + (n as i64 - 1) * 1000,
    );
    let batch = generate(pat, n, st, iv);
    let mut db = Db::with_block_size(bs);
    let t = Instant::now();
    write_gen(&mut db, "bench", &batch)?;
    let d_ing = t.elapsed();
    let t = Instant::now();
    es(db.save(&path))?;
    let d_save = t.elapsed();
    let sz = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let t = Instant::now();
    let db = es(Db::open(&path))?;
    let d_open = t.elapsed();
    let t = Instant::now();
    let scan = es(db.query(&Query::new("bench", st, end)))?;
    let d_scan = t.elapsed();
    let t = Instant::now();
    let agg = es(db.aggregate("bench", st, end, Agg::Avg, None))?;
    let d_agg = t.elapsed();
    let t = Instant::now();
    let filt = es(db.query(
        &Query::new("bench", st, st + (n as i64 / 100).max(1) * iv).filter(Predicate::Gt(90.0)),
    ))?;
    let d_filt = t.elapsed();
    println!(
        "bench {n} pts {} bs={bs} | ing {:.1}ms | save {:.1}ms ({}) | open {:.1}ms",
        pat.name(),
        ms(d_ing),
        ms(d_save),
        hbytes(sz),
        ms(d_open)
    );
    println!(
        "scan {:.1}ms ({}) | avg {:.1}ms ({} fast) | filt {:.1}ms ({}, {} skip)",
        ms(d_scan),
        scan.points.len(),
        ms(d_agg),
        agg.stats.fast_blocks,
        ms(d_filt),
        filt.points.len(),
        filt.stats.compression_skips()
    );
    print_summaries(&db);
    let _ = fs::remove_file(&path);
    Ok(())
}

fn cmd_codec_bench(a: Args) -> Result<(), String> {
    a.check(0, &["--points", "--block-size"], &[])?;
    let (n, bs) = (a.pts(1_000_000)?, a.bs()?);
    println!(
        "{:<11} {:<13} {:>8} {:>7} {:>9} {:>9}",
        "pattern", "codec", "b/pt", "ratio", "enc ns", "dec ns"
    );
    for pat in PATS {
        let batch = generate(pat, n, 1_700_000_000_000, 1000);
        let nf = batch.len() as f64;
        let mut rows = Vec::new();
        for c in Codec::ALL {
            let t0 = Instant::now();
            let Some(enc): Option<Vec<_>> = batch.chunks(bs).map(|ch| c.encode(ch)).collect()
            else {
                continue;
            };
            let (te, tot) = (t0.elapsed(), enc.iter().map(Vec::len).sum::<usize>());
            let t1 = Instant::now();
            let mut dec = 0usize;
            for (ch, b) in batch.chunks(bs).zip(&enc) {
                dec += c.decode(b, ch.len())?.len();
            }
            std::hint::black_box(dec);
            rows.push((
                c.name(),
                (tot * 8) as f64 / nf,
                te.as_secs_f64() * 1e9 / nf,
                t1.elapsed().as_secs_f64() * 1e9 / nf,
            ));
        }
        let best = rows.iter().map(|r| r.1).fold(f64::INFINITY, f64::min);
        for (name, bpp, te, td) in rows {
            let star = if (bpp - best).abs() < 1e-9 { " *" } else { "" };
            println!(
                "{:<11} {:<13} {:>8.2} {:>6.1}x {:>9.1} {:>9.1}{star}",
                pat.name(),
                name,
                bpp,
                128.0 / bpp,
                te,
                td
            );
        }
    }
    Ok(())
}

fn cmd_segment_bench(a: Args) -> Result<(), String> {
    a.check(
        0,
        &[
            "--points",
            "--block-size",
            "--min-seg",
            "--max-seg",
            "--lz-variance",
        ],
        &[],
    )?;
    let (n, bs, min_s) = (
        a.pts(1_000_000)?,
        a.bs()?,
        a.num("--min-seg", 128usize)?.max(1),
    );
    let (max_s, limit) = (
        a.num("--max-seg", 4096usize)?.max(min_s),
        a.num("--lz-variance", 16.0f64)?,
    );
    println!(
        "{:<11} {:>9} {:>9} {:>9} {:>8} {:>8}",
        "pattern", "fixed", "fix@avg", "seg", "chg%", "segs"
    );
    for pat in PATS {
        let batch = generate(pat, n, 1_700_000_000_000, 1000);
        let fixed: usize = batch
            .chunks(bs)
            .map(|c| Block::build(c).stored_bytes())
            .sum();
        let mut lz = vec![64.0f64];
        lz.extend(batch.windows(2).map(|w| {
            let x = w[0].value.to_bits() ^ w[1].value.to_bits();
            if x == 0 {
                64.0
            } else {
                x.leading_zeros() as f64
            }
        }));
        let (mut segs, mut s) = (Vec::new(), 0);
        while s < lz.len() {
            let mut e = (s + min_s).min(lz.len());
            let (mut sum, mut sq) = lz[s..e]
                .iter()
                .fold((0.0, 0.0), |(x, y), &v| (x + v, y + v * v));
            while e < lz.len() && e - s < max_s {
                let (ns, nq, l) = (sum + lz[e], sq + lz[e] * lz[e], (e - s + 1) as f64);
                if (nq / l - (ns / l).powi(2)).max(0.0) > limit {
                    break;
                }
                (sum, sq, e) = (ns, nq, e + 1);
            }
            segs.push((s, e));
            s = e;
        }
        let seg: usize = segs
            .iter()
            .map(|&(i, j)| Block::build(&batch[i..j]).stored_bytes())
            .sum();
        let avg_l = (batch.len() / segs.len().max(1)).max(1);
        let fa: usize = batch
            .chunks(avg_l)
            .map(|c| Block::build(c).stored_bytes())
            .sum();
        let bpp = |b: usize| (b * 8) as f64 / batch.len() as f64;
        println!(
            "{:<11} {:>9.2} {:>9.2} {:>9.2} {:>7.2}% {:>8}",
            pat.name(),
            bpp(fixed),
            bpp(fa),
            bpp(seg),
            (seg as f64 / fa as f64 - 1.0) * 100.0,
            segs.len()
        );
    }
    Ok(())
}

fn cmd_demo(a: Args) -> Result<(), String> {
    a.check(0, &["--points"], &[])?;
    let (n, path, st, iv) = (
        a.pts(200_000)?,
        tmp_path("demo"),
        1_700_000_000_000i64,
        1000i64,
    );
    let (mut db, t0) = (Db::new(), Instant::now());
    for (s, p) in [
        ("cpu.load", Pattern::Cpu),
        ("requests.total", Pattern::Counter),
        ("thermostat.setpoint", Pattern::Constant),
    ] {
        write_gen(&mut db, s, &generate(p, n, st, iv))?;
    }
    es(db.save(&path))?;
    let db = es(Db::open(&path))?;
    println!(
        "demo 3x{n} pts in {:.0} ms; {}",
        ms(t0.elapsed()),
        hbytes(fs::metadata(&path).map(|m| m.len()).unwrap_or(0))
    );
    print_summaries(&db);
    let end = st + (n as i64 - 1) * iv;
    let avg = es(db.aggregate("cpu.load", st, end, Agg::Avg, None))?;
    println!(
        "avg(cpu.load) = {:.4} ({}/{} fast)",
        avg.value.unwrap_or(f64::NAN),
        avg.stats.fast_blocks,
        avg.stats.blocks_total
    );
    let ws = st + (n as i64 * 9 / 10) * iv;
    print_stats(&es(db.query(&Query::new("cpu.load", ws, ws + 299_000)))?.stats)?;
    let _ = fs::remove_file(&path);
    Ok(())
}

fn esc_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '\\' => out.extend(c.escape_debug()),
            c if c.is_control() => out.extend(c.escape_debug()),
            '\u{061c}'
            | '\u{200e}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => out.extend(c.escape_unicode()),
            c => out.push(c),
        }
    }
    out
}

fn print_summaries(db: &Db) {
    println!(
        "\n{:<20} {:>10} {:>8} {:>10} {:>10} {:>7} {:>7}  codecs",
        "series", "points", "blocks", "stored", "raw", "ratio", "b/pt"
    );
    let (mut tp, mut ts, mut tr) = (0u64, 0usize, 0u64);
    for s in db.summaries() {
        (tp, ts, tr) = (tp + s.points, ts + s.stored_bytes, tr + s.raw_bytes);
        let cs: Vec<_> = s
            .codecs
            .iter()
            .map(|c| format!("{} {}b/{}B", c.codec, c.blocks, c.bytes))
            .collect();
        println!(
            "{:<20} {:>10} {:>8} {:>10} {:>10} {:>6.1}x {:>7.2}  {}",
            esc_name(&s.name),
            s.points,
            s.blocks,
            hbytes(s.stored_bytes as u64),
            hbytes(s.raw_bytes),
            s.ratio(),
            s.bits_per_point(),
            cs.join(", ")
        );
    }
    let ratio = if ts == 0 { 0.0 } else { tr as f64 / ts as f64 };
    println!(
        "{:<20} {:>10} {:>8} {:>10} {:>10} {:>6.1}x\n",
        "total",
        tp,
        "",
        hbytes(ts as u64),
        hbytes(tr),
        ratio
    );
}

fn print_stats(s: &QueryStats) -> Result<(), String> {
    let r = writeln!(
        io::stderr(),
        "blocks: {} total, {} visited, {} decoded, {} skipped ({}t/{}v), {} fast | {} pts / {} B",
        s.blocks_total,
        s.blocks_visited,
        s.blocks_decoded,
        s.compression_skips(),
        s.blocks_skipped_time,
        s.blocks_skipped_value,
        s.fast_blocks,
        s.points_decoded,
        s.bytes_decoded
    );
    match r {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn parse_pred(a: &Args) -> Result<Option<Predicate>, String> {
    type Ctor = fn(f64) -> Predicate;
    let ops: [(&str, Ctor); 6] = [
        ("--gt", Predicate::Gt),
        ("--ge", Predicate::Ge),
        ("--lt", Predicate::Lt),
        ("--le", Predicate::Le),
        ("--eq", Predicate::Eq),
        ("--ne", Predicate::Ne),
    ];
    let mut found = None;
    for (k, make) in ops {
        if let Some(v) = a.opt(k) {
            if found.is_some() {
                return Err("use only one value filter".into());
            }
            found = Some(make(v.parse().map_err(|_| format!("invalid {k}"))?));
        }
    }
    Ok(found)
}

fn parse_csv(text: &str) -> Result<Vec<Point>, String> {
    let (mut pts, mut first) = (Vec::new(), true);
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with('#')
            || (std::mem::take(&mut first) && line == "timestamp,value")
        {
            continue;
        }
        let mut it = line.split(',');
        let (Some(t), Some(v), None) = (it.next(), it.next(), it.next()) else {
            return Err(format!("line {}: bad csv", idx + 1));
        };
        let ts = t
            .trim()
            .parse()
            .map_err(|_| format!("line {}: bad ts", idx + 1))?;
        let value = v
            .trim()
            .parse()
            .map_err(|_| format!("line {}: bad value", idx + 1))?;
        if pts.len() >= MAX_CSV_POINTS {
            return Err("CSV limit exceeded".into());
        }
        pts.push(Point { ts, value });
    }
    Ok(pts)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}
fn hbytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1024.0 && i + 1 < U.len() {
        (v, i) = (v / 1024.0, i + 1);
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}
fn tmp_path(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    env::temp_dir().join(format!(
        "shrunk-{tag}-{}-{}.db",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}
