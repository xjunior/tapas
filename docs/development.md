# Development

For people changing tapas: building, testing, releasing, and how the code fits together. To use tapas, start
with the [README](../README.md).

## Build

```sh
cargo build --release
```

The binary lands in `target/release/tapas`. tapas needs Rust 1.89 or newer.

## Test

```sh
cargo test
```

The unit tests need nothing else. The integration tests need a MySQL server and a Postgres server they can create
databases and roles on. Each kind skips itself when its URL isn't set, unless `CI` is set: there a missing URL fails
the run, so a broken setup can't pass for a green one.

```sh
docker run -d --name tapas-mysql -e MYSQL_ROOT_PASSWORD=tapas -p 3399:3306 mysql:8.4
docker run -d --name tapas-postgres -e POSTGRES_PASSWORD=tapas -p 5499:5432 postgres:18
TAPAS_TEST_DATABASE_URL=mysql://root:tapas@127.0.0.1:3399 \
  TAPAS_TEST_POSTGRES_URL=postgres://postgres:tapas@127.0.0.1:5499 cargo test
docker rm -f tapas-mysql tapas-postgres
```

### Layout

Each file directly in `tests/` is a test binary of its own, and so is each folder with a `main.rs`. Unit tests sit
in the file of the code they test, in a `tests` module.

- `tests/cli.rs` runs the `tapas` binary without a database: what the command line refuses before it connects, the
  errors it prints, and that `docs/cli.md` lists every flag as `--help` describes it. It depends on the binary only.
- `tests/scenarios/` holds the scenarios every database runs, one file per feature, each written once over the
  `Database` trait in `database.rs`. It has no `main.rs`, so cargo builds no binary of it: `tests/mysql/main.rs` and
  `tests/postgres/main.rs` include it with `#[path]`. It depends on `tapas`'s public API and `Database`, never on a
  driver.
- `tests/mysql/` and `tests/postgres/` are one binary per database, so CI runs each against its own server. Each
  `support.rs` implements `Database` and holds that database's helpers. Each feature file runs every shared scenario
  as a test of the same name, then holds the tests only that database can run. Each `end_to_end.rs` samples the values
  only its database stores, so they aren't shared. `tests/postgres/main.rs` also holds the reference and foreign key
  tests not yet shared with MySQL's `composite.rs` and `foreign_keys.rs`. They depend on `tests/scenarios/` and
  their own driver.

To test a feature on both databases, write the scenario in `tests/scenarios/<feature>.rs` as
`pub async fn <name><D: Database>()`, then add a test called `<name>` that runs it to `tests/mysql/<feature>.rs` and
`tests/postgres/<feature>.rs`. Where the databases differ, in a type, an error's words or a feature only one has, add
it to `Database` rather than ask which database runs. A scenario only one database can run goes in that database's
folder.

Each test creates its own databases and drops them when it passes. Tests run at once, so a database, user or role
needs a name no other test of the same binary uses.

### In CI

One job compiles every test with [cargo-nextest](https://nexte.st) and archives the binaries. Then three jobs run
that archive at the same time: `unit` (no database), `mysql` and `postgres`, each with only the service it needs. To
run one the same way locally:

```sh
cargo nextest archive --archive-file tests.tar.zst
cargo nextest run --archive-file tests.tar.zst --workspace-remap . -E 'binary(mysql)'
```

## Lint

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

Both must be clean; CI runs the same.

## Site

`site/` is the project's web page and the install script (`site/install.sh`, served at `/install.sh`).
`.github/workflows/pages.yml` publishes it to GitHub Pages when it changes on `main`. Pages needs
**Settings → Pages → Source: GitHub Actions**, once. To preview it, serve the folder and open
<http://localhost:8000>:

```sh
python3 -m http.server --directory site 8000
```

## Architecture

How tapas works inside, for people changing it. The user-facing story is in [How it works](how-it-works.md).

### Pieces

| Module | Role |
| --- | --- |
| `config` | Loads the YAML files, expands globs, and labels each sampler with where it came from. `load.rs` finds, reads and merges the files. `file.rs` holds the shapes of a file and how serde reads them, and is private to the folder. `sampler.rs`, `limit.rs`, `columns.rs`, `rules.rs`, `encryption.rs` and `written.rs` hold the types the rest of tapas reads. |
| `since` | Parses `--since`, and says whether a span leaves out rows of a sampler with a `limit.since`. |
| `plan` | Validates the samplers, turns `deps` into samplers, finds cycles, and orders the tables. `build.rs` holds the `Plan`, with the planner's `Notes` on each sampler, and builds it in named steps. `references.rs` works out which references to follow, `cycles.rs` finds the cycles, `describe.rs` shows the plan and `warnings.rs` gives the tips. |
| `sql` | Builds the queries with their `--since` condition and `LIMIT`, the `INSERT`s, the `UPDATE`s of an in-place sanitize, the expression each sanitized column is assigned and the fakes inside it, and the file's first and last lines, and writes values as literals, sanitized ones included (`replacement.rs`). It asks `Dialect` how each database spells a statement, and names no database itself. |
| `sanitize` | Everything about sanitizing, with no I/O. `sanitizer.rs` holds the `Sanitizer`. `rules.rs` turns the config's rules into a decision per column, and holds the one rule about followed columns, `followed_by`, that `plan`, `init` and `tapas sanitize` each pass the references they protect. `values.rs` finds a query's sanitized columns and replaces their values as a row is written. `fake.rs` makes fake values and holds the word lists that `sql` also writes as SQL, from the `Seed` in `seed.rs`. `encrypt.rs` encrypts the value of an `encrypted` rule, once, with the keys `command` read from the environment. `in_place.rs` works out what `tapas sanitize` does to each table: the slices, the statements, how they group into transactions, and the script. |
| `schema` | The source's base tables, with their columns, their types and what each type holds (`TypeFamily`), primary keys, foreign keys and estimated rows. Plain data, and the one snapshot the lint and `init` read. |
| `advice/lint` | Turns a plan, a `schema` and the foreign keys into the `validate --source` warnings. |
| `advice/forecast` | Works out the size forecast `plan --source` prints, from the source's catalog statistics alone. |
| `advice/explain` | Formats what `plan --explain` reports: the queries the source says scan a whole table. |
| `advice/init` | Turns a `schema` into the commented starter config `tapas init` writes. |
| `advice/sensitive` | Says what a column's name suggests it holds, if it looks sensitive. The lint and `init` both use it. |
| `extract` | Runs the plan: schedules samplers, batches the rows a source streams, and keeps the values children need. It doesn't know which database it reads. `mod.rs` holds `extract` and the run's state, `Extraction`, which is built once the primary keys are read. `schedule.rs` starts each sampler and cycle once the tables it depends on are done, and spawns and joins every task. `query.rs` runs one query and streams its rows into `batch.rs`, which gathers them into batches and builds each `INSERT` in named steps. `memory.rs` holds the `KeyMemory`: what the run remembers between queries, behind locks it takes itself, so none is held across an `.await`. `cap.rs` counts the rows written against `--max-rows`. |
| `db` | Everything one database does differently, and nothing else; no other module names a database. `db/mysql/` and `db/postgres/` hold the same files: `connect.rs` (URLs and connections, Postgres over TLS when the server offers it), `pool.rs` (the source's reused connections, which give up connecting after `CONNECT_TIMEOUT`), `syntax.rs` (how it spells SQL, and what its type names mean as a `TypeFamily`), `rows.rs` (the row loop that streams a query's rows as SQL literals), `catalog.rs`, `ddl.rs` (the statements that create a sample's tables from their definitions), `session.rs` (running statements and writing rows) and `errors.rs` (what its errors mean, and the hints that name its settings). What both share is written once beside them: `timeouts.rs` holds how long tapas waits on a connection; `Dialect` picks a database's `Syntax`; `Source` opens the source's read-only connections, streams rows and reads the catalog; `Session` is the one connection a target and `tapas sanitize` run statements on; `Endpoint` says which side a database is on, and where it is without the URL's user and password; `Identity` is what a server says it is, and `identity.rs` refuses a target that is the source, by its URL and then by asking both servers. |
| `interrupt` | Counts the Ctrl+C presses a run or a sanitize gets, and lets tasks wait for them. |
| `lock` | Locks a mutex. No thread panics while it holds one, so a poisoned mutex is a bug. |
| `duration` | Writes a length of time one way, as `45s`, `5m07s` or `1h02m`, for the heartbeat, the screen and the hints. |
| `report` | Says where an error happened, prints it once with its causes, and adds the hints. See [Errors](#errors). |
| `output` | Writes the sample: a SQL file on its own thread (`file.rs`), or a target database (`target.rs`), in one transaction or one per table (the default). `sink.rs` holds what both writers get and the `Sink` that picks one. `tables.rs` works out the statements that drop, create and truncate a target's tables for `--force-create`, `--create` and `--truncate`, and sends them before the first row; it also works out the statements that create a MySQL table's triggers, as `AfterRows`, which the run sends after the last row. `db::Source` reads the definitions and those triggers, and `sql` and each database's `ddl.rs` build the statements. |
| `progress/board` | Counts, per sampler, the queries finished and the rows returned and written, for a display to read. |
| `progress/activity` | Tracks what happens right now: the run's phase, the queries in flight, the writer's queue, and the slowest queries that ended. It belongs to the board. |
| `progress/heartbeat` | Tracks what is in flight and prints a line about it every minute. |
| `progress/run_report` | `RunReport`: everything an extraction tells the board, the activity, the heartbeat and the log goes through it, and `QueryReport` does the same for one query. |
| `tui` | The `--tui` screen: draws a snapshot of the progress and the activity, and handles the keys. `view.rs` draws the header and the tab row, then the current tab's body: `activity_view.rs` or `tables_view.rs`. |
| `command` | One file per subcommand: `run.rs`, `plan.rs`, `validate.rs`, `sanitize.rs` and `init.rs`. `sanitize.rs` also runs `sanitize::in_place`'s work on a `db::Session`: it finds where each slice ends and runs each group of statements in a transaction. Each command opens its source once with `Source::open`, reads the schema at most once, and returns what it has to say. A `check` at the top of each file refuses what the config and the URLs can tell before anything is read; `run.rs`'s check also refuses a target of another kind, or the source itself, and every caller of `command::run` goes through it. `prepared.rs` reads the configs and the foreign keys the plan follows, and keeps that source open for the command's next steps. `secrets.rs` reads the environment variables the config's encryptions name. `dispatch.rs` runs the subcommand the command line names and prints its report. |
| `cli` | Defines the subcommands and the options each takes, fills in `run` when none is given, and checks how the flags combine, such as `--explain` without `--source`. |
| `main` | The binary: parses the arguments and hands them to `command::dispatch`. At exit it waits at most half a second for blocking work a failed run cut off, such as a hostname lookup, so Ctrl+C doesn't wait for the resolver. |

The pure modules, `config`, `plan`, `schema`, `sanitize`, `sql`, `since`, `advice`, `duration` and `report`, and in
`db` the files `dialect.rs`, `timeouts.rs` and each `syntax.rs` and `ddl.rs`, name no module that does I/O, no runtime and no driver, and await nothing, as [`architecture.md`](../.agents/rules/architecture.md) asks. `config`
still reads its YAML files: plain file reads are allowed. `pure_modules_do_no_io`, a unit test in `lib.rs`, checks
their code, without its `tests` module and its comment lines. It finds every name a path reaches at the crate's root,
however the path is written: `crate::extract`, `use crate::{extract, output}`, `super::` up to the root, or an alias
such as `use crate as root`. It fails on an I/O module and on what `lib.rs` re-exports from one, such as
`crate::Options` or `crate::Output`, while `crate::Plan` passes. It also fails on `tokio`, `mysql_async`,
`tokio_postgres`, `ratatui` or `.await` anywhere in the code, and when a listed file, folder or module doesn't exist.
Inside `db`, the pure files may use `Dialect` and `Endpoint` but not reach `Source`, `Session` or a database's
`connect`, `rows`, `catalog` or `pool`. A second test, `only_db_names_a_database`, fails when code outside `src/db/`
names `mysql_async`, `tokio_postgres` or a `Dialect` variant: the rest asks `Dialect` instead, so a new database
touches only `db/`. When a file moves, or a new module does I/O, update their lists.

### From config to plan

1. `--since` stays in the plan; the configured samplers aren't changed. A sampler whose `limit` has a `since` gets
   the condition when its queries are built, and doesn't count as taking every row when `--since` is a span. A
   sampler with no `limit` and no `of` takes no rows, so it never runs; its `deps` still count.
2. Each `deps` reference, `table.column → parent.column`, becomes one extra sampler on the parent:
   `of: { parent.column: table.column }`. A reference over several columns stays one reference. A parent that already
   takes every row gets none. Unless `--disable-foreign-keys` or `foreign_keys: false` says no, `Source::foreign_keys`
   first reads the source's foreign keys in one query. The plan starts from the tables the samplers and their `deps`
   name, adds the keys of each, and follows them to their parents until nothing new turns up. A key becomes a reference
   like a `deps` entry, unless a `deps` entry says the same.
3. A sampler that adds nothing never runs. That is any unnamed sampler of a table where another sampler takes every
   row. The plan notes it as `redundant`, so it takes no rows, adds no `of` edge and doesn't make the table `dedupe`. Its
   `deps` and `batch_rows` still count. A named sampler stays, since `of` children follow its own rows.
4. Each `of` adds an edge from the parent table to the child. A named sampler stands for its table.
5. Tarjan's algorithm groups the tables into strongly connected components. A component with several tables, or one
   table that follows itself, is a cycle.
6. Every table remembers the columns its children follow (`keep`), and named samplers do the same for their own rows.
   A composite key is remembered as one tuple of literals, `(1, 2)`, which goes into `(a, b) IN (...)` as it is. A key
   with a NULL part isn't remembered.

A table is **full** when one of its samplers takes every row. An `of` on a full table needs no values: it becomes
`column IS NOT NULL`. The samplers that `deps` and foreign keys add are the exception. They read the child's values,
and a full child points at only some of its parent's rows, so `users` is queried with `id IN (<orders.user_id>)`, not
`id IS NOT NULL`. The child's values are kept for that, at the cost of one entry per distinct value.

### Running

- A sampler outside a cycle starts as soon as every table it follows is done. A table is done when all its samplers
  are, and a table with none is done from the start.
- A cycle starts as one unit once every table outside it that it follows is done.
- Within a sampler, long value lists are split into chunks of `--chunk-size`. Several `of` lists become every
  combination of their chunks, so no row comes back from two queries.
- Chunks run in parallel, except for a sampler with a row cap (`limit: 100`), which runs them one after another until
  it has enough.
- A sampler that is only `of` one parent, with no `where`, `limit` or name, leaves out the values an earlier query
  already asked its table for in that column. Two children that point at the same parent rows cost one query, not two.
  tapas keeps one entry per distinct value asked, which is at most the values children keep.
- Rows stream into batches. A batch drops rows the table already has, keeps the values children need, replaces
  sanitized values, and goes to the writer as one `INSERT`.

The log has a heartbeat (`heartbeat`): every 60 seconds a task prints what still runs, as
[the command line](cli.md#progress-and-the-heartbeat) shows. `Progress` holds the samplers and cycles in flight, a
count of queries, a count of rows written, and what the writer does. A guard registers each sampler, cycle and query,
and removes it when it ends, however it ends. Rows are added once per batch, never per row, and the lock on the list is
never held across an `.await`. The writer's state is one atomic word that packs its task (a statement or a commit), its
queue length and when it began; the writer's `WriterReport` stores it as each statement or commit begins and clears it
as it ends. `run` makes the `Progress`, so the writer, which opens before the extraction, reports to the same one. The
task is dropped, and so stops, once the output finishes: `run` starts it with the extraction and keeps it through
the writer's last statements and final commit, which is when a slow target most often looks stuck.

Duplicates are found by hashing the primary key's values with 128-bit xxh3, or the whole row when the table has no
key. A row that changed between two reads, such as one in a busy table, is still one row, and the first read is the
one written.
`extract` reads the keys once, from the source's `information_schema`, and only when a table needs them. Tables with a
single sampler, outside any cycle, skip all of that.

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
sanitized values are rewritten, each in the buffer that held its literal. A value stays as it is when its literal is
`NULL`, an empty text, or the database's binary literal of no bytes (`Syntax::EMPTY_BINARY`). `place` looks that one
up once per query, and only for a column that holds bytes or whose values are written as binary literals: Postgres
sends bytes as text, so the text `\x` in a text column reads the same and is still replaced.

Duplicates and kept values are worked out before sanitizing, from the original values. A fake's seed is
`xxh3_128(original value, lowercased)`, seeded by the run's seed mixed with the fake's name. The table and column
aren't part of it, which is what makes the same value's fake the same everywhere.

### Progress

`board` keeps a few atomic counters per sampler: its state, its queries and how many finished, its cycle round,
and the rows it returned and wrote. `extract` adds to them through its `RunReport`, once per query and per batch, never
per row, with relaxed atomic adds that take no lock. Without `--tui` there is no board, so a run pays one branch per
query and batch, and for the heartbeat two relaxed atomic stores and a clock read per statement it writes.

`activity` adds what the counters can't say: which queries run right now. `run_query`'s `QueryReport` takes a ticket
when it starts, marks it as connected once it holds a source connection, and adds its rows once per batch. The ticket's `Drop`
removes the query, however it ends, and keeps it among the slowest if it was one. The writer reports its queue length,
the statement it is running, the rows it has run for each sampler, and its commits. Each statement carries its sampler
and row count (`Statement`): 24 bytes per statement and nothing per row. A statement that holds no rows, like the ones
`--create` and `--truncate` send, has no sampler, and the writer shows it as making the tables ready. A query that
finds the queue full marks its ticket as waiting for the writer until it gets room, and a commit that has to wait
counts as one that waits. A snapshot copies the few queries in flight (at most `--connections` run, and the
rest wait for a connection), so the screen holds the registry's lock for a moment every 100 ms and the run never
holds it across an `.await`. The Writes section's table is the board's count of the rows a sampler handed over, less
the rows the writer ran for it, summed per table, so it needs no state of its own.

The screen runs on its own thread, redraws every 100 ms from a snapshot of the counters, and can't hold up the
extraction. `Tui::try_start` takes the terminal over before it starts the thread, so a screen that can't start fails
the run before the output opens, instead of leaving it with no screen and no log. Everything it shows comes from
queries tapas runs anyway, so it adds none to the source. That is also why it
shows query counts, not row percentages: a row total would take a `COUNT(*)` per query. See
[`--tui`](cli.md#--tui).

### Writing

The writer receives finished `INSERT` statements, as `Message::Statement`, over a bounded channel, so a slow disk or
target slows the queries down rather than filling memory. Each batch also adds its rows to one atomic counter, which
`--max-rows` checks without a lock; see [`--max-rows`](cli.md#--max-rows). It keeps the sample only if the whole run
worked, unless the target commits per table: see [The output](cli.md#the-output).

`extract` sends a `Message::Checkpoint` each time a table, or a cycle of tables, finishes, after every statement of it.
A SQL file and a target in `--transaction run` ignore it. A target in `--transaction table`, the default, commits, then
begins again. When the queue is full, a task waits for room in the checkpoint's place, so a slow writer doesn't stop the
tables that follow from starting, and the queue still bounds what waits. Once the run fails, `Sink::finish(Outcome::Discard)`
sets a stop flag that the writer checks after each message it takes, so it runs no queued statement or checkpoint after
the one in flight, then rolls back. The writer returns the tables it committed, for the error's kept hint.
Statements of other tables sit between checkpoints and may commit early, which is safe because every statement is
idempotent: `sql::insert` ends a statement with an `OnConflict` clause (`ON DUPLICATE KEY UPDATE` or
`ON CONFLICT`). `--on-conflict update` makes `extract` read the source's primary keys, since Postgres names them. A SQL
file gets plain `INSERT`s unless `--on-conflict` is given. With `--debug`, `sql::split_insert` gives each row the same clause.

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

### Errors

`command::dispatch` prints an error with `report::render`, never with `{:?}`. An error says where it happened, its causes once
each, and hints.

- **Where.** Wrap a database call with `.at(|| At { side, endpoint, step })` (`report::AtExt`), or `Source::at` and the
  target's `TargetPlace`. The closure runs only on an error, so a per-row call costs nothing when it works. `Endpoint`
  holds a URL's scheme, host, port and database, never its user or password, and shows nothing when an unencoded `/`
  or `@` in the password moved part of it into the host or database.
- **Causes.** `render` drops the drivers' wrappers that repeat what they wrap (`mysql_async::Error`, `IoError`,
  `tokio_postgres::Error` with a source), as each database's `db/<db>/errors.rs` lists them. A header says `lost the connection to …` when the cause is a closed
  connection.
- **Values.** A database's own message can quote the row's values, which may be what the sanitize rules hide.
  Unless the command's `--debug` asks for `report::Values::Shown`, `render` shows the text that each
  `db/<db>/errors.rs`'s `without_values` gives instead, with `<hidden>` for each value. A new code that quotes one
  goes in that file's `message_without_value`. An error of tapas's own that holds a row's value is a type there too,
  as `UnexpectedValue` is, never text built with `bail!`, so `without_values` can hide it.
- **Hints.** `report::hints` maps a recognised `Cause` (an io error kind, a MySQL code, a Postgres SQLSTATE, a few
  driver messages) and the step to `Hint` variants, at most two. A `Note`, added with `report::note`, adds what the
  chain can't say: what the output kept, how long a source query waited for the target, how long the target sat
  idle, what a sanitize committed. A note reads as the error it wraps, so `{:#}` doesn't change.
- **A new code.** A MySQL error code goes in `cause_of_code` in `db/mysql/errors.rs`, a Postgres SQLSTATE in
  `db/postgres/errors.rs`, each with a line in that file's test. A hint whose words name one database's setting is
  written there too; `report.rs` names no database.
- **Two failures.** When the source and the target both fail, `run::combine` reports the one that stopped the run, and
  `TwoFailures` prints the other as `also:`.

Test an error through `render`, as users see it, and with a sentinel password such as `s3ntinel` that the output
must not contain.

## Rules

Code, tests and docs follow the rules in [`.agents/rules/`](../.agents/rules): the style guide, tests first,
cleanup, performance, design, architecture and documentation. `.claude` links to `.agents`, so Claude Code reads the
same rules.

## Benchmark

Changes to the per-row paths need before and after numbers. Seed a sample big enough to measure:

```sh
docker run -d --name tapas-mysql -e MYSQL_ROOT_PASSWORD=tapas -p 3399:3306 mysql:8.4
docker exec -i tapas-mysql mysql -uroot -ptapas <<'SQL'
SET SESSION cte_max_recursion_depth = 1000000;
CREATE DATABASE bench; USE bench;
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(40), token VARBINARY(16), bio TEXT, created_at DATETIME);
CREATE TABLE orders (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL, total DECIMAL(10,2), KEY (user_id));
INSERT INTO users WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000000)
  SELECT i, CONCAT('user ', i), UNHEX(MD5(i)), REPEAT(CONCAT('bio ', i, ' '), 6), NOW() FROM n;
INSERT INTO orders SELECT id * 2 + k, id, k FROM users, (SELECT 0 k UNION SELECT 1) ks;
SQL
```

Then time a release build of each version on this config. Release builds use one codegen unit, so the per-row
code's speed doesn't change with how the compiler happens to split the crate.

```yaml
samplers:
  - table: users
    where: id % 2 = 0
    limit: all
  - table: users
    where: id % 3 = 0
    limit: all
  - table: orders
    of:
      user_id: users.id
sanitize:
  tables:
    users:
      name: { fake: name }
      bio: { template: "bio {id}" }
      token: null
```

The `sanitize` rules replace three values of every `users` row, one of each kind: a fake, a template and a literal.

```sh
cargo build --release
/usr/bin/time -l target/release/tapas bench.yml --source mysql://root:tapas@127.0.0.1:3399/bench -o bench.sql
```

To tell a real difference from noise:

- Write to a file, as above. A target database adds its own work, and moves the numbers by tens of percent.
- Compare the CPU time (user plus system) and the maximum resident size from `/usr/bin/time -l` (macOS) or
  `/usr/bin/time -v` (Linux). The wall time follows whatever else the machine is doing.
- Run each build once to warm up, then 20 or more pairs, alternating the two builds, and compare the medians. Drop a
  pair when one of its runs is far slower than the rest: something else had the machine.
- A difference under 3% is noise. Moving code alone can shift the CPU time by about 2%, through the binary's layout.

Postgres reads rows another way, so changes to its path need the same numbers from the same tables in Postgres:

```sh
docker run -d --name tapas-postgres -e POSTGRES_PASSWORD=tapas -p 5499:5432 postgres:18
docker exec -i tapas-postgres psql -U postgres <<'SQL'
CREATE DATABASE bench;
\c bench
CREATE TABLE users (id bigint PRIMARY KEY, name varchar(40), token bytea, bio text, created_at timestamp);
CREATE TABLE orders (id bigint PRIMARY KEY, user_id bigint NOT NULL, total numeric(10,2));
CREATE INDEX ON orders (user_id);
INSERT INTO users SELECT i, 'user ' || i, decode(md5(i::text), 'hex'), repeat('bio ' || i || ' ', 6), now()
  FROM generate_series(1, 1000000) i;
INSERT INTO orders SELECT id * 2 + k, id, k FROM users, (VALUES (0), (1)) ks(k);
SQL
/usr/bin/time -l target/release/tapas bench.yml --source postgres://postgres:tapas@127.0.0.1:5499/bench -o bench.sql
```

## Dependencies

[Renovate](https://docs.renovatebot.com) keeps the crates, the GitHub Actions and the Dockerfile's base image
current, as [`.github/renovate.json5`](../.github/renovate.json5) says. Early on Mondays it opens one PR for every
minor and patch crate update, one per major (or 0.x minor), and a `cargo update` of the whole lock, which also
replaces yanked versions. It skips crate versions that need a newer Rust than `rust-version`, so raise the config's
`rust` constraint with it; CI's `msrv` job catches the rest. Security fixes come at once. Runtime crates and security
fixes get `fix(deps):`, which ships a release, and the rest `chore(deps):`. Nothing merges on its own. It needs the
[Renovate GitHub App](https://github.com/apps/renovate) installed on the repository.

## Commits

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/). They decide the next version
and what goes in the changelog:

| Prefix | Means | Version |
| --- | --- | --- |
| `feat:` | Something new for people using tapas | Minor |
| `fix:` | A bug fixed | Patch |
| `feat!:`, or a `BREAKING CHANGE:` footer | Configs or flags that worked before no longer do | Major |
| `docs:`, `ci:`, `test:`, `refactor:`, `chore:` | Nothing users notice | None |

## Releasing

Releases are cut by [release-please](https://github.com/googleapis/release-please):

1. Every push to `main` updates an open release PR with the next version and the changelog entries since the last
   release.
2. Merging that PR bumps `Cargo.toml`, tags `vX.Y.Z`, and publishes a GitHub release.
3. The same workflow builds tapas for Linux (x86_64 and arm64, static musl) and macOS (Apple silicon and Intel), and
   attaches each build to the release with a SHA-256 checksum. Every build uses mimalloc as its allocator (see
   `main.rs`), because musl's malloc takes a lock per allocation and spent over 90% of the CPU time on the
   [benchmark](#benchmark). `main` also makes mimalloc return freed memory at once and, on Linux, turns off
   transparent huge pages, which keeps peak memory at or below musl's. mimalloc is written in C, so the musl builds
   need `musl-tools`, which the workflow installs.
4. It then points the formula in [xjunior/homebrew-tap](https://github.com/xjunior/homebrew-tap) at the new builds,
   and publishes `chjunior/tapas` to Docker Hub for amd64 and arm64, tagged `X.Y.Z`, `X.Y`, `X` and `latest`. One image
   serves MySQL and Postgres, because both drivers are pure Rust and the binary needs no client libraries.

To build the image by hand, put a musl binary at `dist/amd64/tapas` (or `dist/arm64/tapas`) and run
`docker build .`.

To build and publish an existing tag again, run the **Release** workflow by hand with that tag.

### Setup

- **Release PRs:** in the repository's Actions settings, allow GitHub Actions to create pull requests.
- **Homebrew:** add a `HOMEBREW_TAP_TOKEN` secret holding a fine-grained token with read and write access to the
  contents of `xjunior/homebrew-tap`. Without it, releases still build, and the workflow warns that the formula wasn't
  updated.
- **Docker Hub:** add `DOCKERHUB_USERNAME` and `DOCKERHUB_TOKEN` secrets for an account that can push to
  `chjunior/tapas`. Without them the `docker` job fails and the rest of the release is unaffected.
