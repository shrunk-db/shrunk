# Incremental checkpoints

V3 checkpoints write and sync a complete replacement snapshot, rename it, sync
the parent directory, reopen and validate the replacement, then truncate and
sync the WAL. A small append can therefore rewrite every historical block.
The fixed-append benchmark measures the bytes and latency of that path, plus
WAL recovery and reads after checkpoint. [Benchmark and results](../Testing.md#checkpoint-cost-after-a-small-append)

## Candidate format

Use a versioned manifest at the canonical database path. The manifest names
an immutable base snapshot and an ordered, bounded list of immutable delta
files. All files live beside the WAL in the same directory. Each manifest
contains a generation, file identifiers and lengths, and a checksum covering
the metadata. Each delta binds itself to its expected parent generation and
records the changed series and the blocks to install with the existing block
framing and checksums. Use private, exclusively created files and validate
internally generated names within a namespace scoped to one database. Reject
symlinks and non-regular files. Check cumulative file sizes and block counts
before publication and bound allocations before reading any payload.

For an append-only checkpoint, track the first changed block for each series.
An append can add many full blocks, and flushing can replace a previously
published short tail. Explicit flushes can change block boundaries before a
checkpoint. Persist the changed suffix and the expected length of the old
prefix. Validate that a suffix replacement preserves every previously
published point bit for bit. Cover new series, empty series, and block-limit
failures. Building a small delta should read only its changed blocks and any
short tails it replaces. A fresh open validates referenced blocks, reconstructs
the per-series index in timestamp order and then replays the WAL. Range queries
keep binary search over this index and access the payloads by file descriptor
and offset. [V3 block and WAL layout](../Info.md#on-disk-format)

Bound delta count, bytes retained and open file descriptors. At the chosen
threshold, write a new base and publish it through the same manifest protocol.
Track ordinary checkpoint cost and compaction cost separately and together.
Each ordinary checkpoint writes changed blocks and a bounded manifest.
Compaction writes the full live data and needs room for both generations.

V3 stores each series' block count before its blocks and places the next series
immediately after them. An in-place append cannot preserve that layout for
arbitrary updated series. Reflinking a v3 file preserves its single-file
interface on supporting filesystems, but editing interleaved series can move
subsequent data and a portable fallback still rewrites it. A single-file
append-only v4 format could preserve snapshot copies as one file. It needs a
new commit-pointer protocol, bounded discovery of the last complete commit
after a torn write, and space reclamation with active readers.

## Publish and recover

Use the existing exclusive WAL writer lock for publication, maintenance and
cleanup. The proposed format also requires a permanent per-database WAL read
lock file beside the WAL. Create it only after a standalone root is durable
and before publishing the first manifest. Keep the lock file's identity
stable for the database's lifetime. Readers open it read-only and take a
shared lock. While holding the WAL writer lock, the writer takes the WAL
read lock exclusively for operations that can shrink or replace the WAL or
overwrite its existing bytes. This includes checkpoint truncation, rollback
and startup recovery. Hold the exclusive lock through the WAL sync attempt.
Ordinary appends at the end can proceed while readers hold the shared lock.

Validate the candidate index and open the new payload descriptors before
publishing. Write and sync every new immutable file and sync the directory
entries, including the WAL read lock file on initial publication, before
replacing the root manifest. Write and sync the manifest temporary file,
rename it over the canonical path, then sync the directory. Truncate and sync
the WAL only after that durability barrier has succeeded.

During normal append checkpoints, replay of an old WAL against a newly
published manifest can skip already installed timestamps because the
checkpoint includes every acknowledged append and preserves existing points.
For delete, retention or rollup, first publish the append checkpoint and
durably drain its WAL. Publish the lifecycle change as a new base in a separate
commit. This order prevents a pre-delete WAL from resurfacing deleted tail
points or an entire deleted series. Compaction with no logical data change can
use the append checkpoint protocol.

| Interruption or failure | Required recovery |
| --- | --- |
| During the initial standalone checkpoint of a WAL-only database | If the root is absent, replay the intact WAL. If the standalone snapshot survived, open it and replay any remaining WAL idempotently. The manifest lock is created only after this checkpoint. |
| Before new manifest files and their directory entries are durable | Open the previous root and replay the intact WAL. Ignore unreferenced staging files. |
| New files durable, manifest incomplete or before rename | Open the previous root and replay the intact WAL. Ignore the manifest temporary file. A legacy root also ignores any WAL read lock left by an interrupted conversion. |
| After root rename, before its directory sync, including a sync error | Either root can survive a crash. Both have durable referenced files and the WAL remains intact. The live writer must require a successful directory barrier before acknowledging more mutations. |
| After the root directory sync, before WAL truncation | Open the new root and replay idempotently from the previous WAL. The writer waits for readers holding the shared WAL read lock before truncating. |
| WAL truncate or sync fails after publication | Open the new root after closing the writer and replay any surviving complete records. The failed writer rejects further mutations. A recovering writer takes the exclusive WAL read lock before changing the surviving WAL. |
| After the WAL sync, while reclaiming obsolete files | The new manifest is authoritative. Old unreferenced files can remain after a failure and be reclaimed on a later writer open. |
| Referenced file missing, truncated or inconsistent with the stable manifest | Return a format or I/O error and preserve all files. Falling back to an older generation could omit acknowledged data after the WAL was drained. |

An absent canonical root with a surviving WAL read lock is a format or I/O
error for readers and writers. Preserve the files. The manifest protocol has
a durable predecessor root by the time that lock is created. With neither
root nor lock, a read-only open returns `NotFound` if the WAL is also absent.
A writer can create a new legacy WAL in this state. If a WAL exists, use the
existing WAL-only open path.

WAL-only read-only open takes its block size from a valid WAL header and
replays the valid record prefix. An empty WAL or a WAL shorter than its
header yields an empty database on read-only open. A writer initializes a
complete header in that case. With a valid header, a read-only open skips
a torn trailing record and writer recovery preserves the torn suffix before
truncating it. A complete invalid header or corruption before a later valid
record returns an error.

If the root exists, detect its format. Reject an unknown or malformed root.
Standalone v1, v2 and v3 snapshots use the existing snapshot and WAL open
path. It works in a read-only directory and ignores a WAL read lock left by
an interrupted conversion. Use the existing root and WAL rechecks for both
legacy paths.

For a manifest root, a read-only open must open the existing WAL read lock
file read-only. A missing or invalid lock file is a format or I/O error.
Take the shared lock and reopen the canonical root under it. If its file
identity changed since format detection, release the lock and retry.
Capture the root identity and generation and the WAL identity and length
(or its absence). Open the referenced files and replay complete records
within that WAL prefix. Hold the shared lock while rechecking the captured
identities. Retry if the root identity or generation changed or if the WAL
appeared, disappeared, was replaced or shrank. The lock prevents truncation
and refill during the read even when the final WAL length would have matched
the captured length. Recheck on open errors as well, so a reader that raced
cleanup can retry against the new root. Release the WAL read lock before
retrying or returning. A returned reader holds all
its payload handles for the lifetime of its view. On Unix, reclaiming files
by unlink keeps open descriptors usable. Confirm lifetime and deletion
behavior on each supported platform before enabling cleanup. Synchronize the
current root directory before a reopened writer deletes anything. An
uncertain rename should leave both generations available for recovery. After
a successful barrier, reclaim only snapshot and delta files in the database's
namespace that the committed manifest does not reference.

## Compatibility and rollout

Perform opt-in conversion offline. Stop legacy writers and let active
readers finish, then keep the database closed to new opens through
publication and WAL drain. For a WAL-only input, run the existing standalone
v3 checkpoint under the writer lock first. Sync the replacement snapshot
and its directory before truncating its WAL. A crash before that barrier
can leave no snapshot, so retain the recoverable WAL until the barrier
succeeds. Continue conversion only after this initial checkpoint succeeds.

Under the writer lock, write a new v3 base from the v1, v2 or v3 snapshot
and its replayed WAL. Stage and sync the base and establish the WAL read
lock once the standalone root is durable. Publish the manifest over the
original path. Once the root is durable, drain and sync the WAL under the
exclusive WAL read lock. If conversion is interrupted, follow the recovery
table before reopening for normal access. An old binary must reject a
published manifest root.

A consistent manifest backup needs the root, every referenced file and the
WAL from one stopped server or one filesystem snapshot. Restore into an
empty directory and establish its WAL read lock before serving readers. A
portable v3 export needs to materialize the whole logical state and have an
explicit API. The [container backup procedure](../Container.md#persistence-and-backups),
[CLI workflow](../Info.md), and browser snapshot reader need a compatibility
decision before enabling manifest storage.

Before coding the format, decide whether the canonical path may become a
manifest, how `save` and v3 export will work, and which filesystems and
platforms support the required sync and reader guarantees. Agree on delta
limits, compaction scheduling and acceptable startup cost. The service
serializes writes and explicit checkpoint requests through one writer, so
measure request stalls during both incremental publication and compaction.

Then build an opt-in prototype and compare against the fixed-append baseline.
Add repeated small checkpoints, multi-series and short-tail appends, compaction
and low disk space. Measure bytes written including each manifest and
amortized compaction, `open` with and without an uncheckpointed WAL, a narrow
historical and recent query, and a full scan across segments. Add deterministic
fault tests at every publish boundary, reader races during reclamation and
WAL truncation, directory alias checks, legacy and WAL-only opens, interrupted
first publication, and backup/restore before offering a default migration.
