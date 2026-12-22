# Limitations

What tapas doesn't do, and what works differently than you might expect. Read it before you rely on a sample.

## Data

- Sanitization covers only the columns your rules match. tapas copies every other column, and `tapas validate` flags
  only the ones whose names [look personal](sanitization.md#checks). Check new columns against your
  [`sanitize:`](sanitization.md) rules, and keep the copy as protected as the source until you have.
- You can't sanitize a column that a reference follows. Changing it would break the reference. Sanitize the sensitive
  columns around it.
- A `bit` column, or a Postgres `bit varying` one, can't get a fake or a template, only `null` or a fixed `value`. See
  [Bit columns](sanitization.md#bit-columns).
- An [encrypted column](sanitization.md#encrypted-columns) takes only a fixed value, the same in every row, under
  `aes-256-gcm` or `aes-256-cbc`. tapas never decrypts, so it can't keep or fake what such a column held.
  It is written as text: a binary column, such as `bytea` or `VARBINARY`, gets that text's bytes, not the raw
  ciphertext.
- tapas doesn't scan free text. A `notes` column that mentions an email keeps it, unless a rule replaces the whole
  column.
- There is no single snapshot. Each query runs in its own transaction and sees the source as it is then. If the source
  changes during a run, the sample can have a row without the row it points at.
- References are only as good as the source. A row that points at a missing row points at nothing in the sample either.

## Output

- A SQL file holds only `INSERT`s, so the database you load it into needs every table already. A SQL file or a
  `--target` needs them too, unless you pass [`--create` or `--force-create`](cli.md#preparing-the-tables). Either way, each table needs every
  column the source has. A target that is behind on migrations refuses the rows: see
  [Unknown column](tuning.md#unknown-column).
- A table with no unique key, such as a log table with no primary key, can't clash, so each re-run onto a target adds
  its rows again. [`--on-conflict`](cli.md#--on-conflict) can only skip or overwrite a row that clashes on a key. Empty
  those tables first.
- `--create` and `--force-create` on Postgres make tables, not what they need from elsewhere. A trigger whose
  function the target lacks is [skipped with a warning](cli.md#preparing-the-tables), and so is a foreign key to a
  table outside the plan that the target lacks. A column, default, index or check that needs a type or function the
  target lacks, such as an enum or an extension's type, makes its statement fail. A partitioned table is created as a
  plain table. A trigger comes enabled the ordinary way, whatever `ENABLE ALWAYS`, `ENABLE REPLICA` or `DISABLE` the
  source gave it. Comments, privileges, owners and row security policies stay behind.
- `--create` and `--force-create` on MySQL bring the source's triggers over, but not into a SQL file written with
  `--create`, not onto a table `--create` keeps, and without their `DEFINER`. A trigger that names a table outside
  the plan fails when it fires. See [MySQL triggers](cli.md#mysql-triggers).
- A SQL file has plain `INSERT`s unless you give [`--on-conflict`](cli.md#--on-conflict), so loading it onto rows
  that exist fails on the first duplicate. Only `--truncate` and `--force-create` clear those rows, and only when you
  load the file.
- A SQL file made with `--truncate`, `--create` or `--force-create` holds `TRUNCATE`, `CREATE` or `DROP` statements, so
  loading it is destructive: it empties or drops those tables on the database it is loaded into.
- A failed `--target` run isn't all or nothing: the tables it finished stay. Run it again, with the same
  [seed](cli.md#--sanitize-seed), to finish. For all or nothing, use [`--transaction run`](cli.md#--transaction), which
  holds its locks for the whole run.
- Source and target must be the same kind of database. A MySQL source writes MySQL SQL and a Postgres source writes
  Postgres SQL. tapas refuses a target of the other kind.
- tapas [refuses a target that is the source](cli.md#--target), but it can only tell one server from another. A
  target that replicates to the source, or shares its storage, such as the primary of a replica you read, passes
  the check, and what tapas writes there reaches the source.
- A server that can't say what it is gets the URL comparison alone, so there `localhost` against `127.0.0.1`, an alias
  or a tunnel passes the check. The run's log [says when](cli.md#--target). MySQL is asked
  `SELECT @@server_uuid, @@hostname, @@port, DATABASE()`, and Postgres for `pg_postmaster_start_time()` and the
  database's `oid` in `pg_database`. Any user may run both on MySQL 8.4 and Postgres 18, but a compatible server can
  lack them: MariaDB has no `server_uuid`. Only a server that lacks or refuses the query counts: any other failure
  of it, such as a lost connection, stops the run before it writes.
- tapas handles one Postgres schema, the connection's current one. See [`--source`](cli.md#--source) to pick it.
- A Postgres target needs to set `session_replication_role`, which takes a superuser or a grant. See
  [`--target`](cli.md#--target).

## Sanitizing in place

- `tapas sanitize` makes fakes in SQL, so they differ from the ones `tapas run` makes for the same value. A sample and
  a database sanitized in place don't match each other, even with the same secret and seed.
- Sanitizing isn't idempotent: it replaces values with hashes, and hashing hashes gives other values. tapas notes each
  finished table in `_tapas_sanitized` and skips it next time. A database restored from a backup has no such note, and
  a table you empty or restore alone must be taken out of it by hand.
- Only a table with a one-column, whole-number primary key is cut into slices. Any other table is one `UPDATE`, which
  holds its locks and undo log until it ends. `--transaction run` holds them for the whole run.
- It reads the keys of the tables it slices, but no other column. Slices are read first and updated after, so a row
  inserted in between is still covered: the first and last slice have no outer bound.
- It does nothing for a table without a rule, and doesn't scan free text. Rules are the only definition of what to
  clean. The [checks](sanitization.md#checks) can't see a column that its name doesn't give away.
- A fake that needs more characters than its column holds is cut to fit, so a short column can end up with the same
  fake for two values.

## Connections

- Postgres TLS only trusts public certificate authorities. A server with a certificate from a private authority, such
  as Amazon RDS's, or one that signed its own certificate, fails the handshake, even with the default
  `sslmode=prefer`. tapas can't take a CA file yet. Only `?sslmode=disable` gets through, and it turns TLS off.

## Checks and forecasts

- `tapas validate` doesn't check everything a run needs, such as table and column names, or the SQL in `where`. See
  [`tapas validate`](cli.md#tapas-validate).
- The size forecast is an estimate from the source's statistics. It ignores `where`, and on Postgres it counts a
  `since` as the whole table. See
  [What the forecast can and can't tell you](tuning.md#what-the-forecast-can-and-cant-tell-you).
- `tapas plan --explain` needs a MySQL source. See [On Postgres](tuning.md#on-postgres).

## Configuration

- `tapas init` guesses from names, types and the source's row estimates, so its draft can be wrong. It can't see a
  column with a plain name that holds personal data, a column a table filters on, or what the data means. Review the
  draft. See [Drafting a config](configuration.md#drafting-a-config-with-tapas-init).
- There are no variables. `where` is plain SQL, and `--since` is the only value that changes per run.
- A `deps` entry can't point at a named sampler. Use `of` instead.
- tapas follows the foreign keys the database declares. A reference that exists only in your application needs a
  `deps` entry. tapas reads the keys of the connection's current schema, and ignores any key that points at another
  schema.
- tapas follows every foreign key from every table the sample reaches. You can't skip one key. Turn them all off with
  `foreign_keys: false` or `--disable-foreign-keys`, and write the `deps` you want.
- A sampler that runs in rounds can't have a row limit. `limit: all` and `limit: { since: … }` work, and `limit: 100`
  doesn't. See [Cycles](configuration.md#cycles).
- tapas tells apart the rows of a table without a primary key by all their values. Where it drops repeats, in a table
  with several samplers or in a cycle, two identical rows become one.
