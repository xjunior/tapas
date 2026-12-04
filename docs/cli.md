# Command line

```sh
tapas run [OPTIONS] <CONFIGS>...
tapas plan [OPTIONS] <CONFIGS>...
tapas validate [OPTIONS] <CONFIGS>...
tapas init --source <URL> [-o <FILE>] [--force]
```

| Subcommand | Does |
| --- | --- |
| [`tapas run`](#--source) | Extracts the sample into a SQL file or another database. |
| [`tapas plan`](#tapas-plan) | Prints the tables and queries a run would use, and forecasts the sample's size. |
| [`tapas validate`](#tapas-validate) | Checks the configs, and with `--source` their schema. For CI. |
| [`tapas init`](#tapas-init) | Drafts a config from the source's schema. |

`run` is the default: `tapas tapas.yml --since '2 weeks' -o sample.sql` is `tapas run tapas.yml --since '2 weeks' -o
sample.sql`. A config file named `run`, `plan`, `validate`, `init` or `help` needs a path, as in `tapas run ./plan`.
`tapas <subcommand> --help` lists the options of one subcommand.

`<CONFIGS>` are YAML files or quoted glob patterns, such as `'apps/**/tapas.yml'`.

### Options of `run`, `plan` and `validate`

| Option | Default | Meaning |
| --- | --- | --- |
| `--source <URL>` | | The database to read. `run` needs it. `plan` and `validate` also use it to check the schema. |
| `--since <SPAN>` | | How far back samplers with a `since` limit reach. |
| `--disable-foreign-keys` | | Follow only the config's `deps` and `of`, not the source's foreign keys. |
| `--debug[=full]` | | Shows the values in errors. `=full` also logs every query as it finishes. Only a `run` has errors with values to show. |

### Options of `run`

| Option | Default | Meaning |
| --- | --- | --- |
| `-o`, `--output <FILE>` | | The SQL file to write. tapas gzips it if `<FILE>` ends in `.gz`. Give this or `--target`. |
| `--target <URL>` | | The database to write into. Give this or `--output`. |
| `--transaction <MODE>` | `table` | With `--target`, when to commit: `table` or `run`. |
| `--on-conflict <MODE>` | `skip` | With `--target`, what to do with a row the table already has: `skip` or `update`. |
| `--connections <N>` | `8` | The most connections open to the source at once. |
| `--chunk-size <N>` | `5000` | Values per `IN (...)` list. |
| `--batch-rows <N>` | `500` | Rows per `INSERT` statement. A table's own [`batch_rows`](configuration.md#wide-rows) replaces it. |
| `--max-rows <N>` | | Fail once the sample holds more than `<N>` rows in all. Without it, there is no cap. |
| `--sanitize-seed <TEXT>` | | Makes fake values the same from run to run. |
| `--tui` | | Shows a live progress screen. Needs a terminal. |

The screen only reads what the run already counts, so it sends nothing to the source and doesn't slow the run. See
[Progress](development.md#progress). The log lines that go to stderr, and `--debug=full`'s, wait until the screen
closes. `--tui` fails when stdout isn't a terminal.

### Options of `plan`

| Option | Default | Meaning |
| --- | --- | --- |
| `--connections <N>` | `8` | The most connections open to the source at once, to forecast and explain. |
| `--explain` | | With a MySQL `--source`, list the queries the database would run as whole-table scans. |

### Options of `validate`

| Option | Meaning |
| --- | --- |
| `--strict` | Fail on any warning. |

### Upgrading from the mode flags

`--plan` and `--validate` are now `tapas plan` and `tapas validate`, and `--explain` and `--strict` belong to them. The
old flags are gone: tapas refuses them as unexpected arguments. Change `tapas tapas.yml --validate --strict` to
`tapas validate tapas.yml --strict`. A run needs no change.

## `tapas init`

`tapas init` writes a starter config from the source's schema. It reads the catalogs only, never a row, so it is safe
on a large database. The draft is yours to edit: each choice has a short comment saying why, such as
`# orders, ~2.4M rows, too many to keep whole: the rows within --since, by created_at.`

```sh
tapas init --source mysql://user:password@host:3306/shop -o tapas.yml
tapas validate tapas.yml --strict --source mysql://user:password@host:3306/shop
```

| Option | Meaning |
| --- | --- |
| `--source <URL>` | The database to read, as for a run. Reads `TAPAS_SOURCE_URL` too. Required. |
| `-o`, `--output <FILE>` | Where to write the config. Without it the config goes to stdout, and nothing else is printed. |
| `--force` | Overwrite `<FILE>` when it exists. Without it, `tapas init` stops before it connects, with `<FILE> already exists; pass --force to overwrite it`. |

The draft passes `tapas validate --strict --source` with no warning, so you start from a config the checks accept. It
follows these rules of thumb. [Drafting a config](configuration.md#drafting-a-config-with-tapas-init) explains each one and its
limits.

- A table of at most 10,000 estimated rows gets `limit: all`.
- A larger table gets `limit: { since: <column> }`, by `created_at`, then `updated_at`, then another timestamp or date
  column. Without one, it gets `order_by: <primary key> DESC` and `limit: 100`.
- A table nothing points at takes the rows of a sampled parent with `of`. Every other foreign key becomes a `deps`.
- Tables come parents first, and a foreign-key cycle is broken by name, with a comment.
- A column that looks sensitive gets an active `sanitize` rule. Review every one.

A source with no tables is an error. Views and, on Postgres, partitions aren't tables, so the draft leaves them out and
says so.

## `--source`

Give the database to read as a MySQL or Postgres URL.

```sh
tapas tapas.yml --source mysql://user:password@host:3306/shop -o sample.sql
tapas tapas.yml --source postgres://user:password@host:5432/shop -o sample.sql
```

Every connection is read-only, so tapas can't change the source. tapas writes the sample for the same kind of database
as the source. MySQL gives you MySQL SQL, and Postgres gives you Postgres SQL.

In Postgres, tapas reads the tables of the connection's current schema, the first one in its `search_path`. To pick
another, set it in the URL, as in `postgres://user:password@host:5432/shop?options=-c%20search_path%3Dsales`.

## `--target`

Give the database to write into, instead of a file. It must be the same kind as the source.

```sh
tapas tapas.yml --source mysql://user:password@host:3306/shop --target mysql://root@localhost:3306/shop_dev
```

- Its tables must already exist. tapas only inserts. It never creates, empties or drops anything.
- Each table commits as it finishes, so a failed run keeps the tables it finished. Run it again to complete the sample.
  [`--transaction run`](#--transaction) commits once, only after the whole sample worked.
- A target that already has some of the sample takes a re-run. Rows that clash on a key are skipped or overwritten, as
  [`--on-conflict`](#--on-conflict) says.
- Ctrl+C rolls back what isn't committed yet and closes the connection, then exits with an error. tapas first lets the
  statement it is running finish, which can take a while if that statement waits on a lock. A second Ctrl+C stops
  waiting and exits. The target then rolls back once it notices the closed connection.
- If the target closes the connection in the middle of a run (a `KILL`, a restart, a network drop), tapas notices at
  the next statement it sends. It then fails with `writing to the target` and exits with an error. It doesn't wait for
  the source to finish the queries the failure cut off.
- Foreign-key checks are off for tapas's connection, so rows land in any order.
- tapas refuses a target that is the source, or a target of another kind.

Postgres has no switch for foreign-key checks alone, so tapas sets `session_replication_role = replica`. That also
skips the target's ordinary triggers while it loads. It takes a superuser. On Postgres 15 and later, you can grant the
privilege instead.

```sql
GRANT SET ON PARAMETER session_replication_role TO tapas_writer;
```

Before committing, tapas moves the sequence of each `serial` and identity column to the column's highest value, so
rows your application inserts next don't clash with copied ones. MySQL's `AUTO_INCREMENT` does this by itself.

### `--transaction`

`--transaction table` is the default: each table commits as it finishes. A table is finished when all its samplers are,
and the tables of a dependency cycle finish together, so they commit together. A failure or Ctrl+C rolls back only what
isn't committed yet. The tables already committed stay, so a failed run isn't all or nothing. Fix the problem and run the
same command again: the tables that are there are skipped or overwritten, and the rest go in. Short transactions hold
their locks briefly, queue fewer queries behind them and roll back fast, which matters on a shared target.

`--transaction run` commits once, when the whole sample worked. A failed run leaves the target as it was. The one
transaction holds its locks for the whole run and can take long to roll back. Use it only when a half-loaded target is
worse than a locked one.

```sh
tapas tapas.yml --source mysql://user:password@host:3306/shop --target mysql://root@localhost:3306/shop_dev \
  --sanitize-seed "$SEED"
```

- `table` needs [`--sanitize-seed`](#--sanitize-seed) when the config has a `fake` rule, and tapas refuses to start
  without it. A re-run with another seed would fake the same person differently. `value`, `template`, `keep` and `null`
  rules don't use the seed. Pass `--transaction run` instead if you can't give a seed.
- Statements of different tables interleave on the one connection, so a commit can include rows of tables that are
  still running. That is safe because every write is [idempotent](#--on-conflict): the re-run covers them.
- On Postgres, the sequences move past the copied rows only when the run ends well. After a failed run, run it again
  to finish them.
- Giving it with `--output` is an error.

### `--on-conflict`

With `--target`, a row whose key the table already has doesn't fail the run.

| Mode | MySQL | Postgres |
| --- | --- | --- |
| `skip` (default) | `ON DUPLICATE KEY UPDATE id = id` | `ON CONFLICT DO NOTHING` |
| `update` | `AS new ON DUPLICATE KEY UPDATE id = new.id, …` | `ON CONFLICT (<primary key>) DO UPDATE SET …` |

`skip` keeps the target's row. `update` overwrites it with the sampled one. Neither hides other errors, such as a value
that is too long or a `NOT NULL` column. `INSERT IGNORE` would, so tapas doesn't use it.

- `update` on MySQL needs 8.0.19 or later.
- `update` on Postgres names the table's primary key, which tapas reads from the source. A table with no primary key,
  or with nothing outside it, falls back to `skip`. A row that clashes on another unique key fails.
- A table with no unique key can't clash, so a re-run adds its rows again. See [Limitations](limitations.md#output).
- A SQL file from `--output` always has plain `INSERT`s. Giving the option with `--output` is an error.

### Stuck transactions

A killed tapas (`kill -9`, a lost terminal or SSH session) can leave its transaction open on a server that hasn't
noticed the connection is gone yet. Its row locks then block your next run with `Lock wait timeout exceeded` (MySQL) or
a hang (Postgres). Look for the transaction on the target. Look on the source too, because a read that runs for a long
time can block migrations there.

On MySQL, run these.

```sql
-- Open transactions, oldest first. The thread id is the one KILL takes.
SELECT trx_mysql_thread_id, trx_started, trx_state, trx_rows_locked, trx_query
FROM information_schema.innodb_trx ORDER BY trx_started;
-- Who waits for whom.
SELECT waiting_pid, waiting_query, blocking_pid, blocking_query FROM sys.innodb_lock_waits;
-- Everything one user has open, including idle sessions.
SELECT id, db, command, time, state FROM information_schema.processlist WHERE user = 'tapas_user';
KILL 1234;
```

On Postgres, run these.

```sql
-- Open transactions, oldest first, including "idle in transaction" ones.
SELECT pid, usename, state, xact_start, wait_event_type, left(query, 80) AS query
FROM pg_stat_activity WHERE xact_start IS NOT NULL ORDER BY xact_start;
-- Who waits for whom.
SELECT pid, pg_blocking_pids(pid) AS blocked_by FROM pg_stat_activity
WHERE cardinality(pg_blocking_pids(pid)) > 0;
SELECT pg_terminate_backend(1234);
```

Killing a session rolls its transaction back. Only kill sessions you recognize.

## Connection URLs

`--source` and `--target` take the same kind of URL.

- Percent encode special characters in the user or password, such as `@` as `%40`.
- On MySQL, turn on TLS with query parameters, such as `?require_ssl=true&verify_ca=true&verify_identity=true`.
- On Postgres, tapas uses TLS whenever the server offers it, and checks the server's certificate against the public
  certificate authorities. `?sslmode=require` refuses a server without TLS. `?sslmode=disable` turns TLS off. See
  [Limitations](limitations.md#connections).

A password on the command line is visible to anyone running `ps`, and it ends up in your shell history and CI logs.
Keep it off by setting the URL in an environment variable and leaving the flag out.

| Flag | Variable |
| --- | --- |
| `--source` | `TAPAS_SOURCE_URL` |
| `--target` | `TAPAS_TARGET_URL` |
| `--sanitize-seed` | `TAPAS_SANITIZE_SEED` |

```sh
export TAPAS_SOURCE_URL='mysql://user:password@host:3306/shop'
tapas tapas.yml -o sample.sql
```

The flag wins when you set both.

## `--since`

Give a span of days, weeks, months or years, counted back from midnight today.

```sh
--since '10 days'
--since '2 weeks'
--since 3months
--since '1 year'
--since ever          # keep every row
```

As soon as any sampler has a `limit` with `since`, a run needs `--since`, so a forgotten flag never copies whole
tables. Use `--since ever` when you do want everything.

## `--disable-foreign-keys`

By default, tapas reads the source's foreign keys with one query, and follows them as well as the config's `deps`.
`--disable-foreign-keys` follows only the config's, and overrides `foreign_keys: true` in the config. See
[Foreign keys](configuration.md#foreign-keys).

## `--max-rows`

This is a safety cap on the rows written across all tables, so a runaway cycle fails in minutes, not hours. Once a
batch takes the total over `<N>`, the run stops with an error. The error gives the total, the table with the most rows
so far, and the sampler that was running, as the usual error context does.

```
Error: pulled in by orders.user_id

Caused by:
    0: running SELECT * FROM `users` WHERE `id` IS NOT NULL
    1: stopped after writing 1003 rows, over --max-rows 1000; orders has the most rows (900)
```

It counts the rows in the per table counts at the end of a run, after tapas drops duplicates. `<N>` must be at least 1.
A failed run discards its output like any other failure, except that a `--target` run keeps the tables it already
committed, unless it has [`--transaction run`](#--transaction). See [The output](#the-output) and [`--target`](#--target).
tapas counts rows per batch of `--batch-rows`, and queries run in parallel, so the total in the error can pass `<N>` by
a few batches.

## `--sanitize-seed`

Give any text, which [fake values](sanitization.md#consistent-fakes) start from. With the same seed, the same original
value gets the same fake one in every run, so samples you take on different days line up.

```sh
export TAPAS_SANITIZE_SEED="$(cat /run/secrets/tapas-seed)"
tapas tapas.yml --since '2 weeks' -o sample.sql
```

Without it, each run picks its own seed. Within one run, fakes always line up. A `--target` run, which commits [per table](#--transaction)
by default, refuses to start without a seed when the config has a `fake` rule, because a re-run would fake the same values
differently.

Treat the seed like a password, and keep it off the command line the same way. See
[why](sanitization.md#consistent-fakes).

## `--debug`

`--debug` shows the values in errors. Without it, tapas keeps the sample's values out of its errors, so they're safe in
CI logs.

- When the source fails a query, the error shows each list of values as the column it comes from, as `tapas plan` does.
  For example, ``running SELECT * FROM `phones` WHERE `user_id` IN (<users.id>)``.
- When the target refuses a statement, the error shows only its table and columns.

```
Error: writing to the target

Caused by:
    0: running INSERT INTO `users` (`id`, `name`) VALUES …
    1: Server error: `ERROR 1406 (22001): Data too long for column 'name' at row 3'
```

`--debug=full` also logs each query as it finishes, so you can find the slow ones. Each line gives the query's place in
its sampler, its rows, its time and its SQL as sent, with every value. The time starts once the query has a
connection. tapas shows the wait for a connection separately, since `--connections` queries run at once and the rest
queue.

```
[ 130.42s] query 3/631 of components/core_models/db/tapas.yml sampler #326 (project_items): 4800 rows in 12.30s, after waiting 0.00s for a connection: SELECT * FROM `project_items` WHERE `id` IN (…)
```

Write it as `--debug=full`, with the equals sign, so tapas doesn't read a config path after `--debug` as its level.

With `--debug`, a failed query shows its values. When the target refuses a statement, tapas runs its rows again one at
a time. It shows the first row the target refuses, with the target's reason.

```
Caused by:
    0: running INSERT INTO `users` (`id`, `name`) VALUES
       (3, 'Maximiliana');
    1: Server error: `ERROR 1406 (22001): Data too long for column 'name' at row 1'
```

If every row goes in on its own, as when two rows of the statement clash with each other, the error shows the whole
statement instead. On Postgres, running the rows again takes a savepoint before each statement.

The rows are as tapas writes them, so [sanitized](sanitization.md) columns hold their replacements.

The database's own messages can quote a value with or without `--debug`, such as MySQL's
`Duplicate entry '5' for key 'users.PRIMARY'` or Postgres's `Failing row contains (…)`.

## `--tui`

`--tui` shows a live screen while the run goes. It shows the total, and every table with how far its samplers got. It
takes over the terminal. When the run succeeds, the screen stays up, frozen at the end, so you can read it. Press `Esc`
twice or `Ctrl+C` to close it, and tapas prints the usual row counts. A failed run closes the screen at once, so you see
the error.

```
┌ tapas · mysql → db:3306/shop_dev ───────────────────────────────── 00:02:41 ┐
│ Total  ██████████████████░░░░░░░░░░░░  62%   18/29 samplers   1,284,903 rows │
│        tables: 9 done · 4 running · 3 waiting · cycles: 1 (1 table)          │
└──────────────────────────────────────────────────────────────────────────────┘
 [All 16]  Running 4  Waiting 3  Done 9  Cycles 1               view: tree (ctrl+t)
 Filter: █   16 of 16
 Table                            Progress                 %           Rows  Samplers
 ✓ users                          ██████████████████████  100%        48,210  2/2
 ├─ ▶ orders                      ████████████░░░░░░░░░░   58%       612,004  1/3
 │  └─ · invoices                 ░░░░░░░░░░░░░░░░░░░░░░    0%             0  0/2
 └─ ✓ addresses                   ██████████████████████  100%        51,977  1/1
 ↻ categories (cycle 1)           ███████████░░░░░░░░░░░  round 3      1,802  0/1
 └─ · products ⤴ listed above
```

The tab row counts the tables in each state. `Tab` and `Shift+Tab` switch between `All`, `Running`, `Waiting`, `Done`,
`Cycles` and `Activity`, and the list shows only that tab's tables. `Running` includes the tables in a cycle, `Done`
includes the ones with nothing to extract, and `Cycles` lists every table in a [cycle](configuration.md#cycles),
whatever its state. A table moves from one tab to the next as the run goes. [`Activity`](#the-activity-tab) lists
queries, not tables.

The list is a tree by default: each table sits under the tables it takes rows from, so you can see what it waits on and
what waits on it. A table with several parents is expanded under the first and shows `⤴ listed above` under the others.
`Ctrl+T` switches to a flat list, one line per table in the order tapas runs them, and back. When a tab or the filter
leaves out a table's parents, the tree keeps them, dimmed, so you can see where the match sits. The count after the
filter, such as `16 of 16`, counts only the tables that match.

Type to filter tables by name, within the tab. `↑` and `↓` move. `Enter` opens a sidebar with each sampler of the table,
showing its progress, the rows it returned and wrote, and the tables it waits on. `Esc` closes the sidebar, then clears
the filter.
`Ctrl+C` stops the run as it does without `--tui`, and a target rolls back.

The header counts the [cycles](configuration.md#cycles) and the tables in them. A table in a cycle carries its cycle's
number, and its sidebar lists the tables of that cycle, each marked done or not.

tapas can't know how many rows a sampler will return before it runs, so the bars count queries, not rows. A sampler
sits at the share of its queries that finished. It reads 0% while it waits and 100% once it's done, even if a `limit`
stopped it early. With a row `limit`, it sits at the share of those rows already returned, if that's further along, so
one long query still moves. A sampler with neither, such as `limit: all` in a single query, stays at 0% until it ends,
and its row count is the only sign of life. A table is the average of its samplers, and the total is the average of all
of them. A table in a [cycle](configuration.md#cycles) shows its round, since you can't know how many rounds it takes
either.

### The activity tab

With hundreds of tables, the other tabs say which tables wait and which run, but not what the run is doing this
second. `Activity` shows that: the phase, the writer, and every query in flight.

```
 All 16  Running 4  Waiting 3  Done 9  Cycles 1  [Activity 4]
 Filter: █   4 of 4
 Phase   extracting
 Writer  256/256 queued · running a statement for 7s · 1,204 written · the queries wait for it
 Queries 3 running · 1 waiting for a connection · 412 finished

 Table                         Query   State      For        Rows
 orders                         2/9    running    41s     181,000
 invoices                       1/1    running    12s           —
 audit_logs                     4/30   running     3s       2,000
 line_items                     1/1    queued      2s           —

 Slowest finished
 events                          1/1     3m12s  4,210,553 rows
 audit_logs                      3/30    1m05s  100,000 rows
```

- **Phase.** `starting` while tapas opens the output and reads the sanitize columns, `reading primary keys` while it
  reads the keys of the tables that drop duplicates, from the source's `information_schema`, `extracting`, and
  `finishing` while the writer empties its queue and a target commits. A long `finishing` means the target is still
  working through the rows.
- **Writer.** How many finished `INSERT` statements wait for the writer, out of the queue's size, how long the
  statement it runs has taken, and how many it has run so far. A full queue holds the queries back until the writer
  catches up, so then the writer limits the run. An idle writer while queries run means the source is the slow side.
- **Queries.** Each line is one query, oldest first, with the ones that run before the ones that wait. `Query` is
  `chunk/chunks` of its sampler's table. `queued` means it waits for one of the `--connections` source connections.
  `For` is how long it has been in that state, and `Rows` how many it has returned so far. A query that stays at `—`
  for minutes is the source scanning, often a filter on a column with no index.
- **Slowest finished.** The five slowest queries that ended, so a table that dominates the run stands out.

The tab's number is the queries in flight. Type to filter queries by table name; the count after the filter counts the
queries that match.

The screen only reads what the run already counts, so it sends nothing to the source and doesn't slow the run. See
[Progress](development.md#progress). The log lines that go to stderr, and `--debug=full`'s, wait until the screen
closes. `--tui` fails when stdout isn't a terminal, and only `run` takes it.

## `tapas plan`

`tapas plan` prints every table in the order tapas would run it, with the queries its samplers send. Without `--source`, it
doesn't connect. It writes the queries for MySQL, and it can't read the foreign keys, which the first line says. With
`--source`, it connects only to read the foreign keys and the schema, and writes the queries for that kind of database.
It then prints the schema warnings of [`tapas validate`](#tapas-validate) to stderr.

```
$ tapas plan tapas.example.yml --since '2 weeks'
foreign keys: not read, since --source wasn't given
5 tables, 7 samplers, 1 with a since
--since 2 weeks: limits 1 samplers
sanitize: 1 rules for every table, from tapas.example.yml

orders  (keeps id, user_id)
  tapas.example.yml sampler #4 (orders)
    SELECT * FROM `orders` WHERE `created_at` >= CURDATE() - INTERVAL 2 WEEK

users  (after orders; keeps id; sanitizes name: fake name)
  tapas.example.yml sampler #2 (users)
    SELECT * FROM `users` ORDER BY id DESC LIMIT 100
  tapas.example.yml sampler #3 (users)
    SELECT * FROM `users` WHERE (admin = 1)
  pulled in by orders.user_id
    SELECT * FROM `users` WHERE `id` IN (<orders.user_id>)

phones  (after users; sanitizes number: fake phone)
  tapas.example.yml sampler #5 (phones)
    SELECT * FROM `phones` WHERE `user_id` IN (<users.id>)
…
```

- `<orders.user_id>` stands for the values found when the sample runs.
- Samplers that `deps` adds show up as "pulled in by".
- Tables in a cycle say so, and the samplers that run in rounds carry the mark "(in rounds)". When there are cycles, a
  line such as `cycles: 55 (123 tables)` counts them and the tables they hold.
- With [`sanitize:`](sanitization.md), a line counts the rules for every table, and each table lists its own rules,
  as in `users  (every row; sanitizes ssn: fake ssn, login: template user_{id})`.

### Size forecast

`tapas plan --source <URL>` ends the plan with the rows each table would add to the sample, largest first, and the total.
Use it to tune limits before a real run. It reads the source's catalog statistics only, never a row, and works with
MySQL and Postgres. Without `--source` there is nothing to estimate from, so it prints none.

```
$ tapas plan tapas.yml --since '2 weeks' --source mysql://user:secret@host/shop
…
forecast: rows each table adds to the sample, largest first (estimates from the source's statistics, not counts)
  ~33405 rows  events  tapas.yml sampler #3 (events)
  <=489 rows  users  pulled in by foreign key orders_ibfk_1  (upper bound)
  ~389 rows  orders  tapas.yml sampler #2 (orders)
  ~25 rows  countries  pulled in by foreign key users_ibfk_1
forecast: total <=34308 rows (an upper bound)
```

On that database a real run wrote 12509 events, 100 users, 400 orders and 25 countries.

Every number is a guess, and `<=` marks one that is only an upper bound. Each line names the sampler that adds the most
rows to its table. The rules:

| Sampler | Rows it adds |
|---|---|
| `limit: N` | the smaller of `N` and the table's estimate |
| `limit: all` | the table's estimate |
| `limit: { since: … }` | on MySQL, the optimizer's estimate for the query (the same `EXPLAIN` that `tapas plan --explain` runs); otherwise the table's estimate, as an upper bound |
| `of` | the parent sample's rows times the table's average rows per parent row (its estimate over the parent table's), never more than the table's estimate |
| `deps`, foreign keys | the rows of the child that point at it, never more than the table's estimate |

- Samplers on one table never add up past the table's estimate.
- A `where` isn't taken into account, so it can only make a number too high.
- In a cycle, each table starts from the rows its own samplers take, and the rows pulled in on top are an upper bound,
  since some are rows it took already.
- A table the source has no statistics for yet shows as `unknown`, and the total says it leaves those out. Run
  `ANALYZE TABLE` (MySQL) or `ANALYZE` (Postgres) to give it some.
- The statistics are as old as the last analyze, and the optimizer's guess for an unindexed range is rough, so expect to
  be off by a few times on a `since` limit.

### `--explain`

`tapas plan --source <URL> --explain` asks the source's optimizer how it would run each query that needs no values from a
parent, and lists the ones that scan a whole table, largest estimate first. Use it before a run on a large database, to
find a filter on a column with no index.

```
$ tapas plan tapas.yml --since '2 weeks' --source mysql://user:secret@host/shop --explain
…
explain: whole-table scans: 1 of 3 queries, largest first (the optimizer's row estimates)
  ~29000000 rows  tapas.yml sampler #4 (phone_numbers)
    SELECT * FROM `phone_numbers` WHERE (`created_at` >= CURDATE() - INTERVAL 2 WEEK OR `updated_at` >= CURDATE() - INTERVAL 2 WEEK)
explain: 2 queries need values from a parent, so they weren't explained
```

- It runs `EXPLAIN`, never `EXPLAIN ANALYZE`, so it reads no rows and changes nothing. It sends one `EXPLAIN` per query,
  up to `--connections` at a time.
- It flags a query when `EXPLAIN` shows `type: ALL`. A walk down an index, such as `ORDER BY id DESC LIMIT 100`, isn't a
  whole-table scan.
- The row count is the optimizer's estimate, which can be far off on a table whose statistics are stale.
- A query with an `IN (<parent.column>)` list can't be explained before the parent's rows are known, so tapas only
  counts those.
- It needs a `--source`, and works with MySQL only. Otherwise tapas refuses before it reads the config:
  `--explain needs --source`, or `--explain works with a MySQL source only, not Postgres`.

A scan it flags is a fact about your schema, not something tapas can fix. An index on the filtered columns turns it
into a range read.

## `tapas validate`

`tapas validate` checks that every config parses and plans without errors, then exits. Without `--source` it never
connects, and it needs no `--since`, so it suits CI.

```
$ tapas validate 'apps/**/tapas.yml'
valid: 5 tables, 7 samplers
```

It also prints tips for configs that work but do more than they need to. Each goes to stderr as a `warning:` line and
leaves the exit status at `0`, unless you pass `--strict`.

```
warning: config sampler #2 (users): deps users.country_id -> countries.id is not needed, since config sampler #1 (countries) keeps every row of countries
warning: config sampler #4 (users) adds nothing, since config sampler #3 (users) keeps every row of users
```

- A `deps` entry points at a table that keeps every row, so its rows are all there already.
- An unnamed sampler shares its table with one that keeps every row, so its rows add nothing. tapas skips it when it
  runs, so it costs nothing, but it clutters the config. A named sampler isn't flagged, since `of` can follow it. A
  `limit` with `since` doesn't count, since `--since` can narrow it.

Add `--strict` to fail on any tip. tapas still prints each one, then exits with status `1` and
`Error: --strict: 2 warnings found`.

A bad config fails with the usual error, such as `unknown field` or a `dep` on a table no sampler reads, and exit
status `1`. Rules that need the source's foreign keys, such as a `dep` that disagrees with one, are checked by a real
run, and by `tapas plan` or `tapas validate` with a `--source`.

### Checking the schema

With `--source`, `tapas validate` also reads the source's tables, columns and foreign keys, and warns about what the config
misses. It reads the catalogs only (`information_schema` on MySQL, `pg_class` and `pg_attribute` on Postgres) and never
a row, so it's safe on a large database. `tapas plan --source` prints the same warnings. `--source` also reads
`TAPAS_SOURCE_URL`, so with that set, `tapas validate` connects.

```
$ tapas validate tapas.yml --source "$TAPAS_SOURCE_URL"
warning: users.email looks like an email address, but no sanitize rule covers it; add a rule, or `keep` to leave it as it is
warning: audit_log: no sampler reaches this table, so the sample has none of its rows; add one, or write `limit: empty` to leave it out
warning: tapas.yml sampler #1 (orders): deps orders.user_id -> users.id repeats foreign key orders_user_fk, which tapas follows already
warning: tapas.yml sampler #2 (events): `limit: all` copies every row of events, which the source estimates at 5000000 rows
valid: 4 tables, 5 samplers
```

- **A sensitive column with no rule.** A column of a table the sample copies has a name that suggests an email, phone
  number, secret (password, token, key), person's name, date of birth, government ID or card number, and no
  [sanitize rule](sanitization.md#which-rule-wins) matches it. Any rule counts, `keep` too, so `email: keep` says the
  column is fine as it is. A name that only points at or describes such data, such as `email_id`, `phone_verified`,
  `has_password` or `token_count`, doesn't count. tapas reads names, never values, so a sensitive column with a plain
  name goes unnoticed.
- **A table no sampler reaches.** The source has a table that no sampler names, no `deps` or `of` leads to, and no
  followed foreign key pulls in, so the sample has none of its rows. Views and, on Postgres, partitions aren't tables.
  To leave a table out on purpose, give it a sampler with [`limit: empty`](configuration.md#limits).
- **A `deps` that repeats a foreign key.** The entry says what a foreign key of the source says too, and tapas follows
  the key anyway. With `--disable-foreign-keys` or `foreign_keys: false` the entry is the only thing that says it, so
  tapas doesn't warn.
- **A `limit: all` on a large table.** A sampler with `limit: all`, and no `where`, `of` or `since`, copies a table the
  source estimates at 1,000,000 rows or more. The estimate comes from the source's statistics (`TABLE_ROWS` on MySQL,
  `reltuples` on Postgres), so it can be stale, and Postgres has none until the table is first analyzed. A table with
  no estimate isn't flagged.

## The output

With `--target`, rows go straight into the database, as above. With `--output`, tapas writes to `<FILE>.partial` and
renames it to `<FILE>` only once the whole sample worked, so a failed run never leaves a file that looks complete. The
file has these parts.

- It starts with `SET NAMES utf8mb4` and `SET FOREIGN_KEY_CHECKS=0`, so tables load in any order. For Postgres, it sets
  `session_replication_role = replica` instead, which needs the privilege [`--target`](#--target) describes.
- It holds one multi-row `INSERT` per batch, with table names that carry no database or schema.
- It ends with `SET FOREIGN_KEY_CHECKS=1`. For Postgres, it moves the tables' sequences past the copied rows, then
  resets `session_replication_role`.
- It has no schema, `TRUNCATE` or `DROP`. Load it into a database with the schema and empty tables.

When `<FILE>` ends in `.gz`, tapas gzips the SQL as it writes it, so the uncompressed SQL never touches the disk.
Neither `mysql` nor `psql` reads gzip itself, so decompress on the way in.

```sh
tapas tapas.yml -o sample.sql.gz
gunzip -c sample.sql.gz | mysql -h host -u user -p shop
gunzip -c sample.sql.gz | psql -h host -U user shop
```

tapas uses gzip's fastest level, so compressing doesn't slow the run. The file is about a quarter of the plain SQL's
size.

Progress goes to stderr. Each run ends with the row count per table, the total and the time taken.

### Heartbeat

A slow query or a long cycle can keep the log quiet for hours. So every 60 seconds, while anything runs, tapas prints a
line with what is still running, longest first, the queries in flight and the rows written so far.

```
[3725.41s] still running: apps/shop/tapas.yml sampler #3 (orders) for 1h02m, cycle orders, users for 5m07s; 3 queries in flight; 1234567 rows written
```

It names the five that have run longest and counts the rest (`, and 2 more`). A duration reads `45s`, `5m07s` or
`1h02m`. The line stops when the extraction ends.

## Exit status

`0` means success. Anything else is an error, and tapas prints its cause, such as a typo in a config, a table that
doesn't exist, or a dropped connection. Errors name the file and sampler they came from, as in
`apps/shop/tapas.yml sampler #2 (orders)`.
