# Querying one series with SELECT

Use `shrunk select` at the command line or `Db::select` in Rust to read a
single series. Each stored point has a signed 64-bit millisecond timestamp and
an IEEE-754 double value. Rows arrive in timestamp order by default.

## Try it

With `shrunk` on your PATH, run this example in a shell. It creates a sample
database in a temporary directory and removes it when the example finishes.

```sh
(
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
printf 'timestamp,value\n-1,10.5\n0,12.25\n1000,8\n' > "$work/input.csv"
shrunk ingest "$work/readings.db" --series 'room A' --file "$work/input.csv" >/dev/null
shrunk select "$work/readings.db" \
  'SELECT value, timestamp FROM "room A" WHERE value >= 10 ORDER BY timestamp DESC LIMIT 2' --csv
)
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
  [WHERE expression]
  [GROUP BY time_bucket(width) | ORDER BY timestamp [ASC | DESC]]
  [LIMIT row_limit] [;]

projection  = * | timestamp | value | timestamp,value | value,timestamp
            | COUNT(*) | SUM(value) | MIN(value) | MAX(value) | AVG(value)
expression  = term [OR term ...]
term        = atom [AND atom ...]
atom        = comparison | (expression)
comparison  = timestamp operator time_literal | value operator number
time_literal = signed_integer | quoted_utc_timestamp | ?
number      = finite_number | ?
width       = positive_integer | ?
row_limit   = nonnegative_integer | ?
operator    = = | != | <> | < | <= | > | >=
```

Keywords, columns and function names are ASCII case-insensitive. Series names
are case-sensitive. An unquoted series name starts with an ASCII letter or
underscore and continues with letters, digits, underscores or dots. A dot in
`cpu.load` is part of the name. Use double quotes for other names and double
an embedded quote, as in `"room ""A"""`.

Timestamp comparisons accept signed 64-bit Unix milliseconds or single-quoted
UTC timestamps. For example, `'1969-12-31T23:59:59.999Z'` equals `-1`, and
`'1970-01-01T00:00:00Z'` equals `0`. Use `YYYY-MM-DDTHH:MM:SS[.mmm]Z` with
uppercase `T` and `Z`, years 0001 through 9999 and exactly three digits if
a fraction is present. Offsets and leap seconds are rejected. Results always
use integer milliseconds.

Values accept decimal and exponent notation. Use `>=` and `<=` together for a closed
interval. Value comparisons use IEEE rules: stored NaNs match only `!=` and
`<>` against a finite literal. Positive and negative zero compare equal.
The parser rejects date-only strings, NULL, NaN and infinity as predicate literals.

`AND` binds more tightly than `OR`. Use parentheses to apply a filter to
both alternatives. With the sample data, this query returns only timestamp
`1000`. Without the parentheses, timestamp `-1` would also match.

```sql
SELECT timestamp FROM "room A"
WHERE (timestamp < 0 OR timestamp >= 1000) AND value < 10;
```

`*` expands to `timestamp,value`. Ordering is available for point projections
and uses the timestamp even when only values are returned. The limit applies
after filtering and ordering. To [page through points](Info.md#paginating-point-rows),
use a positive limit and resume strictly after the last timestamp (`>` for
ascending order, `<` for descending order). Group any `OR` alternatives in
parentheses before adding the cursor condition with `AND`.

An ungrouped aggregate yields one row unless `LIMIT 0` suppresses it.
A missing series raises an error. An existing series with no matching
points has an empty input.

| Aggregate | Empty input | Input containing only NaNs |
| --- | --- | --- |
| `COUNT(*)` | 0 | Number of matching rows |
| `SUM(value)` | NULL | 0 |
| `MIN(value)`, `MAX(value)`, `AVG(value)` | NULL | NULL |

For mixed data the four numeric aggregates ignore NaNs. Infinities still
participate in floating-point arithmetic. The CLI prints a NULL cell as
`null`. A row projection with no matches returns zero rows.

## Time buckets and parameters

Use `GROUP BY time_bucket(width)` with one aggregate. The width is a positive
integer in milliseconds. Buckets start at multiples of the width relative to
Unix time zero. For example, timestamp `-1` falls in the 1000 ms bucket
starting at `-1000`. Starts below the smallest signed 64-bit timestamp clamp
to that minimum. Each nonempty bucket produces one row in ascending order.
`LIMIT` counts buckets after filtering.

To average the sample readings from time zero onward, run this command
inside the sample shell block after ingestion.

```sh
shrunk select "$work/readings.db" \
  'SELECT AVG(value) FROM "room A" WHERE timestamp >= ? GROUP BY time_bucket(?) LIMIT ?' \
  --params 0,1000,2 --csv
```

```csv
timestamp,avg(value)
0,12.25
1000,8
```

Supply up to 66 numeric parameters in placeholder order. Use integers for
timestamps, widths and limits. Value comparisons accept finite floating-point
numbers or integers converted to `f64`. In Rust, use `Db::select_with_params`
or reuse a `SelectStatement` with the same bound values. See
[Positional parameters](Info.md#positional-parameters) for details.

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
`POST /v1/aggregate`. Use the CLI or Rust for SQL text. Rollups and writes continue to use the existing interfaces.
See [HTTP endpoints](Container.md) and the [CLI and library reference](Info.md).

One statement and one series are supported. A statement may contain up to
64 KiB of UTF-8 text. The WHERE clause allows up to 64 comparisons and
32 levels of nested parentheses. Exceeding any bound returns a limit error.
Unsupported syntax, including joins, aliases, arithmetic expressions,
arbitrary grouping, ORDER BY value and multiple statements, produces an error. SQLite database files and SQL writes are
outside the scope of this query interface.

[GitHub Wiki query guide](https://github.com/shrunk-db/shrunk/wiki/Query-language)
