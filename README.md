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
tapas init --source mysql://user:password@host:3306/shop -o tapas.yml
tapas tapas.yml --since '2 weeks' --source mysql://user:password@host:3306/shop -o sample.sql
```

## What you get

- A draft to start from. `tapas init` reads your schema, never a row, and writes a config with a comment on every
  choice.
- Samplers say what to take. Use plain SQL, a time window, a row limit, or "whatever belongs to the rows I already
  have".
- References hold. tapas reads the source's foreign keys and brings every row your rows point at, so you only write
  the links the schema doesn't state.
- One config fits many sizes. Use `--since '2 weeks'` for a laptop and `--since '3 months'` for a review environment.
- Personal data disappears. tapas swaps emails, names, SSNs and more for fakes that look real. The same email gets the
  same fake everywhere it appears, so data that matched still matches.
- Sanitize a copy too. `tapas sanitize` applies the same rules in place to a full database, or writes them as a SQL
  script, so one `tapas.yml` defines what gets cleaned everywhere.
- You check before you run. `tapas validate` flags columns that look personal but have no sanitize rule, and tables
  nothing samples. `tapas plan` prints every query and forecasts the sample's size, without reading a row.
- It runs fast. Independent tables, samplers and chunks run at once over a pool of read-only connections, and rows
  stream through instead of loading into memory.

## Install

On macOS or Linux, use Homebrew.

```sh
brew install xjunior/tap/tapas
```

Or use the install script. It picks the build for your system, checks its checksum and installs it into
`/usr/local/bin`, or `~/.local/bin` when that isn't writable. Set `TAPAS_INSTALL_DIR` to choose another folder.

```sh
bash -c "$(curl -fsSL https://tapas.softlol.com/install.sh)"           # the latest release
bash -c "$(curl -fsSL https://tapas.softlol.com/install.sh)" _ X.Y.Z   # a specific version
```

Or use Docker. The image is a small Alpine one and works with both MySQL and Postgres. Mount your config and output
folder at `/work`.

```sh
docker run --rm -v "$PWD:/work" chjunior/tapas --help
```

You can also download a build from the [releases](https://github.com/xjunior/tapas/releases). There are builds for
Linux (x86_64 and arm64, static) and macOS (Apple silicon and Intel), and each one has a SHA-256 checksum. With
[cargo-binstall](https://github.com/cargo-bins/cargo-binstall), `cargo binstall --git https://github.com/xjunior/tapas tapas`
downloads the one for your system.

Or build it yourself with Rust 1.89 or newer. `--locked` builds it with the dependency versions CI tested.

```sh
cargo install --locked --git https://github.com/xjunior/tapas
```

## Quick start

Point tapas at the source once. The variable keeps the password off the command line.

```sh
export TAPAS_SOURCE_URL='mysql://user:password@host:3306/shop'
```

Then draft a config, check it, look at the plan, and run it:

```sh
tapas init -o tapas.yml                                 # draft a config from the source's schema
tapas validate tapas.yml --strict                       # check it against the source
tapas plan tapas.yml --since '2 weeks'                  # see what a run would read, and how much
tapas tapas.yml --since '2 weeks' -o sample.sql --tui   # run it, and watch
```

Read the draft before you validate it: every choice has a comment, and the sanitize rules are guesses from column
names. A config looks like this:

```yaml
samplers:
  - table: countries
    limit: all                    # every country
  - table: users
    limit: { since: created_at }  # the users who signed up within --since
  - table: orders
    limit: { since: created_at }  # the orders placed within --since, and the users who placed them
  - table: line_items
    of: { order_id: orders.id }   # the items of those orders
sanitize:
  tables:
    users:
      email: { fake: email }      # a fake address instead of the real one
```

Load the sample into a database that has your schema, since tapas writes only `INSERT`s:

```sh
mysql shop_dev < sample.sql
```

Or write straight into it with `--target`. A target run needs a [seed](docs/cli.md#--sanitize-seed) for its fakes, so
that a re-run fakes the same values:

```sh
openssl rand -hex 32 > ~/.tapas-seed   # once; keep it like a password
export TAPAS_SANITIZE_SEED="$(cat ~/.tapas-seed)"
tapas tapas.yml --since '2 weeks' --target mysql://root@localhost:3306/shop_dev
```

Postgres works the same way, with `postgres://` URLs and `psql shop_dev -f sample.sql`.

The [tuning guide](docs/tuning.md) takes these steps on a real database, from the draft to a small, safe sample.
There's a config with every option in [tapas.example.yml](tapas.example.yml).

## Documentation

| Read | When |
| --- | --- |
| [Tuning guide](docs/tuning.md) | You're setting tapas up: from a draft to a tuned config, on a worked example. |
| [Configuration](docs/configuration.md) | You're writing `tapas.yml`: every key, with examples. |
| [Sanitization](docs/sanitization.md) | You'll share a sample: how to replace personal data. |
| [Command line](docs/cli.md) | You need a subcommand or a flag: every option, the output and the exit status. |
| [How it works](docs/how-it-works.md) | You want to know how a sample stays consistent, and what to expect of a run. |
| [Limitations](docs/limitations.md) | Before you rely on it: what tapas doesn't do. |
| [Troubleshooting](docs/tuning.md#troubleshooting) | An error you don't understand. |
| [Development](docs/development.md) | You're changing tapas: building, testing, releasing, and how the code fits together. |

[CHANGELOG.md](CHANGELOG.md) lists what changed in each version.

## Contributing

Issues and pull requests are welcome. [Development](docs/development.md) covers building, running the tests and how
commits become releases. The tests need a MySQL and a Postgres, and Docker sets up both with one command. The rules
we write code by are in [`.agents/rules/`](.agents/rules).

## License

MIT. See [LICENSE](LICENSE).
