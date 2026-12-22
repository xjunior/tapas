# Command line

The reference for every tapas subcommand and flag, as `tapas <subcommand> --help` gives them. For the commands in use
on a real database, read the [tuning guide](tuning.md).

```text
tapas [run] <CONFIGS>... --source <URL> (-o <FILE> | --target <URL>) [OPTIONS]
tapas plan <CONFIGS>... [OPTIONS]
tapas validate <CONFIGS>... [OPTIONS]
tapas sanitize <CONFIGS>... --target <URL> (--yes --secret <TEXT> | --dry-run | -o <FILE>) [OPTIONS]
tapas init --source <URL> [-o <FILE>] [--force]
```

| Subcommand | Does |
| --- | --- |
| [`tapas run`](#tapas-run) | Extracts the sample into a SQL file or another database. The default. |
| [`tapas plan`](#tapas-plan) | Prints the tables and queries a run would use, and forecasts the sample's size. |
| [`tapas validate`](#tapas-validate) | Checks the configs, and with `--source`, compares them with the schema. |
| [`tapas sanitize`](#tapas-sanitize) | Sanitizes a database in place with the `sanitize:` rules, or writes the SQL that does. |
| [`tapas init`](#tapas-init) | Drafts a config from the source's schema. |

`run` is the default, so `tapas tapas.yml -o sample.sql` is `tapas run tapas.yml -o sample.sql`. A config file named
like a subcommand (`run`, `plan`, `validate`, `sanitize`, `init` or `help`) needs a path, as in `tapas run ./plan`.

`<CONFIGS>` are YAML files, or glob patterns in quotes, such as `'apps/**/tapas.yml'`, which tapas expands itself.

## `tapas run`

Extracts the sample into a SQL file or another database.

| Option | Default | Meaning |
| --- | --- | --- |
| `--source <URL>` | | The database to read. Required. Also read from `TAPAS_SOURCE_URL`. See [`--source`](#--source). |
| `--since <SPAN>` | | How far back samplers with a `since` limit reach. Required when one has. See [`--since`](#--since). |
| `-o`, `--output <FILE>` | | The SQL file to write, gzipped if it ends in `.gz`. Give this or `--target`. See [The output](#the-output). |
| `--target <URL>` | | The database to write into. Also read from `TAPAS_TARGET_URL`. See [`--target`](#--target). |
| `--transaction <MODE>` | `table` | With `--target`, when to commit: `table` or `run`. See [`--transaction`](#--transaction). |
| `--on-conflict <MODE>` | `skip` with `--target`, none with `--output` | What to do with a row the table has: `skip` or `update`. See [`--on-conflict`](#--on-conflict). |
| `--truncate` | | Empty the tables before the rows go in. Works with `--target` and `--output`. See [Preparing the tables](#preparing-the-tables). |
| `--create` | | Create the tables that don't exist before the rows go in. Works with `--target` and `--output`. See [Preparing the tables](#preparing-the-tables). |
| `--force-create` | | Drop the tables and create them again. Works with `--target` and `--output`. See [Preparing the tables](#preparing-the-tables). |
| `--connections <N>` | `8` | The most connections open to the source at once. See [`--connections`](#--connections). |
| `--chunk-size <N>` | `5000` | Values per `IN (...)` list. See [`--chunk-size`](#--chunk-size). |
| `--batch-rows <N>` | `500` | Rows per `INSERT` statement. See [`--batch-rows`](#--batch-rows). |
| `--max-rows <N>` | | Fail once the sample holds more than `<N>` rows. See [`--max-rows`](#--max-rows). |
| `--sanitize-seed <TEXT>` | | The text fake values start from. Also read from `TAPAS_SANITIZE_SEED`. See [`--sanitize-seed`](#--sanitize-seed). |
| `--disable-foreign-keys` | | Follow only the config's `deps` and `of`. See [`--disable-foreign-keys`](#--disable-foreign-keys). |
| `--debug[=<LEVEL>]` | | Show the values in errors. `--debug=full` also logs every query. See [`--debug`](#--debug). |
| `--tui` | | Show a live progress screen. See [`--tui`](#--tui). |

Giving both `--output` and `--target` is an error, and so is `--transaction` with `--output`. A `TAPAS_TARGET_URL` in
the environment doesn't count against `--output`: with `-o`, a run writes the file and ignores the variable, so
`--transaction` is still refused. Giving neither stops tapas with
`the following required arguments were not provided: --output <OUTPUT>`, though `--target` works as well.

### `--source`

The database to read, as a MySQL or Postgres URL. `plan`, `validate` and `init` take it too.

```sh
tapas tapas.yml --source mysql://user:password@host:3306/shop -o sample.sql
tapas tapas.yml --source postgres://user:password@host:5432/shop -o sample.sql
```

Every connection is read-only, so tapas can't change the source. Each query runs in its own transaction, at the
server's default isolation level. The sample is written for the same kind of database: MySQL gives you MySQL SQL, and
Postgres gives you Postgres SQL.

On Postgres, tapas reads the tables of the connection's current schema, the first one in its `search_path`. To pick
another, set it in the URL, as in `postgres://user:password@host:5432/shop?options=-c%20search_path%3Dsales`.

### Connection URLs

`--source` and `--target` take the same kind of URL.

- Percent-encode special characters in the user or password, such as `@` as `%40`.
- On MySQL, turn on TLS with query parameters, such as `?require_ssl=true&verify_ca=true&verify_identity=true`.
- On Postgres, tapas uses TLS whenever the server offers it, and checks the server's certificate against the public
  certificate authorities. `?sslmode=require` refuses a server without TLS, and `?sslmode=disable` turns TLS off. See
  [Limitations](limitations.md#connections).

A password on the command line is visible to anyone who runs `ps`, and it ends up in your shell history and CI logs.
Set the URL in an [environment variable](#environment-variables) instead.

### `--since`

A span of days, weeks, months or years, counted back from midnight today. `ever` keeps every row.

```sh
--since '10 days'
--since '2 weeks'
--since 3months
--since '1 year'
--since ever
```

A run needs `--since` as soon as any sampler has a `limit` with `since`, so a forgotten flag never copies whole tables.
Use `--since ever` when you do want everything. A span tapas doesn't know fails:

```text
error: invalid value '2 fortnights' for '--since <SINCE>': `2 fortnights` isn't a span like `2 weeks` or `3 months`, or `ever`
```

### `--target`

The database to write into, instead of a file. It must be the same kind as the source.

```sh
tapas tapas.yml --source mysql://user:password@host:3306/shop --target mysql://root@localhost:3306/shop_dev
```

- Its tables must already exist, unless you pass [`--create` or `--force-create`](#preparing-the-tables). Without
  `--truncate`, `--create` or `--force-create`, tapas only inserts: it never empties, creates or drops anything.
- Each table commits as it finishes, so a failed run keeps the tables that committed before the failure, and running it
  again completes the sample. Once the run fails, tapas sends nothing more to the target. [`--transaction run`](#--transaction) commits once instead.
- A target that has some of the sample already takes a re-run. Rows that clash on a key are skipped or overwritten, as
  [`--on-conflict`](#--on-conflict) says.
- Ctrl+C rolls back what isn't committed yet and closes the connection, then exits with status `130` and an error that
  says what was kept. tapas first lets the statement it's running finish, which can take a while if that statement waits on a lock.
  A second Ctrl+C stops waiting and exits with `130` too, and the target rolls back once it notices the closed connection.
- If the target closes the connection during a run (a `KILL`, a restart, a network drop), tapas notices at the next
  statement it sends, fails with `lost the connection to the target (…) while writing <table>`, and exits with
  status `4`. It doesn't wait for the source to finish the queries the failure cut off. See
  [Lost the connection to the target](tuning.md#lost-the-connection-to-the-target).
- Foreign-key checks are off for tapas's connection, so rows land in any order.
- tapas refuses a target of another kind, and a target that is the source:

  ```text
  Error: the target is the source database; tapas won't write into what it reads
  ```

  It checks twice, and nothing is emptied, created or written before both pass. First it compares the two URLs:
  the same host, port and database are the source whatever the user, the options, the host's letter case or a
  trailing dot, and on Postgres whatever the order of a list of hosts. Then, once connected, it asks both servers
  what they are, which also catches `localhost` against `127.0.0.1`, an alias and a tunnel. Another database on the
  same server is fine.

  A server that can't say what it is counts as another server, and the run's log says so:

  ```text
  [   0.01s] couldn't ask the source which database it is, so only the URLs told the target from the source
  ```

  For what the check can't tell, see [Limitations](limitations.md#output).

Postgres has no switch for foreign-key checks alone, so tapas sets `session_replication_role = replica`. That also
skips the target's ordinary triggers while it loads. It takes a superuser, or on Postgres 15 and later, a grant:

```sql
GRANT SET ON PARAMETER session_replication_role TO tapas_writer;
```

Before it commits, tapas moves the sequence of each `serial` and identity column past the column's highest value, so
rows your application inserts next don't clash with copied ones. MySQL's `AUTO_INCREMENT` does this by itself.

### `--transaction`

When a `--target` run commits.

`table`, the default, commits each table as it finishes. A table is finished when all its samplers are, and the tables
of a dependency cycle finish together, so they commit together. Once the run fails, or on Ctrl+C, tapas lets the
statement in flight finish, then sends nothing more: no queued statement and no queued commit. The tables that committed
before stay, and the rest rolls back. The error names them:

```text
hint: the target kept countries and users, committed before the run stopped, and rolled back the rest
```

A table whose commit still waited behind a slow writer counts as not committed. Fix the problem and run the same command again: the rows that are there are skipped or overwritten, and
the rest go in. Short transactions hold their locks briefly, queue fewer queries
behind them and roll back fast, which matters on a shared target.

`run` commits once, when the whole sample worked, so a failed run leaves the target as it was. The one transaction
holds its locks for the whole run and can take long to roll back. Use it when a half-loaded target is worse than a
locked one.

```sh
export TAPAS_SANITIZE_SEED="$(cat ~/.tapas-seed)"
tapas tapas.yml --since '2 weeks' --source mysql://user:password@host:3306/shop \
  --target mysql://root@localhost:3306/shop_dev
```

- `table` needs [`--sanitize-seed`](#--sanitize-seed) when the config has a `fake` rule, and tapas refuses to start
  without one, because a re-run with another seed would fake the same person differently. `value`, `template`, `keep`
  and `null` rules don't use the seed. Pass `--transaction run` if you can't give a seed.
- Statements of different tables interleave on the one connection, so a commit can include rows of tables that are
  still running. That's safe because every write is [idempotent](#--on-conflict): the re-run covers them.
- On Postgres, the sequences move past the copied rows only when the run ends well. After a failed run, run it again to
  finish them.

### `--on-conflict`

What an `INSERT` does with a row whose key the table already has. Neither mode fails the run. A `--target` run
defaults to `skip`. A SQL file defaults to plain `INSERT`s, which fail on the first row that exists.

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
- Give `--on-conflict skip` or `update` with `--output` to get the same clauses in the file, so you can load it onto
  rows that exist:

  ```sh
  tapas tapas.yml --source mysql://user:password@host:3306/shop -o sample.sql --on-conflict update
  ```

### Preparing the tables

Three options make the tables ready before the first row. They work with `--target` and with `--output`, and touch
only the tables the config samples or pulls in, in this order: drop, create, truncate.

| Option | What it does |
| --- | --- |
| `--truncate` | Empties each table, so the database ends up with only the sample. |
| `--create` | Creates each table that doesn't exist, as the source has it, and keeps the ones that do. With `--truncate`, it then empties all of them. |
| `--force-create` | Drops each table if it exists, then creates it again. Everything in it is lost. It refuses `--create` and `--truncate`. |

```sh
tapas tapas.yml --source mysql://user:password@host:3306/shop \
  --target mysql://root@localhost:3306/shop_dev --force-create
tapas tapas.yml --source mysql://user:password@host:3306/shop -o sample.sql --force-create
```

- MySQL tables come from `SHOW CREATE TABLE`, so they have every index and foreign key, and they get the source's
  triggers once their rows are in. See [MySQL triggers](#mysql-triggers).
- Postgres tables are built from the catalogs: the columns, their types, defaults and `NOT NULL`, identity columns (a
  `serial` becomes one) and the primary key, then the other indexes, the unique, check and exclusion constraints and
  the triggers, as `pg_get_indexdef`, `pg_get_constraintdef` and `pg_get_triggerdef` define them. The foreign keys go
  in once every table exists, since tables reference each other. All of it is there before the first row.
- On Postgres the rows go in under [`session_replication_role = replica`](#--target), so a trigger tapas made never
  fires on the sample's rows and no foreign key is checked. Every value lands as the source has it.
- tapas creates tables, not functions. Where the target lacks a trigger's function, it skips that trigger, makes the
  rest and logs what it skipped. It does the same with a foreign key to a table outside the plan that the target
  lacks, which takes [`foreign_keys: false`](configuration.md#foreign-keys) or a key into another schema:

  ```text
  [   0.03s] the target warns: tapas skipped the trigger users_audit of the table users: function audit() does not exist
  ```

  Loading a SQL file skips them the same way, and the client shows the line as a `WARNING`. Create the function and
  run with `--force-create` again to get the trigger. See [Limitations](limitations.md#output) for what else a
  Postgres table lacks.
- `--create` on Postgres adds nothing to a table that exists: no index, constraint, trigger or foreign key. A new
  table's foreign key to a table that was kept needs that table to hold the unique key it references, or the run
  fails.
- Postgres refuses to drop or truncate a table that a table outside the plan references, whether tapas runs the
  statement or you load the file. Add that table to the plan, or drop its foreign key first.
- With `--target`, MySQL commits `CREATE`, `DROP` and `TRUNCATE` as they run. With [`--transaction run`](#--transaction), a failed run
  rolls back the rows but not the tables. Postgres rolls back both.
- With `--target` and `--transaction table`, the default, the prepared tables are committed before the first row.
- A plan with many tables takes minutes here: MySQL answers one `SHOW CREATE TABLE` per table, and the target runs one
  statement per table. The log says what it does and, every 10 seconds, how far it got. With `--tui`, the
  [phase](#the-activity-tab) counts the same:

  ```text
  [   0.00s] reading the definitions of 1743 tables from the source
  [  10.12s] read 71 of 1743 table definitions
  …
  [ 250.70s] dropping and creating 1743 tables in the target
  [ 260.71s] ran 1162 of 1745 statements on the target
  [ 271.30s] the target's tables are ready
  ```

  No query for rows starts before the target's tables are ready.

  `--create` logs `creating 1743 tables in the target, unless they exist`, and `--truncate`
  `emptying 1743 tables in the target`. A SQL file gets the statements at once, so it logs only the reading.

With `--output`, the file gets the same statements between its header and the first `INSERT`, each ended with `;`,
under a comment that says so:

```sql
-- tapas: these statements drop, create or empty tables when this file is loaded.
DROP TABLE IF EXISTS `orders`, `users`;
CREATE TABLE `orders` (...);
CREATE TABLE `users` (...);
```

- **Loading the file runs them**, so loading it drops or empties those tables. Read it before you load it into a
  database you care about.
- Without `--truncate` or `--force-create`, loading the file onto rows the tables hold fails on the first duplicate,
  unless you give [`--on-conflict`](#--on-conflict). [Limitations](limitations.md#output) has the rest.
- The file has no `START TRANSACTION` or commit of its own: how the statements commit is up to the client that loads
  it.
- A Postgres file made with `--create` creates each table in a `DO` block, and notes the ones it made in a temporary
  table, `_tapas_created`, so that only those get foreign keys. Load the file over one session.

#### MySQL triggers

A MySQL table that tapas creates gets the triggers its source table has, after the last row. A trigger that existed
while the rows went in would fire on each of them, and could change a value or add rows to another table. So no
trigger fires on the sample, and every trigger fires on the rows you add later.

| Run | Triggers |
| --- | --- |
| `--force-create` | Every table of the plan gets its triggers, with `--target` and with `--output`. |
| `--create --target` | Only the tables the target lacked when the run started. A table that was there stays as it was, triggers included. |
| `--create --output` | None. Only the database that loads the file knows which tables the file makes, and MySQL has no statement that creates a trigger only then. The log and the file say how many were left out. |

A SQL file ends with them, under a comment. A body of several statements holds `;`, which the `mysql` client splits
on, so that trigger goes between `DELIMITER` lines, with a delimiter its body doesn't hold:

```sql
-- tapas: these statements create the triggers of the tables above, now that their rows are in.
SET @tapas_sql_mode = @@sql_mode;
SET sql_mode = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION';
CREATE TRIGGER `users_trim` BEFORE INSERT ON `users` FOR EACH ROW SET NEW.name = TRIM(NEW.name);
DELIMITER $$
CREATE TRIGGER `orders_audit` AFTER INSERT ON `orders` FOR EACH ROW BEGIN
  INSERT INTO audit (note) VALUES (NEW.id);
END
$$
DELIMITER ;
SET sql_mode = @tapas_sql_mode;
```

- **Load the file with the `mysql` client.** `DELIMITER` is the client's command, not the server's, so a tool that
  sends the file to the server as it is fails on that line.
- Each trigger is created under the `sql_mode` it has on the source, and fires in the same order.
- A trigger belongs to the user who creates it: tapas leaves out the source's `DEFINER`, who may not exist on the
  target, and whom only a privileged user may name. That user needs the `TRIGGER` privilege on the table, and on a
  server that writes a binary log, `SUPER` or `log_bin_trust_function_creators = 1`. If the trigger must run as
  someone else, create it again as that user.
- The source's user needs the `TRIGGER` privilege too. MySQL shows it no trigger of a table it lacks that on, so
  those tables arrive without them and nothing says so.
- Creating a trigger commits, as creating a table does. With `--target` and [`--transaction run`](#--transaction),
  the rows commit when the first trigger is created, so a trigger the target refuses fails the run with every row
  kept. The error says so.
- MySQL reads the tables a trigger's body names only when it fires. A trigger that writes to a table outside the
  plan is created, and fails the first `INSERT` that fires it on a target that lacks that table.
- `--create` gives a table its triggers in the run that makes it. A later `--create` run finds the table and adds
  none, also when that first run failed before it reached them. `--force-create` makes it again, triggers included.
- A trigger the target's table has already, on a table `--create` keeps or that only `--truncate` empties, fires on
  the sampled rows as on any other `INSERT`.

### Stuck transactions

A killed tapas (`kill -9`, a lost terminal or SSH session) can leave its transaction open on a server that hasn't
noticed the connection is gone. Its row locks then block your next run with `Lock wait timeout exceeded` (MySQL) or a
hang (Postgres). Look for the transaction on the target. Look on the source too, because a long read there can block
migrations.

On MySQL:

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

On Postgres:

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

### `--connections`

How many queries tapas runs on the source at once, each on its own connection. The rest wait for a connection, which
the [activity tab](#the-activity-tab) shows with a `○`. Lower it on a source others use; see
[Safe settings for a shared source](tuning.md#safe-settings-for-a-shared-source). `plan` takes it too, for its forecast
and `--explain` queries.

### `--chunk-size`

How many values go in one `IN (...)` list. A sampler that reads the rows belonging to rows already in the sample, or
the rows they point at, splits those values into chunks and sends one query per chunk. In the tuning guide's example
with `--since '3 months'`, 49,212 orders make `line_items` run 10 queries at the default 5000. Smaller chunks make
shorter queries, and more of them.

### `--batch-rows`

How many rows go in one `INSERT` statement, in a file or a target. A table's own
[`batch_rows`](configuration.md#wide-rows) replaces it. Lower it when a MySQL target refuses large statements with
`Packet is larger than max_allowed_packet`.

### `--max-rows`

A safety cap on the rows written across all tables, so a runaway cycle fails in minutes, not hours. Once a batch takes
the total over `<N>`, the run stops. The error gives the total, the table with the most rows so far, and the sampler
that was running:

```text
Error: cycle line_items, orders, payments

Caused by:
    0: tapas.yml sampler #9 (line_items)
    1: stopped after writing 10403 rows, over --max-rows 10000; orders has the most rows (6838)
```

It counts rows as the counts at the end of a run do, after tapas drops duplicates. `<N>` must be at least 1. tapas
counts per batch of `--batch-rows`, and queries run in parallel, so the total can pass `<N>` by a few batches. A failed
run discards a file like any other failure, but a `--target` run keeps the tables it committed, unless it has
[`--transaction run`](#--transaction).

### `--sanitize-seed`

Any text, which [fake values](sanitization.md#consistent-fakes) start from. With the same seed, the same original value
gets the same fake one in every run, so samples you take on different days line up.

```sh
export TAPAS_SANITIZE_SEED="$(cat /run/secrets/tapas-seed)"
tapas tapas.yml --since '2 weeks' -o sample.sql
```

Without it, each run picks its own seed, and fakes line up only within the run. A `--target` run that commits
[per table](#--transaction), the default, refuses to start without a seed when the config has a `fake` rule.

Treat the seed like a password, and keep it off the command line the same way. See
[Consistent fakes](sanitization.md#consistent-fakes) for why.

### `--disable-foreign-keys`

By default, tapas reads the source's foreign keys with one query, and follows them as well as the config's `deps`.
`--disable-foreign-keys` follows only the config's, and overrides `foreign_keys: true` in the config. See
[Foreign keys](configuration.md#foreign-keys). `plan` and `validate` take it too.

### `--debug`

`--debug`, which is `--debug=values`, shows the values in errors. `--debug=full` also logs every query.

Without it, tapas keeps the sample's values out of its errors, so they're safe in CI logs:

- When the source fails a query, the error shows each list of values as the column they come from, as `tapas plan`
  does.
- When the target refuses a statement, the error shows only its table and columns.
- When the database's own message quotes a value, `<hidden>` stands in for it: MySQL's
  `Duplicate entry '<hidden>' for key 'users.email'` and `Incorrect integer value: '<hidden>'`, and Postgres's
  `DETAIL: <hidden>` (which said `Key (email)=(…) already exists.`) and `invalid input syntax for type integer:
  "<hidden>"`.

```text
Error: reading addresses from the source (mysql://host:3306/shop)

Caused by:
    0: cycle addresses, users
    1: bad-where.yml sampler #2 (addresses)
    2: running SELECT * FROM `addresses` WHERE (no_such_column = 1) AND `user_id` IN (<users.id>)
    3: ERROR 1054 (42S22): Unknown column 'no_such_column' in 'where clause'
```

With `--debug`, a failed query shows its values. When the target refuses a statement, tapas runs its rows again one at
a time, and shows the first row the target refuses, with the target's reason:

```text
Error: writing users to the target (mysql://localhost:3306/shop_dev)

Caused by:
    0: running INSERT INTO `users` (`id`, `email`, `first_name`, `last_name`, `phone`, `date_of_birth`, `password_digest`, `country_id`, `referred_by_id`, `admin`, `created_at`, `updated_at`) VALUES
       (49, 'victor.schmidt.28lm5atp9utkj@example.com', 'Ivan', 'Baker', '592-555-0163', '1981-09-06', NULL, 12, NULL, 0, '2023-12-06 01:13:36', '2023-12-06 02:13:36')
       ON DUPLICATE KEY UPDATE `id` = `id`;
    1: ERROR 1048 (23000): Column 'password_digest' cannot be null

hint: the target kept countries, committed before the run stopped, and rolled back the rest
```

The rows are as tapas writes them, so [sanitized](sanitization.md) columns hold their replacements. If every row goes in
on its own, as when two rows of the statement clash with each other, the error shows the whole statement instead. On
Postgres, running the rows again takes a savepoint before each statement.

tapas runs the rows again only for a sampler's `INSERT`, and only while the connection is still open. A failure that
closed it, such as an `INSERT` over `max_allowed_packet` or a lost connection, shows the target's own error, and a
statement that prepares the tables shows in full.

`--debug=full` also logs each query as it finishes, so you can find the slow ones. Each line gives the query's place in
its sampler, its rows, its time once it had a connection, the wait for that connection, and its SQL with every value:

```text
[   0.02s] query 1/1 of tapas.yml sampler #3 (orders): 6838 rows in 0.01s, after waiting 0.00s for a connection: SELECT * FROM `orders` WHERE `created_at` >= CURDATE() - INTERVAL 2 WEEK
```

Write it as `--debug=full`, with the equals sign, so tapas doesn't read a config path after `--debug` as its level.

`tapas plan` and `tapas validate` read only the source and log no queries. Their `--debug` shows the values the source's
own message quotes, and `--debug=full` does the same.

`tapas sanitize --debug` shows only the values the database's own message quotes; a failed statement still names only
its table and slice. `tapas init` takes no `--debug`, so its errors always hide them.

### `--tui`

A live screen with the total, what the run does right now, and every table with how far its samplers got. It takes
over the terminal, so it needs one: without it, tapas stops with `--tui needs a terminal, but stdout isn't one`. If the
terminal can't be taken over, tapas stops before it opens the output, with
[`the progress screen can't start`](tuning.md#the-progress-screen-cant-start). It
opens on [`Activity`](#the-activity-tab), and the other tabs list the tables by state. This is a run into a target, a
moment after it started, on the `Running` tab:

```text
┌ tapas · MySQL → 127.0.0.1:3398/shop_dev ─────────────────────────────────────────────── 00:00:00 ┐
│ Total  █████████░░░░░░░░░░░░░░░░░░░░░  30%   3/16 samplers   175,413 rows                        │
│        tables: 3 done · 3 running · 3 waiting · cycles: 2 (5 tables)                             │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
 Activity 64  [Running 3]  Waiting 3  Done 3
 Filter: █   3 of 9
Table                                      Progress                %         Rows          Samplers
↻ line_items (cycle 1)                     ████████████████░░░░░░  round 1   124,136       0/1
↻ orders (cycle 1)                         ███████░░░░░░░░░░░░░░░  round 1   49,212        0/3
↻ payments (cycle 1)                       ░░░░░░░░░░░░░░░░░░░░░░  round 1   0             0/1
```

`✓` marks a finished table, `▶` a running one, `↻` a table in a [cycle](configuration.md#cycles), with its round, and
`·` a table that waits.

| Key | Does |
| --- | --- |
| `Tab`, `Shift+Tab` | Switch tabs: [`Activity`](#the-activity-tab), `Running`, `Waiting` and `Done`. |
| Letters | Filter the tables by name, within the tab. |
| `↑`, `↓` | Move. |
| `Enter` | Open a sidebar with each sampler of the table: its progress, the rows it returned and wrote, and what it waits on. |
| `Esc` | Close the sidebar, then clear the filter. When the run is done, `Esc` twice closes the screen. |
| `Ctrl+C` | Stop the run, as without `--tui`. A target rolls back what isn't committed. |

- The tab row counts the queries in flight under `Activity`, and the tables in each state under the others. `Running`
  includes the tables in a cycle, and `Done` includes the ones with nothing to extract. The header counts the cycles,
  and each table in one says which.
- Tables are listed in run order, parents before their children. The sidebar names a table's parents and children.
- tapas can't know how many rows a sampler will return before it runs, so the bars count queries, not rows. A sampler
  sits at the share of its queries that finished. With a row `limit`, it sits at the share of those rows already
  returned, if that's further along, so one long query still moves. A sampler with neither, such as `limit: all` in a
  single query, stays at 0% until it ends, and its row count is the only sign of life. A table is the average of its
  samplers, and the total the average of all of them. A table in a cycle shows its round instead.
- When the run succeeds, the screen stays up, frozen at the end, until you close it. tapas then prints the usual row
  counts. A failed run closes the screen at once, so you see the error.

The screen reads only what the run already counts, so it asks the source for nothing and doesn't slow the run. The log
lines, and `--debug=full`'s, wait until the screen closes.

#### The activity tab

`Activity` is the tab the screen opens on. It says what the run does this second: its phase, what it reads, and what it
writes. The other tabs say which tables wait and which run. The same run, a second later:

```text
 [Activity 41]  Running 2  Waiting 1  Done 6
 Filter: █   41 of 41
 Phase   extracting

 Reads                                                         Writes
 ● 5 running · ○ 33 waiting for a connection                   Now      addresses · running a statement for 0s
 ■ 3 waiting for the writer · 210 finished                     Queue    255/256 statements
                                                               Written  365 statements · 121,000 rows
 Table (chunk/of)                   For       Rows             Commit   last one 2s ago, took 0.1s
 ● addresses (4/45)                 0s        1,000
 ● addresses (11/45)                0s        1,000            Table                           Written      Waiting
…                                                              addresses                       40,000       5,000
 ■ addresses (5/45)                 1s        1,000            payments                        9,000        4,000
 ■ addresses (6/45)                 1s        1,000
…
 ○ addresses (12/45)                0s        —
 ○ addresses (13/45)                0s        —
…
 Slowest finished
 payments                    49/50       0s  1,000 rows
 payments                    48/50       0s  1,000 rows
```

From 120 columns, `Reads` and `Writes` sit side by side. On a narrower screen `Writes` sits below `Reads`, and on a short
one the slowest finished queries make room for the running ones.

- Phase: `starting` while tapas opens the output and reads the sanitized columns, `reading table definitions from the
  source: 71 of 1743` and `preparing the target's tables: 1162 of 1745 statements run` while it
  [prepares the tables](#preparing-the-tables), `reading primary keys` while it reads
  the keys of the tables that drop duplicates, `extracting`, `finishing` while the writer empties its queue and a
  target commits, and `finished` once the run worked. A long `finishing` means the target is still working through the
  rows.
- Reads: one line per query, oldest first, the running ones before the queued ones. A marker and its colour give the
  state: `●` (yellow) is running, `○` (grey) is queued for one of the `--connections` source connections, and `■`
  (magenta) is waiting for the writer. The name is the table, then `(chunk/chunks)` of its sampler. A query stays
  running until the writer has its last rows, so the count can pass `--connections` when the writer is slow. A query
  waiting for the writer holds a batch that needs room in the writer's full queue, so the source's rows stop until the
  writer catches up. A MySQL source shows such a query as `Sending to client`. `For` is how long it has been in that
  state, and `Rows` how many it has returned. A query that stays at `—` for minutes is the source scanning, often a
  filter on a column with no index.
- Slowest finished: the five slowest queries that ended, so a table that dominates the run stands out.
- Now: the table whose statement the writer runs and for how long, `making the tables ready for` the statements
  `--create` and `--truncate` send, `committing for` a target's commit, or `idle`. An idle writer while queries run
  means the source is the slow side.
- Queue: the finished `INSERT` statements waiting for the writer, out of the queue's size. A full queue adds `the
  queries wait for it`: the writer holds the run back.
- Written: the statements the writer ran, and the rows in them.
- Commit: with `--target` only. With `--transaction table`, when the last commit ended and how long it took, or `none
  yet`. With `--transaction run`, `once, when the run ends`. A line `Pending` counts the commits that wait for room in
  a full queue: their tables finished while the writer was behind, so the queries after them could start. A failure
  before the writer reaches them rolls those tables back with the rest.
- The table below lists the tables whose rows the queries handed over and the writer hasn't run yet, in the plan's
  order: `Written` is the rows it ran, `Waiting` the rows still ahead of it. The table it runs now is bold.

The tab's number counts the queries in flight. Typing filters the queries and the writer's tables by table name.

### The output

With `--output`, tapas writes to `<FILE>.partial`, and renames it to `<FILE>` only once the whole sample worked, so a
failed run never leaves a file that looks complete. For the same reason, `-o /dev/null` fails with
`creating /dev/null.partial`.

- On MySQL, the file starts with `SET NAMES utf8mb4;` and `SET FOREIGN_KEY_CHECKS=0;`, so tables load in any order, and
  ends with `SET FOREIGN_KEY_CHECKS=1;`.
- On Postgres, it starts by setting `session_replication_role = replica`, which needs the privilege
  [`--target`](#--target) describes. It ends by moving the tables' sequences past the copied rows, then
  `RESET session_replication_role;`.
- In between, it holds one multi-row `INSERT` per batch, with table names that carry no database or schema.
- It has no schema, `TRUNCATE` or `DROP`, unless you pass [`--create`, `--truncate` or `--force-create`](#preparing-the-tables). Without them, load it into a database that has the schema.

When `<FILE>` ends in `.gz`, tapas gzips the SQL as it writes it, at gzip's fastest level, so the plain SQL never
touches the disk. In the tuning guide's example, the gzipped file is about a third of the plain one. Neither `mysql`
nor `psql` reads gzip, so decompress on the way in:

```sh
tapas tapas.yml --since '2 weeks' -o sample.sql.gz
gunzip -c sample.sql.gz | mysql -h host -u user -p shop
gunzip -c sample.sql.gz | psql -h host -U user shop
```

### Progress and the heartbeat

A run prints everything to stderr, and nothing to stdout: a line as each step starts and ends, then the rows per table,
the total and the time:

```text
[   0.01s] products: done, 2000 rows
…
        8867  addresses
          25  countries
…
       59949  rows in 1.06s -> sample.sql
```

A slow query or a long cycle can keep the log quiet for a long time. So every 60 seconds, while anything runs, tapas
prints what is still running, longest first, the queries in flight and the rows written so far:

```text
[  60.00s] still running: slow.yml sampler #1 (countries) for 1m00s; 1 query in flight; 0 rows written
```

It names the five that have run longest, and counts the rest, as in `, and 2 more`. A duration reads `45s`, `5m07s` or
`1h02m`. The line goes on until the output finishes, so it covers the writer's last statements and commit too.

While the writer runs a statement or a commit, the line also says for how long, and how many statements wait behind it.
A run held up by a slow target or disk shows it there instead of looking idle:

```text
[ 120.00s] still running: shop.yml sampler #3 (orders) for 2m00s; 2 queries in flight; writer: one statement for 12s, 200 queued; 48000 rows written
```

It reads `writer: committing for …` during a commit, and leaves the writer out while it waits for statements.

## `tapas plan`

Prints every table in the order a run would take it, with the queries its samplers send, without reading any rows.

| Option | Default | Meaning |
| --- | --- | --- |
| `--source <URL>` | | Read the source's foreign keys and schema, write the queries for it, and forecast. Also `TAPAS_SOURCE_URL`. |
| `--since <SPAN>` | | Plan with this window, as a run would. See [`--since`](#--since). |
| `--explain` | | With a MySQL `--source`, list the queries that would scan a whole table. See [`--explain`](#--explain). |
| `--connections <N>` | `8` | The most connections for the forecast and `--explain`. |
| `--disable-foreign-keys` | | See [`--disable-foreign-keys`](#--disable-foreign-keys). |
| `--debug[=<LEVEL>]` | | Show the values the source quotes in an error. Both levels do the same here. See [`--debug`](#--debug). |

Without `--source`, it doesn't connect. It writes the queries for MySQL, and says it couldn't read the foreign keys:

```console
$ tapas plan tapas.yml --since '2 weeks'
foreign keys: not read, since --source wasn't given
4 tables, 4 samplers, 2 with a since
--since 2 weeks: limits 2 samplers

users  (sanitizes email: fake email)
  tapas.yml sampler #2 (users)
    SELECT * FROM `users` WHERE `created_at` >= CURDATE() - INTERVAL 2 WEEK

orders  (keeps id)
  tapas.yml sampler #3 (orders)
    SELECT * FROM `orders` WHERE `created_at` >= CURDATE() - INTERVAL 2 WEEK

line_items  (after orders)
  tapas.yml sampler #4 (line_items)
    SELECT * FROM `line_items` WHERE `order_id` IN (<orders.id>)

countries  (every row)
  tapas.yml sampler #1 (countries)
    SELECT * FROM `countries`
```

- `<orders.id>` stands for the values a run collects from the rows already sampled.
- `keeps id` names the columns tapas remembers for later queries, and `after orders` what the table waits for.
- Samplers added for a `deps` or a foreign key show as `pulled in by`. Tables in a cycle say so, and samplers that run
  in rounds carry `(in rounds)`. A line such as `cycles: 2 (5 tables)` counts the cycles and their tables.
- With [`sanitize:`](sanitization.md), each table lists its rules, as in `sanitizes email: fake email`.

With `--source`, it reads the source's foreign keys and schema, never a row, and writes the queries for that kind of
database. It ends with a forecast, and prints the [schema warnings](#tapas-validate) to stderr.

### Size forecast

`tapas plan --source` ends with the rows each table would add to the sample, largest first, and the total. It reads
the source's statistics only, on MySQL and Postgres.

```text
forecast: rows each table adds to the sample, largest first (estimates from the source's statistics, not counts)
  <=45728 rows  users  pulled in by foreign key users_referred_by_fk  (upper bound)
  <=27355 rows  orders  pulled in by foreign key line_items_order_fk  (upper bound)
  ~20517 rows  line_items  tapas.yml sampler #4 (line_items)
  <=2000 rows  products  pulled in by foreign key line_items_product_fk  (upper bound)
  ~25 rows  countries  tapas.yml sampler #1 (countries)
forecast: total <=95625 rows (an upper bound)
```

`~` marks a guess, and `<=` one that is only an upper bound. Each line names the sampler that adds the most rows to its
table. On that database a run wrote 6,839 users, 6,838 orders, 20,514 line items, 2,000 products and 25 countries.

| Sampler | Rows it adds |
| --- | --- |
| `limit: N` | The smaller of `N` and the table's estimate. |
| `limit: all` | The table's estimate. |
| `limit: { since: … }` | On MySQL, the optimizer's estimate for the query, from the `EXPLAIN` that `--explain` runs. Otherwise the table's estimate, as an upper bound. |
| `of` | The parent's rows in the sample, times the table's average rows per parent row, at most the table's estimate. |
| `deps`, foreign keys | The rows of the child that point at it, at most the table's estimate. |

- Samplers on one table never add up past the table's estimate.
- A `where` isn't taken into account, so it can only make a number too high.
- In a cycle, each table starts from the rows its own samplers take, and the rows pulled in on top are an upper bound.
- A table the source has no statistics for yet shows as `unknown`, and the total leaves it out. Run `ANALYZE TABLE`
  (MySQL) or `ANALYZE` (Postgres) to give it some.

[What the forecast can and can't tell you](tuning.md#what-the-forecast-can-and-cant-tell-you) compares it with real
runs.

### `--explain`

`tapas plan --source <URL> --explain` asks MySQL how it would run each query that needs no values from a parent, and
lists the ones that scan a whole table, largest estimate first. Use it before a run on a large database, to find a
filter on a column with no index.

```text
explain: whole-table scans: 2 of 3 queries, largest first (the optimizer's row estimates)
  ~48082 rows  tapas.yml sampler #2 (users)
    SELECT * FROM `users` WHERE `created_at` >= CURDATE() - INTERVAL 2 WEEK
  ~25 rows  tapas.yml sampler #1 (countries)
    SELECT * FROM `countries`
explain: 5 queries need values from a parent, so they weren't explained
```

- It runs `EXPLAIN`, never `EXPLAIN ANALYZE`, so it reads no rows and changes nothing. It sends one `EXPLAIN` per query,
  up to `--connections` at a time.
- It flags a query when `EXPLAIN` shows `type: ALL`. A walk down an index, such as `ORDER BY id DESC LIMIT 100`, isn't a
  whole-table scan.
- The row count is the optimizer's estimate, which can be far off on a table whose statistics are stale.
- A query with an `IN (<parent.column>)` list can't be explained before the parent's rows are known, so tapas only
  counts those.
- It needs a MySQL `--source`. Otherwise tapas stops before it reads the config, with
  `--explain needs --source, since the source's optimizer does the explaining` or
  `--explain works with a MySQL source only, not Postgres`.

A scan it flags is a fact about your schema, not something tapas can fix. An index on the filtered columns turns it
into a range read.

## `tapas validate`

Checks that every config parses and plans without errors, and prints a summary.

| Option | Default | Meaning |
| --- | --- | --- |
| `--strict` | | Fail on any warning. |
| `--source <URL>` | | Also compare the configs with the source's schema. Also `TAPAS_SOURCE_URL`. |
| `--since <SPAN>` | | Plan with this window, as a run would. |
| `--disable-foreign-keys` | | See [`--disable-foreign-keys`](#--disable-foreign-keys). |
| `--debug[=<LEVEL>]` | | Show the values the source quotes in an error. Both levels do the same here. See [`--debug`](#--debug). |

```console
$ tapas validate tapas.yml
valid: 4 tables, 4 samplers
```

Without `--source`, it never connects and needs no `--since`, so it suits CI. A bad config fails with the usual error,
such as `unknown field` or an `of` on a table no sampler extracts, and exit status 1. Rules that need the source's
foreign keys, such as a `deps` that disagrees with one, are checked with `--source`.

It prints tips for configs that work but do more than they need, as `warning:` lines on stderr:

```text
warning: tapas.yml sampler #2 (countries) adds nothing, since tapas.yml sampler #1 (countries) keeps every row of countries
warning: tapas.yml sampler #3 (users): deps users.country_id -> countries.id is not needed, since tapas.yml sampler #1 (countries) keeps every row of countries
```

With `--source`, it reads the source's tables, columns and foreign keys, never a row, and warns about:

- a column that looks sensitive, with no sanitize rule;
- a table no sampler reaches;
- a `deps` that repeats a foreign key;
- a `limit: all` on a table estimated at a million rows or more.

[What each warning means](tuning.md#what-each-warning-means) shows each one and its fix. `tapas plan --source` prints
the same warnings.

A warning leaves the exit status at 0, unless you pass `--strict`. Then tapas prints every warning, and exits with
status 1 and `Error: --strict: 2 warnings found`.

`tapas validate` doesn't check everything a run needs:

- It doesn't check that the tables you name exist, that sanitize rules name real columns, or the SQL in `where` and
  `order_by`. A run finds those.
- Without `--since`, it leaves out what the window adds, so it can miss an error such as a row limit on a sampler in a
  cycle. Give it the run's `--since`, or use `tapas plan`.

## `tapas sanitize`

Sanitizes a database in place with the `sanitize:` rules of your configs. It rewrites every table the rules cover, whole,
with `UPDATE`s: no sampling and no extraction. Use it on a full copy of production, such as a QA restore, so the rules
that clean a sample also clean the copy. [How it works](sanitization.md#sanitizing-in-place) explains the replacements.

It is destructive, so it makes you say what to do with the SQL. Choose one of these.

| Option | Meaning |
| --- | --- |
| `--yes` | Run the `UPDATE`s on `--target`. This changes its data for good, and needs `--secret`. |
| `--dry-run` | Print the SQL that `--yes` would run to stdout, and change nothing. |
| `-o`, `--output <FILE>` | Write the SQL to a script you run later. It lands on disk like a run's [`--output`](#the-output): through `<FILE>.partial`, gzipped when the path ends in `.gz`. |

| Option | Meaning |
| --- | --- |
| `--target <URL>` | The database to sanitize. Required. Also read from `TAPAS_TARGET_URL`. In every mode tapas reads its tables, columns and keys; only `--yes` writes. |
| `--secret <TEXT>` | The text that fakes start from. Needed with `--yes`. Also read from `TAPAS_SANITIZE_SECRET`. |
| `--transaction <run\|table>` | `run` (default) commits once, when every table worked, so a failure leaves the database as it was. `table` commits as each table finishes, so a failed run keeps the tables it finished and a re-run does the rest. |
| `--slice-rows <N>` | Rows per `UPDATE` for a table with a whole-number primary key. Default 50000. |
| `--debug` | Show the values the database quotes in an error, such as the key of a duplicate row. See [`--debug`](#--debug). |

```sh
tapas sanitize tapas.yml --target mysql://root@qa-db/shop --dry-run | less          # read what it would do
tapas sanitize tapas.yml --target mysql://root@qa-db/shop -o sanitize.sql           # or keep it as a script
TAPAS_SANITIZE_SECRET=... tapas sanitize tapas.yml --target mysql://root@qa-db/shop --yes
```

```console
$ tapas sanitize tapas.yml --target mysql://root@qa-db/shop --yes
sanitized 3 tables in 41.20s
```

- Samplers are ignored, so a file that has only `sanitize:` is enough.
- It refuses to start when a rule names a table or column the database lacks, when a reference follows a sanitized
  column, or when a rule can't hold in its column. A reference is a foreign key, or a `deps` or `of` in your configs.
  The messages are those of [Sanitization](sanitization.md#checks).
- A table is cut into slices by its primary key when that is one column of whole numbers. tapas reads those key values
  to find where each slice ends, never any other column. Another table is one `UPDATE`.
- Each finished table is noted in `_tapas_sanitized`, which tapas creates in `--target`. A second run skips the tables
  it finds there and says so, so a database is never sanitized twice. Drop the table to start over, after you restore
  the original data.
- The script and `--dry-run` never contain the secret. They `SET` it from a placeholder, `<your secret>`, that you
  replace before you run the script. A script run once is noted the same way, so a second run fails at the first
  table.
- Ctrl+C stops it, with status `130` and an error that says what was kept. While tapas only reads the database, it
  stops at once. Once it runs the `UPDATE`s, it first lets the one it's running finish, which can take a while on a
  large slice or behind a lock, and says so. Then it rolls back what isn't committed: everything with
  `--transaction run`, the table in flight with `--transaction table`, which keeps the tables that committed.

  ```console
  $ tapas sanitize tapas.yml --target mysql://root@qa-db/shop --yes --transaction table
  ^CCtrl+C: tapas rolls back once the statement it's running ends. Press Ctrl+C again to stop waiting
  Error: interrupted by Ctrl+C; accounts was committed and noted in _tapas_sanitized; a re-run skips it
  ```

  A second Ctrl+C stops waiting, for the statement or for the rollback, and exits with `130` too. The database then
  rolls back on its own, once it notices the closed connection. A Ctrl+C during a commit lets it land: after the last
  one the command finishes, and after a table's with `--transaction table` no other table starts.
- Losing the connection rolls back what isn't committed too.
- A failed statement names its table and its slice, but not the rules' expressions, and the hint says what was
  committed, here with `--transaction table`:

  ```text
  Error: sanitizing users on the target (mysql://qa-db:3306/shop)

  Caused by:
      0: running statement 2 of 5: UPDATE `users` SET … WHERE `id` <= 50000
      1: ERROR 1062 (23000): Duplicate entry '<hidden>' for key 'users.email'

  hint: accounts was committed and noted in _tapas_sanitized; a re-run skips it
  ```

## `tapas init`

Writes a starter config from the source's schema. It reads the catalogs only, never a row, so it's safe on a large
database.

| Option | Meaning |
| --- | --- |
| `--source <URL>` | The database to read. Required. Also read from `TAPAS_SOURCE_URL`. |
| `-o`, `--output <FILE>` | Where to write the config. Without it, the config goes to stdout, and nothing else is printed. |
| `--force` | Overwrite `<FILE>` when it exists. |

```console
$ tapas init -o tapas.yml
wrote tapas.yml (9 tables). Review it, then check it with:
  tapas validate tapas.yml --strict --source URL
```

Each choice in the draft has a comment saying why, such as
`# orders, ~199k rows, too many to keep whole: the rows within --since, by created_at.`, and the draft passes
`tapas validate --strict --source` with no warning.
[Drafting a config](configuration.md#drafting-a-config-with-tapas-init) explains its rules and their limits, and
[the tuning guide](tuning.md#2-edit-the-draft) what to review.

- An existing `<FILE>` stops tapas before it connects, with `tapas.yml already exists; pass --force to overwrite it`.
- A source with no tables is an error. On Postgres, check that the URL picks the schema you mean (see
  [`--source`](#--source)).
- Views, and on Postgres partitions, aren't tables, so the draft leaves them out and says so.

## Environment variables

| Variable | Flag | Used by |
| --- | --- | --- |
| `TAPAS_SOURCE_URL` | `--source` | `run`, `plan`, `validate`, `init` |
| `TAPAS_TARGET_URL` | `--target` | `run`, `sanitize` |
| `TAPAS_SANITIZE_SEED` | `--sanitize-seed` | `run` |
| `TAPAS_SANITIZE_SECRET` | `--secret` | `sanitize` |

```sh
export TAPAS_SOURCE_URL='mysql://user:password@host:3306/shop'
tapas tapas.yml --since '2 weeks' -o sample.sql
```

The flag wins when you set both. A set `TAPAS_SOURCE_URL` makes `plan` and `validate` connect, as `--source` would.
A run with `-o` ignores `TAPAS_TARGET_URL`, so you can keep it exported and still write a file:

```sh
export TAPAS_TARGET_URL='mysql://user:password@qa-db:3306/shop'
tapas tapas.yml --since '2 weeks' -o sample.sql   # writes sample.sql; the target is left alone
```

## Exit status

| Status | Means |
| --- | --- |
| `0` | Success, also when a reader closes stdout early, as `tapas plan \| head -1` does. |
| `1` | An error that isn't a database's, such as a bad config or `--strict` warnings. |
| `2` | A mistake on the command line, such as an unknown flag or a bad value. tapas prints the usage. |
| `3` | The source failed: connecting, reading, a URL that doesn't parse, or a database without tables. |
| `4` | The target failed, or the database `tapas sanitize` changes. |
| `130` | Ctrl+C stopped a run or a `tapas sanitize`. A shell reports the same for Ctrl+C before a run starts, which the signal ends. |

On any error, tapas prints where it happened (the source or the target, its host, port and database, and what it was
doing), its causes, naming the file and sampler when there is one, as in `tapas.yml sampler #2 (orders)`, and a
`hint:` when it recognises the cause. See [Troubleshooting](tuning.md#troubleshooting).

```sh
tapas tapas.yml --source "$SOURCE" --target "$TARGET"
case $? in
  3) echo "the source failed" ;;
  4) echo "the target failed" ;;
esac
```

## Upgrading from the mode flags

tapas 2.0 turned `--plan` and `--validate` into `tapas plan` and `tapas validate`, and `--explain` and `--strict`
belong to them now. The old flags fail with `unexpected argument '--plan' found`. Change
`tapas tapas.yml --validate --strict` to `tapas validate tapas.yml --strict`. A run needs no change.
