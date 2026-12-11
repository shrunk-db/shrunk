# Querying one series with SELECT

Use `shrunk select` at the command line or `Db::select` in Rust to read a
single series. Each stored point has a signed 64-bit millisecond timestamp and
an IEEE-754 double value. Rows arrive in timestamp order by default.

## Try it

Run this example with a build that includes SELECT. It creates a sample
database in a temporary directory.

```sh
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
printf 'timestamp,value\n-1,10.5\n0,12.25\n1000,8\n' > "$work/input.csv"
shrunk ingest "$work/readings.db" --series 'room A' --file "$work/input.csv"
shrunk select "$work/readings.db" \
  'SELECT value, timestamp FROM "room A" WHERE value >= 10 ORDER BY timestamp DESC LIMIT 2' --csv
```

```csv
value,timestamp
12.25,0
10.5,-1
```

For the average of the two readings at or after time zero:

```sql
SELECT AVG(value) FROM "room A" WHERE timestamp >= 0;
```

The CSV result has header `avg(value)` and value `10.125`. Add `--explain` to
the CLI command to write block counters to stderr while keeping stdout usable
as CSV. Without `--csv`, rows use spaces between columns and omit the header.

## Grammar

```text
SELECT projection FROM series
  [WHERE comparison [AND comparison ...]]
  [ORDER BY timestamp [ASC | DESC]]
  [LIMIT nonnegative_integer] [;]

projection  = * | timestamp | value | timestamp,value | value,timestamp
            | COUNT(*) | SUM(value) | MIN(value) | MAX(value) | AVG(value)
comparison  = timestamp operator signed_integer | value operator finite_number
operator    = = | != | <> | < | <= | > | >=
```

Keywords, columns and function names are ASCII case-insensitive. Series names
are case-sensitive. An unquoted series name starts with an ASCII letter or
underscore and continues with letters, digits, underscores or dots. A dot in
`cpu.load` is part of the name. Use double quotes for other names and double
an embedded quote, as in `"room ""A"""`.

Timestamps are signed integer milliseconds, including negative times. Values
accept decimal and exponent notation. Use `>=` and `<=` together for a closed
interval. Value comparisons use IEEE rules: stored NaNs match only `!=` and
`<>` against a finite literal. Positive and negative zero compare equal.
The parser rejects date strings, NULL, NaN and infinity as predicate literals.

`*` expands to `timestamp,value`. Ordering is available for point projections
and uses the timestamp even when only values are returned. The limit applies
after filtering and ordering. An aggregate yields one row; a positive
aggregate limit retains that row, while zero suppresses it. A missing series
raises an error; an existing series with no matching points has an empty input.

| Aggregate | Empty input | Input containing only NaNs |
| --- | --- | --- |
| `COUNT(*)` | 0 | Number of matching rows |
| `SUM(value)` | NULL | 0 |
| `MIN(value)`, `MAX(value)`, `AVG(value)` | NULL | NULL |

For mixed data the four numeric aggregates ignore NaNs. Infinities still
participate in floating-point arithmetic. The CLI prints a NULL cell as
`null`. A row projection with no matches returns zero rows.

## Rust and HTTP

```rust
use shrunk::{Db, SelectRows};
fn main() -> shrunk::Result<()> {
    let mut db = Db::new();
    db.write("cpu.load", 1000, 0.5)?;
    let result = db.select("SELECT timestamp FROM cpu.load LIMIT 1")?;
    assert!(matches!(result.rows, SelectRows::Timestamp(ts) if ts == [1000]));
    Ok(())
}
```

`SelectRows` preserves column order. Scalar results distinguish a missing
output row (`LIMIT 0`) from a NULL cell. `result.stats` reports skipped,
decoded and metadata-only blocks. SELECT uses the existing query engine's
time bounds, value metadata and whole-block aggregate paths where applicable.

The HTTP service accepts structured JSON at `POST /v1/query` and
`POST /v1/aggregate`. Use the CLI or Rust for SQL text. Bucketed queries,
rollups and writes continue to use the existing interfaces.
See [HTTP endpoints](Container.md) and the [CLI and library reference](Info.md).

One statement and one series are supported. A statement may contain up to
64 KiB of UTF-8 text and 64 comparisons in its WHERE clause. Exceeding
either bound returns a limit error. Unsupported syntax, including
joins, aliases, expressions, OR, GROUP BY, ORDER BY value and multiple
statements, produces an error. SQLite database files and SQL writes are
outside the scope of this query interface.

[GitHub Wiki query guide](https://github.com/shrunk-db/shrunk/wiki/Query-language)
