# Limitations

What tapas doesn't do, and what works differently than you might expect. Read it before you rely on a sample.

## Data

- Sanitization covers only the columns your rules match. tapas copies every other column, and `tapas validate` flags
  only the ones whose names [look personal](sanitization.md#checks). Check new columns against your
  [`sanitize:`](sanitization.md) rules, and keep the copy as protected as the source until you have.
- You can't sanitize a column that a reference follows. Changing it would break the reference. Sanitize the sensitive
  columns around it.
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
- `--create` and `--force-create` on Postgres make tables with columns and a primary key only. Add the other indexes,
  foreign keys, constraints and triggers with your own migrations. A column of a type the
  target lacks, such as an enum or an extension's type, makes the `CREATE TABLE` fail. A partitioned table is created
  as a plain table.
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
- tapas handles one Postgres schema, the connection's current one. See [`--source`](cli.md#--source) to pick it.
- A Postgres target needs to set `session_replication_role`, which takes a superuser or a grant. See
  [`--target`](cli.md#--target).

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
