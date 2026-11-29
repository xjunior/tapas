# How it works

Take 1,000 orders. Now ask: which users placed them? Which line items belong to them? Which country is each user in?
Each answer is a row you only know you need once you have the one before it.

`LIMIT 1000` can't answer it. It cuts each table on its own, so orders point at users who got cut. tapas does it the
other way round: it **starts from the rows you asked for and follows the references until nothing is left dangling.**

## deps and of: up and down the reference

Two words in your YAML decide which way tapas walks a reference like `orders.user_id → users.id`.

```yaml
- table: orders
  limit: { since: created_at }
  deps:
    user_id: users.id        # up: every order brings the user who placed it

- table: line_items
  of:
    order_id: orders.id      # down: only the items of those orders
```

```
   users          ◄── deps ──  orders  ── of ──►  line_items
   (parents)                                       (children)
```

Rule of thumb: **`deps` keeps the sample whole, `of` keeps it small.** Parents get `deps`, children get `of`. More
examples, and the mistakes to avoid, are in [`of` and `deps`](configuration.md#which-one-do-i-use).

## One sample, in four steps

Here is the config from the [quick start](../README.md#quick-start), drawn as what tapas sees. tapas *follows* a
table when it needs that table's rows to know what to ask for, so the arrow points from the table read first to the
table that follows it:

```
                     ┌──► users        "who placed them?"  (deps, plus every admin)
   orders ───────────┤
   (within --since)  └──► line_items   "their items"       (of)

   countries           taken whole, so no user needs to ask for their country
```

1. **Plan.** It reads your YAML and the source's foreign keys, turns every `deps` and `of` into an arrow, and works
   out an order. `--plan` stops here and prints the queries.
2. **Extract.** It runs each table's query once the tables it follows are done. Orders go first, then `users` and
   `line_items` run side by side.
3. **Remember.** It keeps only what children will need: the `id`s, not the rows. `users` asks for
   `id IN (<the user_ids we saw>)`.
4. **Write.** Rows stream out as `INSERT`s to a file or a target database.

No step holds a table in memory.

## The topology

```
 tapas.yml ──┐
 --since ────┼─►  config ─► plan ─► extract ──────────────────────► output
 foreign keys┘                       │  ▲                          (own thread)
                                     │  │ rows, as SQL literals       │
                                     ▼  │                             ▼
                              ┌─────────┴─────────┐           ┌─────────────┐
                              │ source (read-only │           │ sample.sql  │
                              │ connection pool)  │           │     or      │
                              └───────────────────┘           │ target DB   │
                                                              └─────────────┘
```

- **The plan is pure.** `config`, `plan` and `sql` do no I/O, so `--plan` is free and every query is testable as text.
- **Extraction is parallel.** Independent tables, samplers and `--chunk-size` chunks run at once over the pool.
- **Backpressure is built in.** The writer sits behind a bounded channel. A slow disk or target slows the queries down
  instead of filling memory.
- **Nothing is kept unless the run worked.** A failed or interrupted run leaves no half-sample behind: see
  [The output](cli.md#the-output).

## Tricks worth knowing

**Full tables need no values.** A table is *full* when a sampler takes every row, with no `where` and no window. Its
children then need no list of ids: `of` becomes `column IS NOT NULL`. One exception: `deps` from a full child. Say every
car is taken, and `owners` is not. Cars point at only some owners, so `owners` is asked for `id IN (<the cars' owner_ids>)`.

**Long lists are chunked.** A long list of ids becomes several `IN (...)` queries of `--chunk-size`, run in parallel.

**No double asking.** When two children point at the same parent rows, the second query leaves out the values the
first already asked for. Two children, one query.

**Cycles run in rounds.** `employees.manager_id → employees.id` has no "first". tapas seeds the cycle, then repeats
the queries that follow it, each time with only the values found since last round. When a round writes nothing new, the
cycle is closed.

## Safe by construction

- **No row twice.** Where a table can get the same row from two places, each row is hashed (128-bit xxh3) and dropped
  if the table already has it. A table with a single sampler, outside a cycle, can't, and skips the hash.
- **Fakes that still join.** A fake's seed is the original value, lowercased, mixed with the run's seed. The same email
  becomes the same fake in every table, so what matched still matches.
- **Sanitizing happens last.** Duplicates and kept values come from the original values, so a reference never breaks
  because a column was masked.

The rest of this page is the detail, for people changing tapas.

## Under the hood

### Pieces

| Module | Role |
| --- | --- |
| `config` | Loads the YAML files, expands globs, and labels each sampler with where it came from. |
| `since` | Parses `--since` and turns a `limit`'s `since` into a SQL condition. |
| `plan` | Validates the samplers, turns `deps` into samplers, finds cycles, and orders the tables. |
| `sql` | Builds the queries, the `INSERT`s and the file's first and last lines, and writes values as literals. What differs between databases lives in one place per dialect (`sql/mysql.rs`, `sql/postgres.rs`), behind the `Syntax` trait. |
| `sanitize` | Works out what each table's sanitize rules do to its columns, and rewrites rows to match. |
| `fake` | Makes fake values from a seed. |
| `extract` | Runs the plan: schedules samplers, batches the rows a source streams, and keeps the values children need. It doesn't know which database it reads. |
| `source` | Opens the source's read-only connections, streams a query's rows as SQL literals, and reads the columns the sanitize rules cover and the foreign keys. Each driver's way of reading lives here. |
| `postgres` | Connects to Postgres, over TLS when the server offers it, and pools the source's connections. |
| `heartbeat` | Tracks what is in flight and prints a line about it every minute. |
| `output` | Writes the sample: a SQL file on its own thread, or a target database in one transaction. |
| `progress` | Counts, per sampler, the queries finished and the rows returned and written, for a display to read. |
| `tui` | The `--tui` screen: draws a snapshot of the progress and handles the keys. |
| `run` | Picks MySQL or Postgres from the URLs, refuses a target of another kind, and wires the source, the plan, the extraction and the output together. |

### From config to plan

1. `--since` stays in the plan; the configured samplers aren't changed. A sampler whose `limit` has a `since` gets
   the condition when its queries are built, and doesn't count as taking every row when `--since` is a span. A
   sampler with no `limit` and no `of` takes no rows, so it never runs; its `deps` still count.
2. Each `deps` reference, `table.column → parent.column`, becomes one extra sampler on the parent:
   `of: { parent.column: table.column }`. A reference over several columns stays one reference. A parent that already takes every row gets none.
   Unless `--disable-foreign-keys` or `foreign_keys: false` says no, `run::foreign_keys` first reads the source's foreign keys in one query. The plan starts
   from the tables the samplers and their `deps` name, adds the keys of each, and follows them to their parents until
   nothing new turns up. A key becomes a reference like a `deps` entry, unless a `deps` entry says the same.
3. Each `of` adds an edge from the parent table to the child. A named sampler stands for its table.
4. Tarjan's algorithm groups the tables into strongly connected components. A component with several tables, or one
   table that follows itself, is a cycle.
5. Every table remembers the columns its children follow (`keep`), and named samplers do the same for their own rows. A composite key is remembered as one tuple of literals, `(1, 2)`, which goes into `(a, b) IN (...)` as it is. A key with a NULL part isn't remembered.

A table is **full** when one of its samplers takes every row. An `of` on a full table needs no values: it becomes
`column IS NOT NULL`. The samplers that `deps` and foreign keys add are the exception. They read the child's values, and a
full child points at only some of its parent's rows, so `owners` is queried with `id IN (<cars.owner_id>)`, not `id IS NOT NULL`.
The child's values are kept for that, at the cost of one entry per distinct value.

### Running

- A sampler outside a cycle starts as soon as every table it follows is done. A table is done when all its samplers
  are, and a table with none is done from the start.
- A cycle starts as one unit once every table outside it that it follows is done.
- Within a sampler, long value lists are split into chunks of `--chunk-size`. Several `of` lists become every
  combination of their chunks, so no row comes back from two queries.
- Chunks run in parallel, except for a sampler with a row cap (`limit: 100`), which runs them one after another until it has enough.
- A sampler that is only `of` one parent, with no `where`, `limit` or name, leaves out the values an earlier query
  already asked its table for in that column. Two children that point at the same parent rows cost one query, not two.
  tapas keeps one entry per distinct value asked, which is at most the values children keep.
- Rows stream into batches. A batch drops rows the table already has, keeps the values children need, replaces
  sanitized values, and goes to the writer as one `INSERT`.

The log has a heartbeat (`heartbeat`): every 60 seconds a task prints what still runs, as
[the command line](cli.md#heartbeat) shows. `Progress` holds the samplers and cycles in flight, a count of queries
and a count of rows written. A guard registers each sampler, cycle and query, and removes it when it ends, however it
ends. Rows are added once per batch, never per row, and the lock on the list is never held across an `.await`. The
task is dropped, and so stops, when the extraction ends.

Duplicates are found by hashing each row with 128-bit xxh3. Tables with a single sampler, outside any cycle, skip that.

### Cycles

A cycle runs in two steps.

1. **Seeds.** Samplers that don't follow anything inside the cycle run once.
2. **Rounds.** The other samplers run again and again. A sampler that follows one table of its cycle only receives the
   values found since its previous round; one that follows several receives all of them, since a new row can come from
   any combination. The cycle ends when a round writes no new rows.

Values are kept in the order they were found, so "new since the previous round" is a slice. Every table in a cycle
drops duplicates, since rounds can find the same row twice.

### Named samplers

A named sampler keeps the values of its own rows, separately from its table. They're recorded before duplicates are
dropped, so a row another sampler already wrote still counts as this sampler's.

### Sanitizing

Before the output opens, `run` reads the columns of the tables that rules cover from `information_schema`, in one
query. `Sanitizer::try_new` picks each column's rule and checks it against the column and against
`Plan::references`. Each query then maps those columns to positions once (`Sanitizer::place`). Per row, only the
sanitized values are rewritten, each in the buffer that held its literal.

Duplicates and kept values are worked out before sanitizing, from the original values. A fake's seed is
`xxh3_128(original value, lowercased)`, seeded by the run's seed mixed with the fake's name. The table and column
aren't part of it, which is what makes the same value's fake the same everywhere.

### Progress

`progress` keeps a few atomic counters per sampler: its state, its queries and how many finished, its cycle round,
and the rows it returned and wrote. `extract` adds to them once per query and per batch, never per row, with relaxed
atomic adds that take no lock. Without `--tui` there is no board, so a run pays one branch per query and batch.

The screen runs on its own thread, redraws every 100 ms from a snapshot of the counters, and can't hold up the
extraction. Everything it shows comes from queries tapas runs anyway, so it adds none to the source. That is also why it
shows query counts, not row percentages: a row total would take a `COUNT(*)` per query. See
[`--tui`](cli.md#--tui).

### Writing

The writer receives finished `INSERT` statements over a bounded channel, so a slow disk or target slows the queries
down rather than filling memory. Each batch also adds its rows to one atomic counter, which `--max-rows` checks without
a lock; see [`--max-rows`](cli.md#--max-rows). It keeps the sample only if the whole run worked: see
[The output](cli.md#the-output).

From MySQL, values are written from its text protocol, by column type:

| Column type | Written as |
| --- | --- |
| Integers, decimals, floats, `YEAR` | As they are |
| Dates, times, `JSON` | Quoted strings |
| `BIT`, geometry, binary strings and blobs | Hex, as `X'…'` |
| Everything else | Quoted, with `\`, `'`, NUL, newlines and `\Z` escaped |

From Postgres, every value is read as text with the simple query protocol and written as a quoted literal, with `'`
doubled, such as `'42'`, `'t'` or `'\x00ff'`. Postgres turns each literal into its column's type as the row goes in, so
tapas needs no list of types: arrays, enums and `jsonb` work too. Source connections set `DateStyle=ISO`,
`extra_float_digits=1` and `standard_conforming_strings=on`, so the text reads back as exactly the same value.
