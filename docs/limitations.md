# Limitations

What tapas doesn't do yet, and what works differently than you might expect.

## Data

- Sanitization only covers the columns you name. tapas copies any column that no rule matches. Check new columns
  against your [`sanitize:`](sanitization.md) rules, and keep the target as protected as the source until you have.
- You can't sanitize the columns that references follow. Changing them would break the reference. Sanitize the
  sensitive columns around them.
- tapas doesn't scan free text. A `notes` column that mentions an email keeps it, unless a rule replaces the whole
  column.
- There is no single snapshot. Each query sees the source as it is when the query runs. If the source changes during
  a run, the sample can catch a row without the row it was just given.
- References are only as good as the source. A row that points at a missing row points at nothing in the sample either.

## Output

- tapas doesn't create a schema. The target, a file or a database, needs every table already, with every column the
  source has. A target that is behind on migrations refuses the INSERTs, and tapas stops and shows the statement and
  the target's error, such as ``running INSERT INTO `users` (`id`, `name`) VALUES …`` and
  `Unknown column 'name' in 'field list'`. [`--debug`](cli.md#--debug) shows the row the target refused.
- A table with no unique key, such as a log table with no primary key, can't clash, so each re-run onto a target adds
  its rows again. [`--on-conflict`](cli.md#--on-conflict) can only skip or overwrite a row that clashes on a key. Empty
  those tables first.
- A SQL file always has plain `INSERT`s, whatever `--on-conflict` says, so loading it onto rows that exist fails on the
  first duplicate.
- A failed `--target` run isn't all or nothing: the tables it finished stay. Run it again to finish, and keep
  [`--on-conflict`](cli.md#--on-conflict) on so the rows already there are skipped or overwritten. For all or nothing,
  use [`--transaction run`](cli.md#--transaction), which holds its locks for the whole run.
- Source and target must be the same kind of database. A MySQL source writes MySQL SQL and a Postgres source writes
  Postgres SQL. tapas refuses a target of the other kind.
- tapas handles one Postgres schema. It reads and writes the tables of the connection's current schema. See
  [`--source`](cli.md#--source) to pick it.
- Postgres targets need `session_replication_role`, which takes a superuser or a grant. See
  [`--target`](cli.md#--target).

## Connections

- Postgres TLS only trusts public certificate authorities. A server with a certificate from a private authority, such
  as Amazon RDS's, or one that signed its own certificate, fails the handshake, even with the default
  `sslmode=prefer`. tapas can't take a CA file yet. Only `?sslmode=disable` gets through, and it turns TLS off.

## Configuration

- `tapas init` guesses from names, types and the source's row estimates, so its draft can be wrong. It can't see a
  column with a plain name that holds personal data, a column a table filters on, or what the data means. Review the
  draft. See [Drafting a config](configuration.md#drafting-a-config-with-tapas-init).

- There are no variables. `where` is plain SQL, and `--since` is the only value that changes per run.
- A `deps` sampler can't follow a named sampler. Use `of` instead.
- tapas follows the foreign keys the database enforces. A reference that exists only in your application needs a
  `deps` entry. tapas reads the keys of the connection's current schema and ignores any key that points at another
  schema.
- tapas follows a foreign key from every table the sample reaches. You can't skip a key to a table you'd rather leave
  out. Use `--disable-foreign-keys` and write the `deps` you want.
- A sampler that runs in rounds can't cap its rows. `limit: all` and `limit: { since: … }` work, and `limit: 100`
  doesn't.
- A table without a primary key needs rows that differ. tapas tells its rows apart by their whole values, so two
  identical rows are one.
