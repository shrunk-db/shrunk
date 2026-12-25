# Testing and benchmarks

## Bounded fuzz targets

The standalone `fuzz/` crate uses production entry points and has its own
lockfile. Stable CI replays deterministic edge cases with
`cargo test --manifest-path fuzz/Cargo.toml --lib --locked`. To run the
coverage-guided targets locally, install a Rust nightly, cargo-fuzz and a C++
compiler supported by libFuzzer. Run these commands from the repository root:

```sh
rustup toolchain install nightly
cargo install cargo-fuzz --locked
python3 fuzz/seed.py
for target in codec_decode codec_roundtrip snapshot wal_recovery; do
  cargo +nightly fuzz run --features engine "$target" -- \
    -runs=100 -max_len=4096 -timeout=10 -rss_limit_mb=1024 || exit 1
done
```

For a longer campaign, replace `-runs=100` with `-max_total_time=1800`
(30 minutes per target). The timeout is per input. Use a local temporary
filesystem with adequate space for the corpus and test WALs.

| Target | Input and invariant |
| --- | --- |
| `codec_decode` | Codec selector, one-byte point count, then payload. Every successful decode must return the requested number of points. |
| `codec_roundtrip` | Up to 32 timestamp/value-bit pairs. Sort and deduplicate by timestamp, then verify exact bits for every applicable codec. |
| `snapshot` | Up to 4 KiB passed to the production reader. Seed with the repository's GPL-3.0-or-later v1 and v2 fixtures. The smoke suite also writes and opens a v3 file. Validation uses the existing per-block decode limit and never collects every decoded series into a single result. |
| `wal_recovery` | Two little-endian cut-position bytes, a batch-size selector, and up to 32 points. Generate a real WAL, truncate at the selected byte, and compare read-only replay and writer repair to independently recorded batch ends. Reopening after repair must yield exactly the same points. |

Inputs never supply file paths. Each storage case uses a fresh temporary
directory, removed at the end of the case. The WAL target models interrupted
appends with durable prefixes. It does not model power-loss ordering inside
the filesystem.

libFuzzer reports the failing target and saves the input under
`fuzz/artifacts/<target>/`. Replay it using
`cargo +nightly fuzz run --features engine <target> <artifact>`.
Reduce failures with `cargo +nightly fuzz tmin --features engine <target> <artifact>`
and add a small deterministic test asserting the expected codec or recovery
behavior. Follow SECURITY.md for security-sensitive reports.

## Test suite

```sh
cargo test --all-targets
cargo test --doc
```

The suite covers bit-level IO, round trips for every codec (including NaN,
infinities, -0.0, and negative timestamps), randomized round trips, codec-id
stability, codec selection, time and value block skipping, aggregate results
checked against a naive fold, limits, persistence, append after reopen, snapshot
payload checksums and metadata consistency, v1/v2 migration, atomic batches,
WAL recovery, short length prefix repair, rejection of ambiguous truncation and
corrupt lengths, idempotent replay after a checkpoint, and snapshot-safe
readers. Bounded synthetic cases also cover float-bit preservation, varint
boundaries, sparse WALs, WAL symlinks and permissions, writer locking, stale
destination WALs, and injected snapshot failures before write, sync, rename,
directory sync, and WAL truncation. Deterministic WAL faults cover each partial
header length from 1 through 15 bytes, every boundary of a single-point record,
header/record sync failures, rollback truncate/sync failures, and checkpoint truncate/sync
failures. They verify safe retry after durable rollback, mutation rejection
before memory or files change when rollback fails, and acknowledged data after
read-only and writer reopen. Isolated subprocess tests change cwd after opening
both WAL-only and snapshot-backed writers, then checkpoint, run lifecycle
maintenance, and reopen while checking that a same-named database in the new
cwd remains unchanged. A parent-symlink case also checks that successful save
does not rebind the writer before the symlink is retargeted.

Lifecycle tests compare range deletion and every downsampling aggregate with
independent reference results across block sizes, pending points, negative and
extreme timestamps, empty buckets, NaNs, and infinities. They check repeated
event-time retention, one-time rollup retry behavior, unchanged compressed
payloads, old readers, WAL-only starts, tail deletion followed by appends and
reopen, and the CLI maintenance flow. Failure injection at each snapshot stage
verifies that memory and recovery retain the same published generation.

The service is a separate Cargo crate. Run its policy unit tests as well as the
real HTTP process smoke tests:

```sh
cargo test --manifest-path service/Cargo.toml --all-targets --locked
cargo build --manifest-path service/Cargo.toml --locked
python3 service/tests/smoke.py --binary service/target/debug/shrunk-server
```

The HTTP smoke covers bounded bucket pagination, partial edge buckets and
cross-block aggregation, automatically compressed rollup storage, rejection of
oversized rollups before target creation, authenticated range/series deletion,
required deletion bounds, event-time retention, and crash/restart persistence.
A separate policy scenario checks wall-clock expiry at startup and on a timer,
future points, and no-op ticks without snapshot rewrites. The same smoke runs
against the built image in container CI, which also runs the service unit tests.
Additional fault tests require a directory durability barrier before appends,
identical delete/retention retries, and a reopened writer can proceed after a
failed post-rename sync. A reduced snapshot-size limit verifies that oversized
rollups fail before publication and leave the prior snapshot readable.
The CLI subprocess flow lives in its own integration test binary so process
creation cannot briefly inherit a WAL writer's open file description from a
parallel lifecycle test in the same test process.

Run one test while iterating:

```sh
cargo test codec::tests::randomized_roundtrips_for_every_codec
cargo test --test integration wal
```

## Website demo tests

The hosted demo has its own Node test suite:

```sh
cd site && npm test
npm run typecheck
```

The archive tests use a local `redis-server` (or `REDIS_SERVER_BIN`). The demo's
upstream readers — the NOAA feed and the archive Redis REST adapter — parse
responses through a bounded reader in `site/demo/http.mjs` that rejects bodies
beyond a byte budget before parsing (`maxFeedBytes` for the feed,
`ARCHIVE_LIMITS.maxResponseBytes` for Redis REST), so an anomalous upstream
fails through the demo's normal error paths.

Legacy format fixtures live in `tests/fixtures/`:

- `v1.shrunk`: a v1 database used by the migration test.
- `v2.shrunk`: a v2 database used by the migration test.

Before opening a pull request, run the core Rust checks:

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
cargo test --all-targets
cargo test --doc
cargo build --release
```

Additional checks are defined in the [CI workflows](../.github/workflows/).

## Checkpoint cost after a small append

```sh
cargo test --release --locked --test shrunk checkpoint_after_small_append -- --ignored --nocapture --test-threads=1
```

The workload extends the earlier fixed-append benchmark to measure recovery and
reads. For each size it builds one deterministic CPU series using 1,024-point
blocks and 1 ms spacing. Five trials start from fresh copies of that snapshot.
Each appends the same 128 readings for that size. The benchmark checks the
recovered and reopened point counts, the appended values, a historical block,
and that checkpoint drains the WAL. [Original workload in PR #33](https://github.com/shrunk-db/shrunk/pull/33)

Each CSV row gives file lengths and microsecond timings for a single trial.
Checkpoint includes snapshot creation, all syncs, replacement validation and
WAL truncation. Recovery is read-only open with the appended batch in the WAL.
Reopen is read-only open after the checkpoint with an empty WAL. Query timings
come from that reopened handle and cover one aligned historical block of
1,024 readings and the 128 recent readings. Copying the seed and appending are
outside the timed intervals.

The logical bytes written during the v3 checkpoint are the new snapshot
length. When Linux exposes `/proc/self/io`, the benchmark also reports the
process's checkpoint-only changes in `wchar` and `write_bytes`. The former
counts bytes written through system calls and the latter counts bytes
attributed to the process by Linux at the storage layer. The latter can
exclude filesystem journal traffic and tells nothing about storage firmware
writes. Both columns are empty if the counters are unavailable. Set `TMPDIR`
to a private directory on the filesystem to measure. The benchmark uses a warm
page cache and a single series with an aligned existing tail. Results depend
on compression, filesystem, storage and machine load.

Measured against storage code at `ef7582f` with rustc 1.99.1 in release mode,
Linux x86-64 on an Intel Core i5-8265U pinned to CPU 2, and `TMPDIR` on ext4
with 4 KiB blocks. Times are medians of five trials. Each row had a 2,084-byte
WAL. Application writes matched the full replacement snapshot length in every
trial.

| Existing points | App writes (B) | Linux writes (B) | App writes / WAL | Checkpoint (ms) | WAL recovery (ms) | Clean reopen (ms) | Historical query (µs) | Recent query (µs) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 16,384 | 110,500 | 110,592 | 53.0× | 1,715.33 | 0.79 | 0.78 | 37 | 7 |
| 131,072 | 877,843 | 880,640 | 421.2× | 1,924.34 | 5.19 | 6.67 | 53 | 9 |
| 524,288 | 3,509,243 | 3,510,272 | 1,683.9× | 1,913.72 | 18.25 | 18.86 | 37 | 6 |
| 2,097,152 | 14,033,330 | 14,036,992 | 6,733.8× | 2,725.62 | 71.91 | 72.00 | 38 | 6 |

At 2,097,152 existing points, the replacement grew by 900 bytes and the
checkpoint wrote 14,033,330 bytes. Checkpoint latency varied on the shared
machine. Individual samples in the five-trial run ranged from 1.44 to 6.46
seconds. An earlier run of the same workload had per-size medians of about
0.33 to 0.59 seconds. Compare timings on the same filesystem under similar
load.

See the [incremental checkpoint design](research/incremental-checkpoints.md)
for publication, recovery and compatibility trade-offs.

## Formal checks

The [core verification guide](../proofs/README.md) separates Lean
model proofs from Kani checks of actual Rust helpers, with explicit bounds,
assumptions, and remaining gaps. With Lean 4.19.0 and Kani 0.68.0 installed:

```sh
bash scripts/verify-lean.sh
cargo kani --lib
```

CI checks all standalone Lean modules with warnings treated as errors and runs
all library Kani harnesses with unwinding assertions enabled. These checks do
not replace the runtime tests or establish full-repository formal correctness.

## Linters

CI runs these linters on every pull request:

- `rustfmt` checks formatting.
- `clippy` runs the Rust lints. `Cargo.toml` denies `clippy::all` and forbids
  `unsafe` code.
- `rustdoc` treats warnings as errors, so broken doc links fail the job.
- `typos` checks spelling. Valid words that look misspelled, such as the
  `Comput.` journal abbreviation in [COMPRESSION.md](COMPRESSION.md), are listed
  in `typos.toml`.
- `actionlint` checks the workflow files in `.github/workflows/`.

Install the two tools that Rust does not ship:

```sh
cargo install typos-cli
brew install actionlint
```

Then run the linters locally:

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
typos
actionlint
```

## SELECT query microbenchmark

```sh
cargo test --locked --release --test shrunk select_query_benchmark -- --ignored --nocapture
```

The benchmark writes 131,072 generated CPU points into an in-memory database
using the default 1,024-point blocks. It reports the median per-call time from
seven batches for a filtered forward limit, a whole-series average, a
latest-ten query, and a ten-row continuation at the midpoint with integer and
UTC cursor literals. The comparisons for the original three queries use the
existing Rust query and aggregate methods, including a full scan followed by
reversing and taking ten points for the latest rows. Database setup is outside
the timed measurements.

The benchmark checks that the descending SELECT decodes one block and skips
127 by its limit, while the full average uses metadata from all 128 blocks.
Both continuation queries return the same rows, skip 64 blocks by time, decode
one, and skip 63 by the limit. Two release runs on Linux x86-64 (Core i5-8265U,
Rust 1.99.1) reported 14.2–14.3 µs per integer cursor query and 14.0–14.2 µs per
UTC cursor query.

For grouped SELECT, run the bucket benchmark on the same generated workload.

```sh
cargo test --locked --release --test shrunk select_bucket_query_benchmark -- --ignored --nocapture
```

It reports timings and block work for aligned 4,096 ms buckets, the first four
of those buckets, and unaligned 1,000 ms buckets with a time and value filter.
It compares with grouping materialized query points and with downsampling for
the aligned case.

For positional parameters, run the same filtered forward limit with SQL
literals, with four bound parameters, and with a previously parsed statement.
The benchmark checks that both forms return the same 25 points and decode the
same number of blocks. It also measures parsing separately from the scan.

```sh
cargo test --locked --release --test shrunk select_parameter_query_benchmark -- --ignored --nocapture
```

## Reproducible compression benchmarks

Build in release mode first:

```sh
cargo build --release
```

Then run the benchmark commands:

```sh
./target/release/shrunk codec-bench --points 1000000
./target/release/shrunk segment-bench --points 1000000
```

`codec-bench` reports bits/point and encode/decode cost for every codec.
`segment-bench` is the WZS-style segmentation prototype; it compares variance
segments against fixed blocks of the same average length.

For end-to-end numbers, including ingest, save, snapshot open, a full scan, and
queries:

```sh
./target/release/shrunk bench --points 1000000 --pattern cpu
```

Patterns are `cpu`, `counter`, `constant`, `noise`, `saw`, and `oscillating`.
Timings vary by a few percent between runs; record the command and the hardware
when you publish results. Measured results and the research verdicts behind
each codec are in [COMPRESSION.md](COMPRESSION.md).

### Snapshot workload lab

The release example measures a fresh, single-series snapshot for each workload.
Build it once and run each workload in its own process to measure peak RSS per
workload.

```sh
cargo build --release --locked --example workload_lab
for workload in decimal counter irregular oscillating noise; do
  TMPDIR=/tmp target/release/examples/workload_lab "$workload" 1000000 5
done
```

| Workload | Values | Timestamp spacing |
|---|---|---|
| `decimal` | Slowly varying temperature with two decimal places and small changes in the last digit | 1 second |
| `counter` | Consecutive even integers | 1 second |
| `irregular` | Same values as `decimal` | Seeded 750–1,250 ms gaps, plus 30 seconds every 47 gaps |
| `oscillating` | Alternating signs with a slowly varying sinusoidal amplitude | 1 second |
| `noise` | Seeded pseudo-random values from 0 to 100 | 1 second |

The synthetic generators live in [examples/support/workloads.rs](../examples/support/workloads.rs)
and [src/gen.rs](../src/gen.rs) under the project's GPL-3.0-or-later license.
Their start timestamp is 1,700,000,000,000 ms. The irregular gaps and noise
use fixed seeds. The oscillating workload uses the platform's sine function.

Use `--csv` for a real trace. The example accepts unquoted `timestamp,value`
records with strictly increasing integer millisecond timestamps and `f64`
values. A `timestamp,value` header is optional. This command runs the licensed
[Beijing PM2.5 fixture](#real-sensor-benchmark).

```sh
(
  set -eu
  dir=$(mktemp -d)
  trap 'rm -rf -- "$dir"' EXIT
  printf 'Workload files: %s\n' "$dir" >&2
  gzip -dc tests/fixtures/beijing-pm25-2010.csv.gz > "$dir/air.csv"
  SHRUNK_WORKLOAD_SCRATCH_DIR="$dir" target/release/examples/workload_lab --csv "$dir/air.csv" 5
)
```

For private traces, use a temporary directory accessible only to your account.
The command above puts the extracted CSV and scratch snapshots in the printed
directory. After the process stops, check that directory and remove it if it
remains. A direct run reports a cleanup failure and the remaining path before
returning an error. On Unix, the benchmark uses `/usr/bin/id -u` to verify that its
resolved temporary directory and its ancestors are owned by you or root.
It also accepts the reported filesystem-root owner for `/` and `/tmp` in
UID-remapped environments, assuming those paths are controlled by the host
administrator. Shared writable ancestors must have the sticky bit.

Set `SHRUNK_WORKLOAD_SCRATCH_DIR` to choose an existing directory for scratch
files. On non-Unix platforms this is required for CSV runs. Before running a
private trace on those platforms, verify that the directory's permissions and
inherited permissions restrict access to your account. The benchmark relies
on those permissions to protect the scratch snapshots.

The CSV report gives the full logical file length and bytes per point, including
the block headers, checksums, and database and series metadata. It also reports
payload, block overhead, and file overhead in bytes. `encode_ns_per_point`
includes `Db::write_many` in batches of 65,536 and the final `Db::flush`.
`decode_ns_per_point` measures a full-range `Db::query` against the reopened
file, including payload reads, decoding, and result allocation. The timed
range query uses the middle 1% of samples (rounded down, minimum one), with
inclusive timestamp bounds. The report includes the number of blocks that
range decoded. Both query results are checked bit for bit after timing.

Time columns are medians across fresh builds. Save latency includes the file
and directory syncs. Open latency includes snapshot validation, which warms
the page cache before the full scan and range query. The peak RSS is read from
Linux's `VmHWM` for the whole process, including input and query result vectors,
and is reported as `NA` if unavailable. Change `TMPDIR` to measure on a different
filesystem and record the hardware, operating system, Rust version, release
profile, and commands when sharing timings.

#### Recorded run

Measured on Linux Mint 22.3 (Linux 7.0.0-44, x86_64) with an Intel Core i5-8265U
(4 cores, 8 logical CPUs), 7.6 GiB RAM, and `/tmp` on an ext4 filesystem on a
rotational drive. The example at `bf6979c` was built with rustc 1.99.1
(`58cf8f9c3`) and the repository's release settings (`opt-level=3`, LTO, one
codegen unit, `panic=abort`). The synthetic runs used the commands above with
`65536 3` as the final arguments. The Beijing run used all 8,091 readings and
`3` as the final argument. The benchmark shared the host with durability tests,
and observed median save latencies ranged from 1.07 to 1.25 s.

| Workload | Points | Snapshot bytes | Bytes/point | Encode ns/point | Decode ns/point | Range µs | Range blocks | Peak RSS KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Decimal | 65,536 | 165,077 | 2.5189 | 74.22 | 25.19 | 37.46 | 2 | 4,940 |
| Counter | 65,536 | 21,557 | 0.3289 | 98.33 | 31.98 | 43.24 | 2 | 4,756 |
| Irregular | 65,536 | 328,152 | 5.0072 | 114.71 | 39.76 | 72.43 | 2 | 4,912 |
| Oscillating | 65,536 | 340,286 | 5.1924 | 125.64 | 31.87 | 51.73 | 2 | 5,096 |
| Noise | 65,536 | 480,220 | 7.3276 | 90.45 | 32.39 | 52.48 | 2 | 4,912 |
| Beijing PM2.5 | 8,091 | 11,405 | 1.4096 | 118.95 | 35.59 | 21.56 | 1 | 2,944 |

The synthetic snapshots each contain 64 blocks, with 3,712 bytes of block
overhead and 35 bytes of file and series metadata. Their range queries return
655 points. The Beijing snapshot contains 8 blocks, with 464 bytes of block
overhead and 35 bytes of file and series metadata. Its range query returns 80
points. The lab names its series `samples` and includes all seven name bytes in
the file overhead.

## Real sensor benchmark

The fixture contains all 8,091 available hourly PM2.5 readings (µg/m³) from the
US Embassy in Beijing in 2010. Missing hours are omitted and Beijing local time
(UTC+8) is converted to Unix milliseconds. Adapted from Song Chen's
[Beijing PM2.5 dataset](https://doi.org/10.24432/C5JS49) under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

Measure full snapshot bytes per reading and inspect the blocks decoded for
June 1, Beijing time. Run from the repository root:

```sh
cargo build --release --locked
(
  set -eu
  dir=$(mktemp -d)
  trap 'rm -rf "$dir"' EXIT
  gzip -dc tests/fixtures/beijing-pm25-2010.csv.gz > "$dir/air.csv"
  target/release/shrunk ingest "$dir/air.db" --series pm25 --file "$dir/air.csv"
  awk -v bytes="$(wc -c < "$dir/air.db")" 'END {printf "%.2f bytes/reading\n", bytes / NR}' "$dir/air.csv"
  target/release/shrunk query "$dir/air.db" --series pm25 --from 1275321600000 --to 1275407999999 --explain > /dev/null
)
```

With default settings the snapshot occupies 11,402 bytes (1.41 bytes/reading).
The query decodes one of eight blocks and returns 21 readings.

## See also

- [Architecture.md](Architecture.md): how the codecs and query path work.
- [Info.md](Info.md): CLI and library usage.
- [CONTRIBUTING.md](../CONTRIBUTING.md): the full pull request checklist.
