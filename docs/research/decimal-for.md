# Lossless decimal frame of reference

This benchmark-only prototype follows §3.3 of Afroozeh, Kuffó, and Boncz's
*ALP: Adaptive Lossless floating-Point Compression*. It applies the paper's
integer conversion, frame of reference, and patched exceptions. The scalar
Rust implementation samples one power of ten, uses division to reconstruct
the value, and falls back to verbatim values if the decimal frame would be no
smaller. The paper also describes exponent/factor pairs, vectorized packing, and
a separate mode for full-precision doubles. This original Rust implementation
uses the [MIT License](../../LICENSE).
[ALP paper](https://ir.cwi.nl/pub/33334/33334.pdf)

For each block, at most 32 evenly spaced points rank the 13 powers from 10⁰
through 10¹² by estimated sample frame size. The encoder rounds the scaled
value to the nearest signed `i64` and verifies the decoded IEEE-754 bits before
packing it. The decimal value frame carries a scale byte, a width byte, a
16-bit exception count, a signed 64-bit base, and unsigned offsets at the
selected width. An exception uses a zero offset and stores its 16-bit position
and original 64 value bits. Those entries preserve negative zero, subnormals,
infinities, all NaN payloads, and unrepresentable finite values. The raw frame
carries a one-byte tag and 64 bits per original value.

The benchmark uses Shrunk's existing delta-of-delta RLE timestamp stream.
Tests exercise raw and decimal frames, verify bitwise fidelity and signed
integer limits, and reject truncated payloads, trailing bytes, invalid width
and scale, overflow, invalid exception positions and placeholders, and nonzero
padding. The prototype runs through Cargo's opt-in `research` example.

## Reproduce

Run from the repository root.

```sh
gzip -dc tests/fixtures/beijing-pm25-2010.csv.gz > /tmp/shrunk-beijing-pm25.csv
cargo build --release --locked --features research --example decimal_bench
target/release/examples/decimal_bench \
  --points 100000 --block-size 1024 --repeats 5 --csv /tmp/shrunk-beijing-pm25.csv
cargo fmt --all --check
cargo clippy --locked --all-targets --features research
cargo test --locked --all-targets --features research
```

On Linux, `taskset -pc $$` lists the CPUs available to your shell. To pin the
benchmark, prefix its command with `taskset -c CPU`, replacing `CPU` with one
of those CPU numbers.

The `csv` row uses all 8,091 integer readings from the
[Beijing PM2.5 fixture](../Testing.md#real-sensor-benchmark). The synthetic
decimal and irregular workloads share identical values. Size includes all
timestamp and value payloads. The `selected` row uses
`Block::build` as shipped, including its codec gates and metadata cost during
encoding. The runner checks exact round-trips outside the measured passes.

## Results

Linux Mint 22.3, Intel Core i5-8265U, x86-64, 8 logical CPUs, 7.6 GiB RAM,
rustc 1.99.1, release LTO. Timings are medians of five passes pinned to
logical CPU 4. `ns/point` cells show encode and decode, in that order.

| Workload | Selected bits/point | Best existing single codec bits/point | Decimal FOR bits/point | Selected ns/point | Decimal FOR ns/point |
|---|---:|---|---:|---:|---:|
| Decimal | 19.65 | Predictor 12.93 | 10.18 | 74.7 / 16.0 | 20.4 / 5.1 |
| Counter | 2.17 | Predictor 2.17 | 11.19 | 92.0 / 13.0 | 19.9 / 5.1 |
| Irregular | 39.57 | Predictor 35.35 | 32.61 | 109.2 / 25.7 | 28.8 / 15.1 |
| Oscillating | 41.05 | Predictor 41.05 | 64.10 | 123.4 / 19.9 | 10.2 / 2.0 |
| Noise | 58.14 | Gorilla-RLE 58.14 | 64.10 | 91.7 / 16.8 | 10.6 / 2.2 |
| Beijing PM2.5 | 10.78 | Gorilla-RLE 10.78 | 10.11 | 149.3 / 25.5 | 25.0 / 7.0 |

Decimal FOR used 21.3% fewer payload bytes than the smallest existing
single codec on the synthetic decimal data and 7.8% fewer on the irregular
version. It cut the Beijing payload from 10,906 to 10,228 bytes (6.2%).
The forced Predictor encodes the synthetic decimal data in 16.3 ns/point,
so the decimal encode win over `selected` includes the cost of codec selection.
On counters the existing Predictor remains much smaller. On oscillation and
noise the prototype falls back to verbatim values. Keep this prototype in the
benchmark. Its potential as a persisted candidate depends on a low-cost gate
and measurements on real traces with fractional readings.
