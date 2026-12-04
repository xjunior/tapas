# tapas

Small plates of your production data.

[![CI](https://github.com/xjunior/tapas/actions/workflows/ci.yml/badge.svg)](https://github.com/xjunior/tapas/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/xjunior/tapas)](https://github.com/xjunior/tapas/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Every team wants the same thing. A database that feels like production, without being production. A full dump is too
big. `LIMIT 1000` leaves orders pointing at users who aren't there. And the script someone wrote two years ago stopped
working at the third migration.

tapas takes a sample of a MySQL or Postgres database and writes it to a SQL file, or straight into another database of
the same kind. You describe what you want in a bit of YAML. tapas works out the order, runs what it can in parallel,
and makes sure no row points at one that got left behind.

```sh
brew install xjunior/tap/tapas
tapas tapas.yml --since '2 weeks' --source mysql://user:password@host/shop -o sample.sql
```

## What you get

- Samplers say what to take. Use plain SQL, a time window, a row limit, or "whatever belongs to the rows I already
  have".
- References hold. `deps` pulls in every row your rows point at, and `of` takes the rows that belong to what's already
  in the sample. tapas also reads the source's foreign keys, so you only write the links the schema doesn't state.
- One config fits many sizes. Use `--since '2 weeks'` for a laptop and `--since '3 months'` for a review environment.
- Personal data disappears. tapas swaps emails, names, SSNs and more for fakes that look real. The same email gets the
  same fake everywhere it appears, so data that matched still matches.
- It runs fast. Independent tables, samplers and chunks run at once over a pool of read-only connections, and rows
  stream through instead of loading into memory.
- You see the queries first. `tapas plan` prints every query without touching the database, `tapas plan --explain` flags the ones MySQL would run as whole-table scans, and `tapas plan --source` forecasts how many rows each table adds to the sample.

## Install

On macOS or Linux, use Homebrew.

```sh
brew install xjunior/tap/tapas
```

Or use the install script. It picks the build for your system, checks its checksum and installs it into
`/usr/local/bin`, or `~/.local/bin` when that isn't writable. Set `TAPAS_INSTALL_DIR` to choose another folder.

```sh
bash -c "$(curl -fsSL https://tapas.softlol.com/install.sh)"           # the latest release
bash -c "$(curl -fsSL https://tapas.softlol.com/install.sh)" _ 1.3.0   # a specific version
```

Or use Docker. The image is a small Alpine one and works with both MySQL and Postgres. Mount your config and
output folder at `/work`.

```sh
docker run --rm -v "$PWD:/work" chjunior/tapas --help
```

You can also download a build from the [releases](https://github.com/xjunior/tapas/releases). There are builds for
Linux (x86_64 and arm64, static) and macOS (Apple silicon and Intel), and each one has a SHA-256 checksum.

Or build it yourself with Rust 1.89 or newer.

```sh
cargo install --git https://github.com/xjunior/tapas
```

## Quick start

Start from a draft of your schema, or write the YAML yourself. To draft one, run `tapas init`. It reads the
catalogs, never a row, and writes a `tapas.yml` with a comment on every choice. Edit it, then check it.

```sh
tapas init --source mysql://user:password@host:3306/shop -o tapas.yml
tapas validate tapas.yml --strict --source mysql://user:password@host:3306/shop
```

See [`tapas init`](docs/cli.md#tapas-init) for what it chooses and why. To write the YAML yourself, say what you want.

```yaml
# tapas.yml
samplers:
  - table: countries
    limit: all                    # every country

  - table: orders
    limit: { since: created_at }  # orders placed within --since
    deps:
      user_id: users.id           # plus the users who placed them

  - table: users
    where: admin = 1
    limit: all                    # plus every admin
    deps:
      country_id: countries.id    # each user brings their country

  - table: line_items
    of:
      order_id: orders.id         # the items of those orders
```

Look at the plan first. Then run it and load the result.

```sh
tapas plan tapas.yml --since '2 weeks'
tapas run tapas.yml --since '2 weeks' --source mysql://user:password@host:3306/shop -o sample.sql
mysql shop_dev < sample.sql
```

Or skip the file and write straight into another database.

```sh
tapas tapas.yml --since '2 weeks' \
  --source mysql://user:password@host:3306/shop \
  --target mysql://root@localhost:3306/shop_dev
```

Postgres works the same way with `postgres://` URLs.

```sh
tapas tapas.yml --since '2 weeks' --source postgres://user:password@host:5432/shop -o sample.sql
psql shop_dev -f sample.sql
```

Know these before you start.

- tapas writes `INSERT` statements only, so the target needs its schema already.
- A target takes a re-run: rows it already has are skipped, or overwritten with `--on-conflict update`. Each
  table commits as it finishes, so a failed run keeps its progress. `--transaction run` commits once instead. See
  [Command line](docs/cli.md#--transaction).
- Source and target must be the same kind of database.
- tapas follows foreign keys by default. To follow only the `deps` you wrote, add `foreign_keys: false` to the config
  or pass `--disable-foreign-keys`.
- Add `--tui` to watch the run on a live screen. It shows the total and every table's progress, with tabs, a tree of
  how tables feed each other, a filter, and an Activity tab with the queries running right now and the writer's queue.
  See [Command line](docs/cli.md#--tui).
- You can keep passwords off the command line. See [Command line](docs/cli.md#connection-urls).

There's a fuller config in [tapas.example.yml](tapas.example.yml).

## Documentation

- [Configuration](docs/configuration.md) covers samplers, `of`, `deps`, foreign keys, names, time windows and cycles,
  plus [one file with every option](docs/configuration.md#everything-in-one-file).
- [Sanitization](docs/sanitization.md) shows how to replace sensitive values with fakes, fixed values or templates.
- [Command line](docs/cli.md) lists every subcommand and flag, [`tapas init`](docs/cli.md#tapas-init), the connection URLs and their environment variables, and what the
  output looks like.
- [How it works](docs/how-it-works.md) explains how a sample stays consistent. The internals are in
  [Development](docs/development.md#architecture).
- [Limitations](docs/limitations.md) lists what tapas doesn't do yet.
- [Development](docs/development.md) covers building, testing and releasing.

[CHANGELOG.md](CHANGELOG.md) lists what changed in each version.

## Contributing

Issues and pull requests are welcome. [Development](docs/development.md) covers building, running the tests and how
commits become releases. You need a MySQL and a Postgres for the tests, and Docker sets both up with one command. The rules we write
code by are in [`.agents/rules/`](.agents/rules).

## License

MIT. See [LICENSE](LICENSE).
