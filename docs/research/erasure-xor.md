# Lossless decimal erasure with XOR coding

This benchmark-only prototype follows Li et al.'s *Elf: Erasing-based Lossless
Floating-Point Compression* idea of clearing low mantissa bits before
XOR coding and reconstructing from decimal precision. This implementation
samples one number of decimal places per block, flags each erased value, and
uses nearest-decimal reconstruction and a Gorilla-style XOR grammar. The
paper uses a per-value significand count, its own restoration rules, and
specialized XOR coding. This original Rust implementation uses the
[MIT License](../../LICENSE). [Elf paper](https://www.vldb.org/pvldb/vol16/p1763-li.pdf)

For a normal finite binary64 value with exponent `e`, clearing `k` low
mantissa bits changes the magnitude by less than `2^(e−52+k)`. The prototype
limits that step to at most half a decimal unit. It rounds the erased value
to the chosen decimal precision and only flags the transform if the
restored bits match the original bits exactly. Untransformed values keep
all original bits and participate in the same consecutive XOR stream. The
encoder chooses the smallest actual value payload among the attempted
transformed stream, the plain XOR stream, and verbatim values. The
`xor-window` row uses the same grammar and raw fallback with erasure omitted.

A byte tag identifies raw values, the untransformed XOR stream, or a decimal
precision. An erasure stream includes one tag bit per point for restoration.
The first binary64 payload uses 64 bits, followed by tagged XOR residuals
that encode zero, reuse a window, or record a new leading-zero count and
width. The timestamp stream uses Shrunk's existing delta-of-delta RLE codec.
Tests cover erased and untransformed points in a single payload, signed zero,
NaN payloads, infinities, subnormals, arbitrary float bits, truncation,
invalid XOR windows and restorations, trailing bytes, and padding.

## Reproduce

Run from the repository root.

```sh
gzip -dc tests/fixtures/beijing-pm25-2010.csv.gz > /tmp/shrunk-beijing-pm25.csv
cargo build --release --locked --features research --example erasure_bench
target/release/examples/erasure_bench \
  --points 100000 --block-size 1024 --repeats 5 --csv /tmp/shrunk-beijing-pm25.csv
cargo fmt --all --check
cargo clippy --locked --all-targets --features research
cargo test --locked --all-targets --features research
```

On Linux, `taskset -pc $$` lists the CPUs available to your shell. To pin the
benchmark, prefix its command with `taskset -c CPU`, replacing `CPU` with one
of those CPU numbers.

The `csv` row uses the 8,091-point [Beijing PM2.5 fixture](../Testing.md#real-sensor-benchmark).
The synthetic decimal and irregular workloads share identical values. Size
includes the timestamp and value payloads. The `selected` row uses
`Block::build`, including its normal selection and metadata work. The runner
checks exact round-trips outside the measured passes.

The `Decimal FOR` column uses the companion ALP-inspired benchmark with the
same workload generator, settings, and timestamp encoding. Run these commands
from the root of a checkout of the linked revision using the decompressed
fixture above. [Companion benchmark at `baec229`](https://github.com/Roonil03/shrunk/blob/baec229e69958901b009ffd04e60643e1bc7eb5e/examples/decimal_bench.rs)

```sh
cargo build --release --locked --features research --example decimal_bench
target/release/examples/decimal_bench \
  --points 100000 --block-size 1024 --repeats 5 --csv /tmp/shrunk-beijing-pm25.csv
```

## Results

Linux Mint 22.3, Intel Core i5-8265U, x86-64, 8 logical CPUs, 7.6 GiB RAM,
rustc 1.99.1, release LTO. Timings are medians of five passes pinned to
logical CPU 4. `ns/point` cells show encode and decode, in that order.

| Workload | Selected bits/point | Best existing single codec bits/point | XOR window bits/point | Decimal FOR bits/point | Erasure XOR bits/point | XOR window ns/point | Erasure XOR ns/point |
|---|---:|---|---:|---:|---:|---:|---:|
| Decimal | 19.65 | Predictor 12.93 | 29.29 | 10.18 | 8.63 | 11.2 / 6.7 | 30.0 / 15.9 |
| Counter | 2.17 | Predictor 2.17 | 11.26 | 11.19 | 11.26 | 17.3 / 9.4 | 17.8 / 9.5 |
| Irregular | 39.57 | Predictor 35.35 | 51.71 | 32.61 | 31.05 | 20.1 / 16.3 | 38.0 / 24.4 |
| Oscillating | 41.05 | Predictor 41.05 | 64.10 | 64.10 | 64.10 | 17.3 / 2.1 | 23.3 / 2.0 |
| Noise | 58.14 | Gorilla-RLE 58.14 | 58.73 | 64.10 | 58.73 | 18.1 / 15.8 | 26.1 / 15.6 |
| Beijing PM2.5 | 10.78 | Gorilla-RLE 10.78 | 11.70 | 10.11 | 11.70 | 17.9 / 11.6 | 19.1 / 11.8 |

Erasure XOR used 33.3% fewer payload bytes than the smallest existing single
codec on the synthetic decimal stream and 12.2% fewer on the irregular one.
The ALP-inspired prototype encoded and decoded both faster (20.4 / 5.1 and
28.8 / 15.1 ns/point respectively) and had the smallest Beijing payload.
The integer-valued Beijing trace already has long runs of low zero bits,
so erasure fell back to the same payload as the plain XOR comparison.
Keep erasure in the benchmark until measurements on real traces with
fractional readings establish when the extra encoding and decoding work
pays off.
