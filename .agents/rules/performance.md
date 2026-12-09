# Performance and memory

tapas streams millions of rows through a few hot paths. Be conservative: a change must not make them slower or hungrier without a measured reason.

## Hot paths
Anything that runs per row or per value. Today that's:
- reading: the row loops `mysql_rows` and `postgres_rows`, in each database's `db/<db>/rows.rs`, and `run_query` in `extract/query.rs`;
- batching: `Batcher::push_row`, `Batcher::write` and `Batcher::build_statement` in `extract/batch.rs`, and in `extract/memory.rs` the key memory's `KeyMemory::remember_named` and `KeyMemory::keep_new`, with the `remember`, `identity_hash`, `row_hash` and `KeySet::insert` they call;
- values: `sql::literal`, `sql::insert`, the sanitizer's `Placed::apply` in `sanitize/values.rs`, and the `sql::write_replacement` it calls in `sql/replacement.rs`;
- writing: `write_statements` in `output/file.rs`, the target's writer loop in `output/target.rs`, and the `write` it calls in each database's `db/<db>/session.rs`.

Code that runs once per sampler, query or table is cold by comparison. When a hot function moves or is renamed, update this list in the same PR.

## Rules
- Stream. Never collect a whole result set or table in memory. Keep channels bounded, so a slow writer slows the readers instead of filling memory.
- In hot paths, add no allocation you can avoid. Borrow (`&str`, `&[u8]`) instead of cloning. Size buffers with `with_capacity`, reuse them across iterations (`clear()` instead of a new `Vec`), and write into an existing buffer instead of building temporary `String`s with `format!`.
- Remember only what children need: kept columns and row hashes, never whole rows. Any new per-row state must be justified in the PR, with its cost per row.
- Don't add round trips to a database. Batch them (`IN` chunks, multi-row INSERTs), read each catalog fact (schema, foreign keys, primary keys) once per command, and keep queries using indexes: no functions on filtered columns, no `OFFSET` paging.
- Hold locks briefly: never across an `.await`, a query or a channel send. Make that true by construction: the type that owns the state takes the lock inside methods that aren't `async` and hands out no guard, as `KeyMemory` does.
- Prefer plain data and generics over `dyn`, `Arc`, boxing and extra tasks unless they pay for themselves.
- Structure may cost a branch or a `match` per statement, batch or query, never per row or per value. Give that cost in the PR.
- Move a hot function without changing its body, in a commit of its own. Reshaping it is a separate commit, with its own numbers.
- When a change touches a hot path, measure before and after on a realistic sample, as [`docs/development.md`](../../docs/development.md#benchmark) describes, and put the numbers (CPU time and peak memory) in the PR. If you can't measure, say so and keep the change minimal.
- Measure, don't guess: a claim about cost, in a PR or a doc, comes with a profile or a benchmark. The release binaries are static musl builds for Linux, so measure a change to allocation or threading there, not only on macOS.
- Don't trade correctness for speed. Every reference stays intact and every value round-trips exactly.
