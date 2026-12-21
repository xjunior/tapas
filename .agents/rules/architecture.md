# Architecture

Two unit tests in `src/lib.rs` check the boundaries, and [`docs/development.md`](../../docs/development.md#architecture) describes each module.

## Modules
Keep this split:
- `config` reads and validates YAML.
- `plan` decides what to extract and in what order. It does no I/O.
- `schema` holds what the catalog says: tables, columns, types and keys. It is plain data.
- `sql` builds SQL text and does no I/O. It asks `Dialect` how each database spells it.
- `sanitize` turns the rules into a decision per column, replaces values, and plans what `tapas sanitize` does. It does no I/O.
- `advice` works out what `lint`, `forecast`, `explain` and `init` tell the user. It does no I/O.
- `db` holds everything one database does differently, and nothing else: one folder per database, and the types that pick one.
- `extract` runs queries and tracks state. Its tasks spawn and join through `schedule::Tasks`, and its locks are taken inside `KeyMemory`.
- `output` writes the sample.
- `progress` holds what a run reports: the board, the activity and the heartbeat. The engine reports through `RunReport`, a writer through `WriterReport`.
- `report` turns an error into what tapas prints.
- `command` runs each subcommand from its own file, wiring the rest together: it checks the inputs in one place, opens the source once, and returns what to print. Its dispatch prints it. A check that protects data, such as "the target isn't the source", sits on the path every caller takes, not only the command line's.
- `cli` defines the command line and checks how its flags combine.
- `main` only parses the CLI.

## Boundaries
- Pure modules name no module that does I/O, no runtime and no driver, and await nothing. `PURE` in `src/lib.rs` lists them, and `pure_modules_do_no_io` checks them.
- Only `src/db/` names a database. Outside it, no code names `mysql_async`, `tokio_postgres` or a `Dialect` variant, and `only_db_names_a_database` checks that. Where the databases differ, add an item to `Syntax`, for how SQL is spelled, or a function to each database's folder, and reach it through `Dialect`, `Source` or `Session`. Its doc comment says why the databases differ.
- The rule also holds inside strings, which those tests can't read: type names, error codes, SQLSTATEs and the settings a hint names stay in `db/<db>/`. Each `syntax.rs` maps its own type names to a `TypeFamily`, and callers `match` on the family, or on what it holds (`TypeFamily::holds`), naming every variant. Each `errors.rs` owns its codes and the hints that name its settings.
- Never loosen either test to fit a change: add no exemption, and take no file off `PURE`. When a file moves or a new module does I/O, update the tests' lists in the same PR.
- Dependencies between top-level modules point one way: when `a` uses `b`, nothing in `b` uses `a`, directly or through other modules. A change adds no cycle, and the cycles that exist are debt to remove, not a precedent. When two modules need the same thing, move it down to a module both may use. A type lives in the module of what it describes, not of its first user: what the catalog says (`ForeignKey`, `Column`, `TypeFamily`) lives in `schema`, whoever reads it.
- SQL text is built only in `sql` and `db`. No other module writes a SQL keyword into a string: it calls a `sql` function. Each statement shape has one builder, such as `sql::push_limit` or `sql/transaction.rs`.
- `command::dispatch` prints every error with `report::render`. An error never shows a URL's user or password, and shows a row's values only when `--debug` asks. A driver message that quotes a value is hidden in that database's `errors.rs`.

## One folder per database
- `db/mysql/` and `db/postgres/` hold the same files: `connect.rs`, `pool.rs`, `syntax.rs`, `rows.rs`, `catalog.rs`, `ddl.rs`, `session.rs` and `errors.rs`. Code for one database goes in the file of that name, so comparing the databases is a diff of two files. A new kind of difference adds the same file to both.
- What the databases share is written once, outside those folders: one `Source`, one `Session`, one writer loop, one `schema::Column`. Before copying a loop to the second database, split it into the shared part and the facts that differ, and put only those facts in each folder.
