# Contributing to shrunk

Thanks for helping improve shrunk. This guide covers the development workflow,
the checks we expect before a pull request, and the pull request template used by
this repository.

## Ways to contribute

- Report a bug or a confusing error message.
- Propose a feature or a workload that shrunk handles poorly.
- Improve the codecs, query path, durability, or CLI.
- Add tests, fixtures, or reproducible benchmarks.
- Improve the documentation in `README.md` and `docs/`.
- Share a real sensor or metrics trace that can be added as a benchmark.

For anything larger than a small fix, open an issue first so the approach can be
discussed before you spend time on it. Use the [issue chooser](https://github.com/shrunk-db/shrunk/issues/new/choose)
for bugs, enhancements, and documentation issues. For suspected vulnerabilities,
follow the private reporting steps in the [Security Policy](SECURITY.md).

## Before you start

- Read the [README](README.md) for the high-level idea.
- Follow the [Code of Conduct](CODE_OF_CONDUCT.md) in all project spaces.
- Read [Architecture](docs/Architecture.md) for blocks, codecs, and the query
  path.
- Read [Info](docs/Info.md) for the CLI, the Rust API, and the on-disk format.
- Search existing issues and pull requests to avoid duplicate work.

## Development setup

Prerequisites:

- Rust 1.89 or newer with Cargo (edition 2021), as required by the
  [package manifest](Cargo.toml). Install it from [rustup.rs](https://rustup.rs/).
- No C compiler, database server, or external library is required.

Fork the repository on GitHub, then clone your fork:

```sh
git clone git@github.com:<your-user>/shrunk.git
cd shrunk
git remote add upstream git@github.com:shrunk-db/shrunk.git
git fetch upstream
```

Build, lint, and test:

```sh
cargo build
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets
cargo test --doc
```

Run the demo to see the storage and query behaviour end to end:

```sh
cargo run -- demo
```

## Making changes

### Create a focused branch

Branch from the current upstream `main`:

```sh
git switch -c feat/short-description upstream/main
```

Use a short, descriptive name:

- `feat/...` for a new feature
- `fix/...` for a bug fix
- `perf/...` for a performance change
- `docs/...` for documentation
- `test/...` for tests or fixtures
- `chore/...` for tooling or cleanup

Keep one logical change per branch. Small pull requests are easier to review and
safer to merge.

### Follow the existing style

- Run `cargo fmt` and `cargo clippy` before committing.
- Keep public APIs and error messages consistent with the surrounding code.
- Prefer clear code over clever code. This is a small, readable project.
- Do not add runtime dependencies without discussing it first. The crate is
  intentionally dependency-free.

### Add tests

Every behaviour change needs a test. Prefer a small, deterministic test over a
large fixture. Useful places:

- `src/codec.rs`: codec round trips and gating helpers.
- `src/block.rs`: block construction, metadata validation, codec selection.
- `src/db.rs`: writes, queries, aggregates, format migration, checkpoints.
- `src/wal.rs`: WAL records, replay, truncation.
- `tests/integration.rs`: end-to-end behaviour, corruption, crash recovery.
- `tests/fixtures/`: legacy format fixtures.

For codec changes, also add or update a randomized round-trip case so NaN,
infinities, `-0.0`, and negative timestamps stay covered.

### Preserve compatibility

`cargo test --test spec_contract` is the check. It fails if the core crate gains
a runtime dependency, if `unsafe` is allowed, if a codec ID changes, if format
magic is hardcoded, or if the v1 and v2 fixtures stop opening. Add a new codec
ID instead of changing one. If a public API change is unavoidable, say so in
the pull request.

### Update the documentation

- `README.md` introduces shrunk, its storage and query approach, and its current
  limits.
- `docs/` holds the detail:
  - `docs/Install.md`: build, demo, and first benchmark.
  - `docs/Architecture.md`: blocks, codecs, headers, and the query path.
  - `docs/Info.md`: CLI, Rust API, on-disk format, and WAL.
  - `docs/Testing.md`: test commands, coverage, and benchmarks.
  - `docs/COMPRESSION.md`: measured codec results and research verdicts.
  - `docs/BASELINE.md`: the pre-hardening baseline.

If you add a new doc, link it from the README documentation list. If you move a
section, update every link that points to it.

### Benchmark codec and performance changes

For a change that claims a size or speed win, include reproducible numbers:

```sh
cargo build --release
./target/release/shrunk codec-bench --points 1000000
./target/release/shrunk segment-bench --points 1000000
./target/release/shrunk bench --points 1000000 --pattern <pattern>
```

Record the command, the pattern, the hardware, the build profile, and the
before/after values. Do not claim a win that the checked-in benchmark cannot
reproduce.

## Commit messages

`scripts/check-pr-title.sh` accepts the pull request title. The allowed prefixes
are `feat`, `fix`, `perf`, `docs`, `test`, and `chore`, and the title must be
at most 72 characters. `tests/spec_contract.rs` runs the script on the examples.
Use the body to explain why the change is needed. Reference issues when relevant.

### Developer Certificate of Origin (DCO)

Every non-merge commit in a pull request must be signed off under the
[Developer Certificate of Origin (DCO) 1.1](https://developercertificate.org/).
By adding a `Signed-off-by` line to your commit message, you certify that you
wrote or otherwise have the right to submit the contribution under the project's
open-source license.

Use `-s` / `--signoff` when committing:

```sh
git commit -s -m "feat: short description"
```

For an unsigned tip, use `git commit --amend --no-edit -s`. For earlier
commits, only sign off the whole branch if you can certify every change.
The following commands rewrite history, so coordinate with collaborators first:

```sh
git rebase --force-rebase --signoff upstream/main
git push --force-with-lease
```

CI verifies commit sign-offs automatically via `scripts/check-dco.sh`.

## Pull request process

1. Rebase on the latest upstream `main`.
2. Run the core Rust checks:
   ```sh
   cargo fmt --all --check
   cargo clippy --all-targets --locked -- -D warnings
   RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
   cargo test --all-targets
   cargo test --doc
   cargo build --release
   ```
   Additional checks are defined in the [CI workflows](.github/workflows/).
3. Push your branch to your fork:
   ```sh
   git push -u origin feat/short-description
   ```
4. Open a pull request against `shrunk-db/shrunk:main`.
5. Fill in the repository pull request template (see below). GitHub inserts it
   automatically from `.github/pull_request_template.md`.
6. Link the issue the pull request closes, if there is one.
7. Keep the pull request focused. Move unrelated cleanups to a separate branch.
8. Respond to review comments with code or a short explanation. Re-run the
   checks after every change.

### Pull request template

GitHub inserts `.github/pull_request_template.md`. Fill in every section that
applies. The visuals checkbox is required for a UI, layout, or styling change.
If a pull request is a draft, say so in the title or use GitHub's draft feature.

## Reporting bugs

A good bug report includes:

- The shrunk version, commit hash, or container image identifier.
- Your operating system and architecture, plus Rust version (`rustc --version`)
  and build profile if you built from source.
- The smallest data or command that reproduces the problem.
- What you expected and what happened instead.
- The full error message or panic backtrace.
- Whether the file was written by an older version of shrunk.

If the bug involves corruption, keep a copy of the file and, if possible, add a
minimal failing test in `tests/`. Do not attach private production data; reduce
it to a synthetic fixture first.

## Feature requests

Describe the problem, the proposed change, and any alternatives you considered.
For storage or query changes, include the workload and relevant measurements.
Series count, points per series, value shape, timestamp regularity, query
frequency, file size, and query time can help explain the request.

## Questions

For a question outside the scope of the forms, open a blank issue or start a
discussion if the repository has discussions enabled. For a small clarification
about a pull request, comment on that pull request.

Be respectful and assume good intent. This is a small project maintained in
spare time; reviews may take a few days.
