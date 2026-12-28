<p align="center">
  <img src="assets/logo.svg" alt="shrunk" width="112">
</p>

<h1 align="center">shrunk</h1>

shrunk stores time-stamped numbers in less space and answers questions without
unpacking every reading.

Run it as a persistent HTTP database with Docker after the first image is
published (Linux amd64):

```sh
export SHRUNK_TOKEN="$(openssl rand -hex 32)"
docker pull ghcr.io/shrunk-db/shrunk@sha256:373c87809255ec8b23b9c71660fab7624d06ad039062be0f042f44ca40755314
docker run -d --name shrunk -p 127.0.0.1:8080:8080 \
  -e SHRUNK_TOKEN -v shrunk-data:/data \
  ghcr.io/shrunk-db/shrunk@sha256:373c87809255ec8b23b9c71660fab7624d06ad039062be0f042f44ca40755314
curl -s http://127.0.0.1:8080/v1/series -H "Authorization: Bearer $SHRUNK_TOKEN"
```

The pinned digest is the reviewed release deployment; it is updated deliberately
when a new image is accepted. See [docs/Container.md](docs/Container.md) for
verifying the image and upgrading the digest.

See the [container and HTTP quick start](docs/Container.md) for writes, queries,
deletes, downsampling, rollups, optional retention, Compose, persistence,
backups, and image publication. Public GHCR packages allow
anonymous pulls; a new package must first be made public by its owner.

## The problem, without the jargon

Picture this. A small greenhouse has 100 temperature and humidity sensors. Each
sensor sends a reading every 10 seconds. That is 864,000 readings a day, or 315
million readings a year. Every reading is just a timestamp and a number.

Stored the usual way, that is about 5 GB a year for one greenhouse. Two
greenhouses over five years is 50 GB of tiny numbers. Backups get slower, disks
fill up, and a simple question like "what was the temperature last Tuesday at
2:15?" makes the software walk through millions of readings to find a few
hundred.

The readings themselves are small. The cost of keeping and searching them is
not.

shrunk changes how the readings are stored:

- Readings are grouped into blocks. The default is 1024 readings, about 3 hours
  of data at one reading every 10 seconds.
- Each block uses the smallest encoding among the codecs tried for that block. A
  flat thermostat uses a different codec than a noisy sensor or an oscillating
  waveform.
- Each block gets a label: its time range, its lowest and highest value, how
  many readings it holds, and their sum.
- Queries use labels to skip blocks. Totals come from the labels, so a question
  like "what was the average?" does not need to unpack every reading.

In a recorded demo run on 600,000 synthetic readings from three sensors:

```text
9.2 MiB of raw readings  ->  1.4 MiB stored  (6.5x smaller)

noisy gauge       2.3x smaller
counter          48.7x smaller
constant value  212.0x smaller
```

A 5-minute query read 2 blocks out of 196. The other 194 stayed compressed.

## How a query avoids work

Think of each block as a sealed box of readings with a label on the lid:

```text
box 42
time:   14:00 to 16:49
count:  1024 readings
lowest: 18.2
highest: 24.9
sum:    22,431.7
```

Now ask "did the temperature ever go above 23?"

Any box whose label says `highest: 22.1` cannot contain a match. Leave it
sealed. Only open boxes whose label says the highest value is at least 23.

Ask "what was the average?" Add the sums printed on the labels and divide by
the counts. No box needs to be opened.

That is the whole trick. The compression makes the file smaller. The labels
make the searches smaller.

## Why not just zip the file?

Zip compresses a whole file into one stream. To read one page, you have to
unpack the stream.

shrunk compresses small independent blocks and keeps a label on each one. It
can unpack one block without touching the other 195. A zip file answers "what is
on page 400?" by unpacking everything up to page 400. shrunk answers by reading
the label on the box.

## What shrunk is not

- It is not a cloud service. It runs in one local process; durable writes use a
  snapshot file and a write-ahead log.
- It is not a replacement for Prometheus, InfluxDB, or TimescaleDB. There is no
  replication, clustering, or SQL.
- It is a small project meant to be read, run, and extended.

## Documentation

- [Website](https://shrunk-db.vercel.app): a short tour of the block format.
- [Install and first run](docs/Install.md): build, run the demo, and benchmark.
- [Container and HTTP service](docs/Container.md): Docker, durable storage,
  authenticated API, and publishing images.
- [Architecture](docs/Architecture.md): blocks, codecs, headers, and the query
  path.
- [Lossless XOR history experiment](docs/HISTORY_CODEC.md) compares bucketed
  and recent-history XOR coding.
- [CLI, library, and on-disk format](docs/Info.md): commands, the Rust API, the
  v3 file layout, and the write-ahead log.
- [SELECT query language](docs/Select.md) covers projections, filters, ordering and aggregates.
- [Testing and benchmarks](docs/Testing.md): test commands, coverage, and
  reproducible compression benchmarks.
- [Incremental checkpoint design](docs/research/incremental-checkpoints.md)
  covers write amplification, recovery, and format trade-offs.
- [Decimal frame-of-reference experiment](docs/research/decimal-for.md) measures
  an ALP-inspired codec on synthetic and Beijing PM2.5 data.
- [Compression notes](docs/COMPRESSION.md): measured codec results, research
  verdicts, and trade-offs.
- [Predictor sampling experiment](docs/research/predictor-sampling.md) measures
  admission policies against exhaustive selection.
- [Pre-hardening baseline](docs/BASELINE.md): the numbers this work started
  from.
- [Decimal erasure experiment](docs/research/erasure-xor.md) measures
  Elf-inspired mantissa erasure before XOR coding.

## Community

- [Code of Conduct](CODE_OF_CONDUCT.md) for community standards and reporting
  conduct concerns.
- [Security Policy](SECURITY.md) for privately reporting vulnerabilities.
- [Issue templates](https://github.com/shrunk-db/shrunk/issues/new/choose) for
  bugs, enhancements, and documentation issues.
- [Contributing](CONTRIBUTING.md) for development setup and the pull request process.

## Limits

- Durable writes use one writer per database. An exclusive WAL lock rejects a
  second writer, and atomic write batches cover one series at a time.
- Checkpoints rewrite the full snapshot. Durable deletes, retention that removes
  data, and rollup creation can rewrite it twice.
- `open` reads and validates a v3 snapshot one block at a time. The block index
  stays in memory, and queries read compressed payloads from disk as needed.
  Each v3 snapshot is limited to one million blocks and 64 GiB.
- Queries and aggregates operate on one series at a time, with at most one
  value comparison per request.
- Materialized rollups capture the source at creation time. Reflecting later
  source changes requires rebuilding the rollup.
- Compression depends on the data. Each v3 block belongs to one series and adds
  58 bytes of metadata and checksums, so small series can occupy more space than
  raw points.

## License

shrunk is available under the [MIT License](LICENSE). You can use, modify, and
redistribute it in open source or commercial products. Include the copyright
and permission notices in all copies or substantial portions of the software.

For earlier versions, check the license included with that revision. Third-party
dependencies keep their own licenses. The
[Beijing PM2.5 benchmark data](docs/Testing.md#real-sensor-benchmark) remains
under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
