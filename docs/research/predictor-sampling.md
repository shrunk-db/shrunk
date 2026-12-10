# Predictor sampling experiment

Keep the current 128-point prefix gate. A better sample caught substantial
predictor wins on some synthetic workloads. Neither real trace had a smaller
predictor encoding, and the synthetic gains depended on the sampling location
and block size. The experiment uses the existing codecs and v3 writer.

## Policies

The production gate compares Predictor with greedy Gorilla-RLE on a contiguous
prefix and admits Predictor only if its sample payload is strictly smaller.
Full-block Gorilla-RLE still uses the production window optimizer. Each sample
starts with empty predictor tables. Sampled policies use the same eight-point
minimum. All policies share the full-block candidate order and strict size
comparison.

| Policy | Admission rule |
| --- | --- |
| `current` | First 128 points |
| `head32`, `head64`, `head256`, `head512` | First 32, 64, 256, or 512 points, capped at the block length |
| `middle128` | Centered window of up to 128 points |
| `split64` | First 64 or last 64 wins, with the second sample skipped after acceptance |
| `retry128` | First 128 or last 128 wins, with the second sample skipped after acceptance |
| `margin2` | First 128 admits Predictor if its sample is at most 2% larger than greedy Gorilla-RLE |
| `always` | Run Predictor on every block with the Dolphin and RLE gates active |
| `exhaustive` | Run every applicable encoder, with Raw as fallback |

Below 128 and 256 points respectively, `split64` and `retry128` use the current
gate. The comparison with `always` attributes losses to predictor sampling.
Comparing `always` with `exhaustive` measures any remaining loss to the other
gates. A miss requires strictly fewer bytes.

## Reproduce

Run the opt-in test in release mode. The default is 65,536 points per synthetic
workload, 1,024 points per block, and nine timed repetitions after a warm-up.
Policy order rotates. Set `SHRUNK_SAMPLING_POINTS`, `SHRUNK_SAMPLING_BLOCK`, or
`SHRUNK_SAMPLING_REPEATS` to override the defaults. Set
`SHRUNK_SAMPLING_WORKLOAD` to run an individual workload.

```sh
cargo test --release --locked --lib predictor_sampling -- --ignored --nocapture

SHRUNK_SAMPLING_WORKLOAD=mixed SHRUNK_SAMPLING_BLOCK=4096 \
  cargo test --release --locked --lib predictor_sampling -- --ignored --nocapture

(
  set -eu
  dir=$(mktemp -d)
  trap 'rm -rf -- "$dir"' EXIT
  for fixture in beijing-pm25-2010 tucson-air-temperature-2018; do
    gzip -dc "tests/fixtures/$fixture.csv.gz" > "$dir/trace.csv"
    SHRUNK_SAMPLING_WORKLOAD="$fixture" SHRUNK_SAMPLING_CSV="$dir/trace.csv" \
      SHRUNK_SAMPLING_REPEATS=21 \
      cargo test --release --locked --lib predictor_sampling -- --ignored --nocapture
  done
)
```

The CSV reader accepts `timestamp,value` rows with strictly increasing integer
millisecond timestamps and an optional header. Encoding includes complete block
construction and metadata scans. Decoding runs a full query over the selected
in-memory blocks, including result allocation. Each query is compared bit for
bit with its input outside the timed interval. The benchmark counts block-record
bytes, including the header and checksum, and uses the actual v3 serializer to
count full snapshot bytes, including 35 bytes of file and series metadata.
These timings measure the codec path and in-memory query. Ingest validation,
WAL, file reads, snapshot open, and sync latency are outside the timed intervals.

The decimal workload is a two-decimal triangular temperature signal with
variation in the last digit. The irregular workload uses the same values with
seeded timestamp jitter and periodic gaps. Mixed alternates runs of noise and
an even-integer ramp in both orders. Transitions occur at several offsets within
the default-sized blocks, and the same stream is used when reblocking. The
remaining patterns use the [repository generators](../../src/gen.rs).

The Beijing fixture contains hourly PM2.5 readings with missing observations
omitted. The Tucson fixture contains 8,756 valid hourly average air
temperatures from NOAA's 2018 USCRN Tucson 11 W station file. It retains the
reported decimal values, converts the UTC interval-end fields to Unix
milliseconds, and omits the four missing-value sentinels. The uncompressed
CSV's SHA-256 is
`54401047bee371afb93b1394871f800ec7756786c8017f7ee2fcc21e430ab631`.
The source station file's SHA-256 is
`897023d941e1ab4bc46e77026155b8359406803eaf1f75296350356a76cb2aa8`.
[Beijing provenance](../Testing.md#real-sensor-benchmark),
[Tucson station file](https://www.ncei.noaa.gov/pub/data/uscrn/products/hourly02/2018/CRNH0203-2018-AZ_Tucson_11_W.txt),
[NOAA field definitions](https://www.ncei.noaa.gov/pub/data/uscrn/products/hourly02/README.txt),
[USCRN dataset and CC0 license](https://catalog.data.gov/dataset/united-states-climate-reference-network-uscrn-quality-controlled-datasets),
[Diamond et al. (2013)](https://doi.org/10.1175/BAMS-D-12-00170.1).

## Results at 1,024 points per block

Measurements use Linux 7.0.0 on an Intel Core i5-8265U, rustc 1.99.1, and the
repository release profile. The benchmark was pinned to logical CPU 6 with
`taskset` on a shared host. Use the timing medians as workload-specific
comparisons.

| Workload | Blocks | Current predictor admissions / selections | Current predictor misses | Current record / snapshot bytes | Always record / snapshot bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Decimal | 64 | 38 / 38 | 26 | 165,042 / 165,077 | 109,779 / 109,814 |
| Irregular | 64 | 38 / 38 | 26 | 328,117 / 328,152 | 293,353 / 293,388 |
| Counter | 64 | 64 / 64 | 0 | 21,522 / 21,557 | 21,522 / 21,557 |
| Constant | 64 | 0 / 0 | 0 | 4,928 / 4,963 | 4,928 / 4,963 |
| CPU | 64 | 1 / 0 | 0 | 438,736 / 438,771 | 438,736 / 438,771 |
| Saw | 64 | 64 / 64 | 0 | 237,923 / 237,958 | 237,923 / 237,958 |
| Oscillating | 64 | 64 / 64 | 0 | 340,251 / 340,286 | 340,251 / 340,286 |
| Noise | 64 | 1 / 0 | 0 | 480,185 / 480,220 | 480,185 / 480,220 |
| Mixed | 64 | 39 / 28 | 16 | 261,883 / 261,918 | 254,733 / 254,768 |
| Beijing PM2.5 | 8 | 0 / 0 | 0 | 11,370 / 11,405 | 11,370 / 11,405 |
| Tucson air temperature | 9 | 2 / 0 | 0 | 54,370 / 54,405 | 54,370 / 54,405 |

Exhaustive selection gives the same byte counts as always admitting Predictor
on every measured workload. The table below gives the missed block count and
bytes left above the exhaustive result for each policy. The eight other
workloads had zero misses for every policy at this block size.

| Policy | Decimal blocks / bytes | Irregular blocks / bytes | Mixed blocks / bytes |
| --- | ---: | ---: | ---: |
| `current` | 26 / 55,263 | 26 / 34,764 | 16 / 7,150 |
| `head32` | 32 / 68,814 | 32 / 43,385 | 24 / 12,890 |
| `head64` | 30 / 64,302 | 30 / 40,511 | 20 / 9,911 |
| `head256` | 20 / 40,979 | 20 / 25,436 | 12 / 4,537 |
| `head512` | 7 / 11,993 | 7 / 6,334 | 4 / 705 |
| `middle128` | 24 / 37,307 | 24 / 16,926 | 12 / 1,768 |
| `split64` | 17 / 38,409 | 17 / 24,627 | 0 / 0 |
| `retry128` | 10 / 22,599 | 10 / 14,437 | 0 / 0 |
| `margin2` | 26 / 55,263 | 26 / 34,764 | 6 / 2,341 |
| `always`, `exhaustive` | 0 / 0 | 0 / 0 | 0 / 0 |

Longer prefixes pick up more predictable points in the decimal series. In the
mixed series, a noisy prefix can reject Predictor even when an integer ramp
dominates the rest of the block. The split policy catches all 16 missed mixed
blocks and admits 64 Predictor trials, of which 44 are selected. The 2% margin
admits 43 of 64 CPU blocks and 40 of 64 noise blocks, with no selections in
either case.

Median encode / decode nanoseconds per point for the most informative policies
are below. Decode differences matter primarily when the selected codecs change.
For identical encodings, the observed differences indicate run-to-run timing
variation.

| Workload | Current | Middle 128 | Split 64 | Head 512 | Always | Exhaustive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Decimal | 127.63 / 22.66 | 122.55 / 21.83 | 125.52 / 23.68 | 161.52 / 25.29 | 126.72 / 23.98 | 146.99 / 24.04 |
| Irregular | 168.85 / 39.17 | 200.64 / 35.64 | 173.71 / 34.25 | 201.94 / 34.88 | 172.60 / 34.91 | 195.59 / 33.87 |
| Counter | 167.80 / 19.27 | 165.18 / 19.75 | 165.45 / 19.91 | 186.06 / 19.49 | 156.99 / 19.91 | 200.52 / 19.59 |
| Constant | 56.86 / 8.70 | 54.50 / 8.32 | 59.15 / 8.37 | 61.29 / 8.52 | 66.68 / 9.01 | 70.62 / 8.79 |
| CPU | 98.61 / 14.27 | 98.65 / 14.27 | 102.42 / 14.47 | 115.99 / 14.56 | 116.75 / 14.18 | 140.07 / 14.32 |
| Saw | 96.90 / 16.48 | 96.61 / 16.47 | 94.60 / 17.00 | 110.44 / 16.49 | 88.32 / 16.38 | 117.11 / 16.50 |
| Oscillating | 139.08 / 19.78 | 136.79 / 19.10 | 134.13 / 19.14 | 154.22 / 19.24 | 128.35 / 19.36 | 138.59 / 20.12 |
| Noise | 107.49 / 16.91 | 96.14 / 16.84 | 100.81 / 16.83 | 115.08 / 16.90 | 117.54 / 17.31 | 144.47 / 17.67 |
| Mixed | 110.11 / 17.28 | 102.99 / 15.86 | 116.73 / 17.13 | 123.66 / 16.48 | 109.64 / 16.94 | 136.36 / 16.68 |
| Beijing PM2.5 | 131.56 / 18.72 | 131.64 / 18.71 | 139.29 / 18.64 | 152.23 / 19.34 | 152.67 / 18.74 | 176.69 / 18.73 |
| Tucson air temperature | 144.64 / 25.41 | 144.22 / 23.90 | 154.40 / 23.88 | 164.27 / 25.85 | 157.81 / 25.04 | 177.39 / 23.51 |

Always trying Predictor avoids sampling work on predictable blocks and costs
more on CPU, noise, and both real traces. The split policy took about 6% more
encode time on mixed, Beijing, and Tucson. The 512-point prefix spent about
26% more encode time on decimal and 20% more on irregular. It still missed
some of the smallest payloads on each.

## Block size and memory

Full snapshot sizes for the same 65,536-point signals at other block sizes
show the effect of changing both the sample fraction and the block alignment.

| Workload | Block points | Current bytes | Middle 128 bytes | Split 64 bytes | Exhaustive bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Decimal | 256 | 129,455 | 125,849 | 123,131 | 123,131 |
| Mixed | 256 | 268,239 | 267,146 | 267,146 | 267,146 |
| Decimal | 4,096 | 155,544 | 170,883 | 113,346 | 105,897 |
| Mixed | 4,096 | 257,067 | 253,351 | 253,351 | 253,351 |

Peak RSS in KiB was measured with one policy and workload per process, using
one warm-up and three timed runs. The synthetic workloads use 1,048,576 points.
Tucson uses all 8,756 readings.

| Workload | Current | Middle 128 | Split 64 | Head 512 | Always | Exhaustive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Decimal | 38,804 | 38,536 | 38,464 | 38,180 | 37,608 | 37,672 |
| Mixed | 40,232 | 40,156 | 40,184 | 40,264 | 40,048 | 40,084 |
| Noise | 43,500 | 43,552 | 43,544 | 43,488 | 43,456 | 43,464 |
| Tucson air temperature | 3,628 | 3,596 | 3,588 | 3,632 | 3,632 | 3,596 |

RSS includes the input and query result vectors, the allocator, and the selected
compressed blocks. The decimal gap tracks the smaller retained payloads when
more Predictor blocks are selected. Every measured sampling policy reuses the
same 64 KiB of predictor tables per active thread. A second sample resets the
same tables and uses a separate pass. Small RSS differences are within the
granularity of this process-level measurement.

```sh
bench=$(cargo test --release --locked --lib --no-run --message-format=json |
  python3 -c 'import json, sys; print([r["executable"] for line in sys.stdin if (r := json.loads(line)).get("executable")][-1])')
SHRUNK_SAMPLING_WORKLOAD=decimal SHRUNK_SAMPLING_POLICY=split64 \
  SHRUNK_SAMPLING_POINTS=1048576 SHRUNK_SAMPLING_REPEATS=3 \
  /usr/bin/time -f 'peak RSS %M KiB' "$bench" \
    --exact db::predictor_sampling_bench::predictor_sampling --ignored --nocapture
```

The synthetic decimal and irregular series share a value generator, and the
mixed series places changes at deterministic offsets. The real inputs span
one station-year each and total 17 default-sized blocks. These measurements
leave open how the policies behave on metrics with resets, changing reporting
rates, and mixed regimes in the field.
