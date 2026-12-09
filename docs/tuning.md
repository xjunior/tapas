# Tuning guide

This guide takes you from nothing to a `tapas.yml` that makes a small, complete and safe sample of your database. It
follows one database from start to finish, with the real commands and what they print. Read it when you set tapas up
for a new database, or when a sample is too big, too slow or missing rows. [Command line](cli.md) and
[Configuration](configuration.md) list every flag and key.

The whole loop is four commands:

```sh
tapas init -o tapas.yml                                 # draft a config from the source's schema
tapas validate tapas.yml --strict                       # check it against the source
tapas plan tapas.yml --since '2 weeks'                  # see what a run would read, and how much
tapas tapas.yml --since '2 weeks' -o sample.sql --tui   # run it, and watch
```

You draft once. Then you edit the config and repeat the other three, until the sample has what you need and nothing
personal.

- [The example](#the-example)
- Steps: [1. Draft](#1-draft-a-config) · [2. Edit](#2-edit-the-draft) · [3. Validate](#3-validate) ·
  [4. Plan](#4-plan) · [5. Run](#5-run) · [6. Tighten](#6-tighten-and-run-again) · [7. Load](#7-load-a-database) ·
  [8. Keep it in step](#8-keep-the-config-in-step-with-the-schema)
- Choices: [`limit: all`](#which-tables-take-limit-all) · [`since` or a row limit](#since-or-a-row-limit) ·
  [`deps` or `of`](#deps-or-of) · [Cutting a huge table](#cutting-a-huge-table)
- Reference: [The forecast](#what-the-forecast-can-and-cant-tell-you) · [Warnings](#what-each-warning-means) ·
  [A shared source](#safe-settings-for-a-shared-source) · [On Postgres](#on-postgres) ·
  [Troubleshooting](#troubleshooting)

## The example

A shop on MySQL 8.4:

| Table | Rows | Points at |
| --- | ---: | --- |
| `countries` | 25 | |
| `products` | 2,000 | |
| `schema_migrations` | 40 | |
| `users` | 50,000 | `countries`, and `users` through `referred_by_id` |
| `addresses` | 60,000 | `users`, `countries` |
| `orders` | 200,000 | `users`, and `addresses` through `shipping_address_id`, which has no foreign key |
| `line_items` | 600,000 | `orders`, `products` |
| `payments` | 200,000 | `orders` |
| `events` | 1,500,000 | `users` through `user_id`, which has no foreign key |

Of the time columns, only `orders.created_at` has an index.

Every command reads the source from `TAPAS_SOURCE_URL`, which keeps the password off the command line:

```sh
export TAPAS_SOURCE_URL='mysql://tapas:secret@127.0.0.1:3398/shop'
```

The steps are the same on Postgres. [On Postgres](#on-postgres) lists what differs.

## 1. Draft a config

```console
$ tapas init -o tapas.yml
wrote tapas.yml (9 tables). Review it, then check it with:
  tapas validate tapas.yml --strict --source URL
```

`tapas init` reads the source's catalogs, never its rows. It keeps small tables whole, hangs a table that nothing
points at off its parent with `of`, and gives the rest a `since` window, or their newest 100 rows when they have no
timestamp ([the rules](configuration.md#drafting-a-config-with-tapas-init)). It adds a sanitize rule for each column
whose name looks personal, and a comment on every choice:

```yaml
# tapas.yml, drafted by `tapas init` from the source's schema. No row was read: only its catalogs.
# It is a draft. Every choice has a comment saying why; review each one, then check
# the file with:
#   tapas validate tapas.yml --strict --source URL
# Some tables take the rows within --since, so a run needs it, for example:
#   tapas tapas.yml --since '2 weeks' -o sample.sql
#
# Row counts are the source's estimates. A table of up to 10000 rows is kept whole.
# Views are left out: tapas samples base tables.

# Every foreign key is written out below, as a `deps` or an `of`, so this file says in one
# place what the sample follows. Delete this line and those entries to follow the
# source's foreign keys instead.
foreign_keys: false

samplers:
  # countries, ~25 rows: kept whole.
  - table: countries
    limit: all
  # events, ~1.4M rows, too many to keep whole: the rows within --since, by created_at.
  - table: events
    limit: { since: created_at }
  # products, ~2k rows: kept whole.
  - table: products
    limit: all
  # schema_migrations, ~40 rows: kept whole.
  - table: schema_migrations
    limit: all
  # users, ~49k rows, too many to keep whole: the rows within --since, by created_at.
  # country_id -> countries: kept whole, so no deps needed.
  - table: users
    limit: { since: created_at }
    deps:
      - { referred_by_id: users.id }  # foreign key users_referred_by_fk
  # addresses, ~59k rows: nothing points at it, so it takes the rows of the users already sampled (`of`) and has no limit of its own.
  # country_id -> countries: kept whole, so no deps needed.
  - table: addresses
    of: { user_id: users.id }
  # orders, ~199k rows, too many to keep whole: the rows within --since, by created_at.
  - table: orders
    limit: { since: created_at }
    deps:
      - { user_id: users.id }  # foreign key orders_user_fk
  # line_items, ~598k rows: nothing points at it, so it takes the rows of the orders already sampled (`of`) and has no limit of its own.
  # product_id -> products: kept whole, so no deps needed.
  - table: line_items
    of: { order_id: orders.id }
  # payments, ~199k rows: nothing points at it, so it takes the rows of the orders already sampled (`of`) and has no limit of its own.
  - table: payments
    of: { order_id: orders.id }

# Review every rule below before you share a sample. Each column has a name that
# suggests personal data, and a rule is only a guess at what to do with it. Rules name
# a table and a column, so one like `email_id` is never touched by mistake. See
# docs/sanitization.md.
sanitize:
  tables:
    users:
      email: { fake: email }  # looks like an email address
      first_name: { fake: first_name }  # looks like a person's name
      last_name: { fake: last_name }  # looks like a person's name
      phone: { fake: phone }  # looks like a phone number
      date_of_birth: { fake: date_of_birth }  # looks like a date of birth
      password_digest: null  # looks like a secret; NULL, or `{ value: Redacted }` if the column is NOT NULL
```

## 2. Edit the draft

Read every comment. This draft needs four decisions.

### Follow the foreign keys, or list them

The draft starts with `foreign_keys: false` and writes each foreign key out as a `deps` or an `of`, so the file says in
one place what the sample follows. The cost: a foreign key that a later migration adds isn't followed until you add it
here too. To follow the source's foreign keys instead, delete `foreign_keys: false` and its comment, then validate:

```console
$ tapas validate tapas.yml --strict
warning: tapas.yml sampler #5 (users): deps users.referred_by_id -> users.id repeats foreign key users_referred_by_fk, which tapas follows already
warning: tapas.yml sampler #7 (orders): deps orders.user_id -> users.id repeats foreign key orders_user_fk, which tapas follows already
Error: --strict: 2 warnings found
```

Delete those two `deps` as well. The rest of this guide follows the foreign keys.

### Add the references the schema doesn't declare

`orders.shipping_address_id` points at `addresses`, but no foreign key says so, so the draft can't know. Without a
`deps`, an order can land without its address:

```yaml
  - table: orders
    limit: { since: created_at }
    deps:
      shipping_address_id: addresses.id  # no foreign key in the schema
```

`events.user_id` has no foreign key either. [Step 6](#6-tighten-and-run-again) deals with it.

### Fix rules that break a NOT NULL column

`password_digest: null` writes NULL, but the column is `NOT NULL`, so the target would refuse every user. Write a
value instead, as the draft's comment says:

```yaml
      password_digest: { value: Redacted }  # looks like a secret; the column is NOT NULL
```

### Cover what the column names don't show

The rules come from column names. `addresses.street`, `addresses.zip` and `payments.card_number` hold personal data
too, but their names don't say so, and neither the draft nor `tapas validate` flags them. Add their rules yourself:

```yaml
    addresses:
      street: { fake: street_address }
      zip: { fake: zip }
    payments:
      card_number: { fake: credit_card }
```

[Sanitization](sanitization.md) lists the rules and fakes.

## 3. Validate

```console
$ tapas validate tapas.yml --strict
valid: 9 tables, 10 samplers
```

`tapas validate` reads and plans the config without reading any rows. It catches a misspelled key, an `of` or `deps`
whose parent no sampler extracts, and a `deps` that contradicts a foreign key. With a source, it also warns about gaps
between the config and the schema, explained in [What each warning means](#what-each-warning-means). `--strict` makes
any warning fail the command, so CI can run it.

It doesn't check everything a run needs:

- Names and SQL: a table the source lacks, a sanitize rule on a missing column, and the SQL in `where` and `order_by`.
  A run checks the sanitize rules before it reads any rows. A missing table or bad SQL fails when the run sends the
  query.
- The window: without `--since`, it leaves out what the window adds, so it can miss an error such as a row limit inside
  a cycle. [`tapas plan`](#4-plan) with `--since` plans exactly what a run will.

## 4. Plan

`tapas plan` prints what a run would read, in order, without reading any rows. With a source it adds a forecast of the
sample's size, and with `--explain`, MySQL's view of each query. This shows the header, one table, and the end:

```console
$ tapas plan tapas.yml --since '2 weeks' --explain
9 tables, 15 samplers, 3 with a since
cycles: 2 (5 tables)
--since 2 weeks: limits 3 samplers

…

users  (cycle: addresses, users; after addresses, orders, users; keeps id, referred_by_id; sanitizes email: fake email, first_name: fake first_name, last_name: fake last_name, phone: fake phone, date_of_birth: fake date_of_birth, password_digest: value)
  tapas.yml sampler #5 (users)
    SELECT * FROM `users` WHERE `created_at` >= CURDATE() - INTERVAL 2 WEEK
  pulled in by foreign key users_referred_by_fk  (in rounds)
    SELECT * FROM `users` WHERE `id` IN (<users.referred_by_id>)
  pulled in by foreign key orders_user_fk
    SELECT * FROM `users` WHERE `id` IN (<orders.user_id>)
  pulled in by foreign key addresses_user_fk  (in rounds)
    SELECT * FROM `users` WHERE `id` IN (<addresses.user_id>)

explain: whole-table scans: 4 of 6 queries, largest first (the optimizer's row estimates)
  ~1493955 rows  tapas.yml sampler #2 (events)
    SELECT * FROM `events` WHERE `created_at` >= CURDATE() - INTERVAL 2 WEEK
  ~49542 rows  tapas.yml sampler #5 (users)
    SELECT * FROM `users` WHERE `created_at` >= CURDATE() - INTERVAL 2 WEEK
  ~2000 rows  tapas.yml sampler #3 (products)
    SELECT * FROM `products`
  ~25 rows  tapas.yml sampler #1 (countries)
    SELECT * FROM `countries`
explain: 9 queries need values from a parent, so they weren't explained

forecast: rows each table adds to the sample, largest first (estimates from the source's statistics, not counts)
  ~497936 rows  events  tapas.yml sampler #2 (events)
  <=49568 rows  users  pulled in by foreign key users_referred_by_fk  (upper bound)
  ~43338 rows  addresses  tapas.yml sampler #6 (addresses)
  <=34197 rows  orders  pulled in by foreign key line_items_order_fk  (upper bound)
  ~20517 rows  line_items  tapas.yml sampler #8 (line_items)
  ~6842 rows  payments  tapas.yml sampler #9 (payments)
  ~2000 rows  products  tapas.yml sampler #3 (products)
  ~40 rows  schema_migrations  tapas.yml sampler #4 (schema_migrations)
  ~25 rows  countries  tapas.yml sampler #1 (countries)
forecast: total <=654463 rows (an upper bound)
```

Read it from the top:

- 15 samplers, not the 9 you wrote: tapas adds one for each reference it follows, marked `pulled in by`. A sampler
  that follows a reference sends `IN` lists of the values already sampled, shown as `<users.referred_by_id>`.
- `cycles: 2 (5 tables)`: `addresses` takes the addresses of the users in the sample, and the foreign key
  `addresses.user_id` brings the user of every address in it, so each table depends on the other. `orders`,
  `line_items` and `payments` do the same. A cycle runs `in rounds`, until a round adds no rows.
- `keeps id, referred_by_id`: the columns tapas remembers for later queries. It never holds whole rows.
- `sanitizes …`: the rules that apply to the table.

`--explain` asks MySQL how it would run each query that needs no parent, and lists the ones that read a whole table.
`products` and `countries` are kept whole, so that's expected. `events` and `users` aren't: their `created_at` has no
index, so MySQL reads the whole table to find two weeks of rows. On a busy source, add the index or narrow the table
another way, as step 6 does for `events`.

The forecast estimates each table's rows from the source's statistics. `~` marks a guess, `<=` an upper bound. Here it
says `events` dominates. Step 5 compares it with the real counts, and
[What the forecast can and can't tell you](#what-the-forecast-can-and-cant-tell-you) says how far to trust it.

## 5. Run

```sh
tapas tapas.yml --since '2 weeks' -o sample.sql --tui
```

`--tui` draws a live screen. This is its end, on the Done tab, in a 100-column terminal:

```text
┌ tapas · MySQL → sample.sql ──────────────────────────────────────────────────────────── 00:00:00 ┐
│ Total  ██████████████████████████████ 100%   15/15 samplers   108,390 rows                       │
│        tables: 9 done · 0 running · 0 waiting · cycles: 2 (5 tables)                             │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
 Activity 0  Running 0  Waiting 0  [Done 9]
 Filter: █   9 of 9
Table                                      Progress                %         Rows          Samplers
✓ schema_migrations                        ██████████████████████  100%      40            1/1
✓ products                                 ██████████████████████  100%      2,000         1/1
✓ events                                   ██████████████████████  100%      55,885        1/1
✓ countries                                ██████████████████████  100%      25            1/1
✓ line_items (cycle 1)                     ██████████████████████  100%      20,514        1/1
✓ orders (cycle 1)                         ██████████████████████  100%      6,838         3/3
✓ payments (cycle 1)                       ██████████████████████  100%      6,838         1/1
✓ addresses (cycle 2)                      ██████████████████████  100%      8,864         2/2
✓ users (cycle 2)                          ██████████████████████  100%      7,386         4/4
```

The screen opens on Activity, and Tab switches to the tables by state. When the run is done, Esc twice closes the
screen. See [`--tui`](cli.md#--tui).

The sample has 108,390 rows, an 8.3 MB file. Next to the forecast:

| Table | Forecast | Sample |
| --- | ---: | ---: |
| `events` | ~497,936 | 55,885 |
| `users` | <=49,568 | 7,386 |
| `addresses` | ~43,338 | 8,864 |
| `orders` | <=34,197 | 6,838 |
| `line_items` | ~20,517 | 20,514 |
| `payments` | ~6,842 | 6,838 |
| Total | <=654,463 | 108,390 |

The sample has two problems:

- `events` is half of it, and most of those events belong to users who aren't in it, because nothing ties
  `events.user_id` to the sampled users.
- You'll want every admin in the copy, so you can sign in, whatever `--since` picks.

## 6. Tighten, and run again

Narrow `events` to the users in the sample:

```yaml
  # events, ~1.4M rows: only the recent events of the users in the sample.
  - table: events
    of: { user_id: users.id }
    limit: { since: created_at }
```

With `of` and a `since` together, a row must belong to a sampled user and fall within `--since`. The query now reads
`events` by `user_id`, which has an index.

Add the admins with a second sampler on `users`. A row that both samplers pick is written once:

```yaml
  # Every admin too, so you can sign in to the copy.
  - table: users
    where: admin = 1
    limit: all
```

Validate, and run without the screen:

```console
$ tapas validate tapas.yml --strict
valid: 9 tables, 11 samplers
$ tapas tapas.yml --since '2 weeks' -o sample.sql
[   0.01s] tapas.yml sampler #3 (products): running 1 queries
…

        8867  addresses
          25  countries
        7438  events
       20514  line_items
        6838  orders
        6838  payments
        2000  products
          40  schema_migrations
        7389  users
       59949  rows in 1.06s -> sample.sql
```

Without `--tui`, tapas logs each step to stderr, then prints the rows per table. The sample fell to 59,949 rows and
4.3 MB. `events` went from 55,885 rows to 7,438, all of users in the sample, and `users` gained the admins.

The forecast went the other way, to `<=1661943` rows. It can't tell what a `where` keeps, so the admins' sampler
counts as all of `users`, and `events` inherits that through `of`. The real counts are what matter.

To choose the window, try a wider one with the screen, which opens on the Activity tab:

```sh
tapas tapas.yml --since '3 months' -o sample-3m.sql --tui
```

```text
┌ tapas · MySQL → sample-3m.sql ───────────────────────────────────────────────────────── 00:00:01 ┐
│ Total  ████████████████████████████░░  94%   15/16 samplers   459,536 rows                       │
│        tables: 8 done · 1 running · 0 waiting · cycles: 2 (5 tables)                             │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
 [Activity 10]  Running 1  Waiting 0  Done 8
 Filter: █   10 of 10
 Phase   extracting

 Reads
 ● 8 running · ○ 2 waiting for a connection
 ■ 0 waiting for the writer · 68 finished

 Table (chunk/of)                                                           For       Rows
 ● events (10/10)                                                           0s        15,000
 ● events (5/10)                                                            0s        13,500
…
 ○ events (3/10)                                                            0s        —
 ○ events (1/10)                                                            0s        —
 Slowest finished
 payments                    9/10        0s  5,000 rows
 payments                    5/10        0s  5,000 rows
…
 Writes
 Now      idle
 Queue    0/256 statements
 Written  1,026 statements · 459,536 rows

 Nothing waits for the writer.
```

tapas runs at most `--connections` queries at once, 8 by default, and the rest wait for a connection. Slowest finished
lists the queries that took longest, which is where to look for a missing index. The three-month sample has 687,096
rows. Pick the shortest window that has the data you work with.

## 7. Load a database

tapas writes `INSERT`s only, so the target needs its tables first: load your schema, or run your migrations. Then:

```console
$ openssl rand -hex 32 > ~/.tapas-seed   # once; keep it like a password
$ export TAPAS_SANITIZE_SEED="$(cat ~/.tapas-seed)"
$ tapas tapas.yml --since '2 weeks' --target mysql://root:tapas@127.0.0.1:3398/shop_dev
…
       59949  rows in 1.10s -> 127.0.0.1:3398/shop_dev
```

A target commits each table as it finishes, so a failed run keeps the tables that committed before the failure. Run the same command again
to complete it: rows the target already has are skipped. That works only if every run fakes a value the same way, so
with `fake` rules a target run needs [`--sanitize-seed`](cli.md#--sanitize-seed), here from `TAPAS_SANITIZE_SEED`.
[`--transaction run`](cli.md#--transaction) loads all or nothing instead.

## 8. Keep the config in step with the schema

A migration adds `users.recovery_email` and a `gift_cards` table. The config still runs, but it copies
`recovery_email` as it is, and the sample has no gift cards. `tapas validate` catches both:

```console
$ tapas validate tapas.yml --strict
warning: users.recovery_email looks like an email address, but no sanitize rule covers it; add a rule, or `keep` to leave it as it is
warning: gift_cards: no sampler reaches this table, so the sample has none of its rows; add one, or write `limit: empty` to leave it out
Error: --strict: 2 warnings found
```

Fix both, and cover `gift_cards.code`, which spends like cash although its name doesn't say so:

```yaml
samplers:
  # …
  # The gift cards of the users in the sample.
  - table: gift_cards
    of: { user_id: users.id }

sanitize:
  tables:
    users:
      # …
      recovery_email: { fake: email }
    # …
    gift_cards:
      code: { template: "GC{id}" }  # spends like cash, but its name doesn't say so
```

```console
$ tapas validate tapas.yml --strict
valid: 10 tables, 12 samplers
```

Run `tapas validate tapas.yml --strict` in CI, against the database your test suite migrates, so a migration like this
fails the build instead of leaking into a sample. The lint reads only the schema, so an empty database works. Only the
warning about a large `limit: all` needs a real database's row estimates.

## Choosing a limit

### Which tables take `limit: all`

Keep a table whole when it's small and other tables point at it, or when your app needs all of it: lookups such as
`countries` and `products`, settings, feature flags, and `schema_migrations`, so your app doesn't see pending
migrations. A whole table costs one query, and every reference into it lands without a `deps`. That's what the draft
means by `kept whole, so no deps needed`.

Don't keep a large table whole. `tapas validate` warns from 1,000,000 estimated rows:

```text
warning: tapas.yml sampler #1 (events): `limit: all` copies every row of events, which the source estimates at 1488825 rows
```

### `since` or a row limit

`limit: { since: created_at }` takes the rows within the `--since` window, by that column. Use it for tables that grow
over time, such as `users`, `orders` and `events`:

- One flag sets the window for every table, so the tables agree: the orders of the last two weeks, and the users who
  placed them.
- You change the size per run, as in `--since '2 weeks'`, `--since '3 months'` or `--since ever`, without editing the
  config.
- The column needs an index, or the source reads the whole table to find the window. `tapas plan --explain` lists
  those queries.

A row limit, such as `limit: 100`, takes at most that many rows, in `order_by` order. Without `order_by`, the source
decides which rows. Use it for a table with no time column, or to cap a window:

```yaml
  - table: events
    of: { user_id: users.id }
    order_by: id DESC
    limit: { rows: 5000, since: created_at }   # at most the 5000 newest within --since
```

A row limit can't go on a sampler that depends on its own cycle, because a cycle runs in rounds. Use `of` or a
`since` there.

### `deps` or `of`

Both follow a reference, in opposite directions:

- `deps` goes from a row to the row it points at. An order brings its shipping address, so no reference in the sample
  points at a missing row. tapas does this for every foreign key already, so write a `deps` only for a reference the
  schema doesn't declare.
- `of` goes from the parent rows in the sample to their children: the addresses of the sampled users. It suits a table
  that nothing points at, whose rows matter only next to their parent.

An `of` and the foreign key back to its parent make a cycle. tapas runs it in rounds until a round adds nothing:

```text
[   0.10s] cycle addresses, users: round 1 added 2711 rows
[   0.10s] cycle addresses, users: round 2 added 2 rows
[   0.10s] cycle addresses, users: round 3 added 0 rows
```

[`of` and `deps`](configuration.md#of-and-deps) has more cases, such as references over several columns.

### Cutting a huge table

`events` has 1.5M rows. Each way to cut it, and what it gave with `--since '2 weeks'`:

| `events` sampler | Rows |
| --- | ---: |
| `limit: empty` | 0 |
| `of: { user_id: users.id }`, `order_by: id DESC`, `limit: { rows: 5000, since: created_at }` | 5,000 |
| `of: { user_id: users.id }`, `limit: { since: created_at }` | 7,438 |
| `order_by: id DESC`, `limit: 10000` | 10,000 |
| `limit: { since: created_at }` | 55,885 |
| `of: { user_id: users.id }` | 199,530 |
| `limit: all` | 1,500,000 |

- `limit: empty` leaves the table empty in the copy, on purpose, and stops the warning that no sampler reaches it.
- `of` alone takes every event the sampled users ever had: more than any window.
- A window alone takes the events of users who aren't in the sample.
- A row limit alone is quick and predictable, but its rows have nothing to do with the rest of the sample.

Wide rows, such as large JSON or text, can also make a table hard to load. See
[Wide rows](configuration.md#wide-rows) and the [packet error](#packet-is-larger-than-max_allowed_packet) below.

## What the forecast can and can't tell you

`tapas plan --source` estimates the rows each table adds from the source's statistics. It counts nothing, so it's fast
and safe on a large source, but it's a rough guide. `~` marks a guess, `<=` an upper bound.

It's good for:

- Finding the tables that dominate, and their order of magnitude.
- Pricing a `limit: all`: it's the table's estimate.
- An `of` table whose parent is well estimated: `line_items` was ~20,517 against 20,514 in the sample.
- A window on an indexed column, on MySQL. With `foreign_keys: false`, the draft's `orders` was ~6,838 against 6,838.

It can't see:

- What a `where` keeps. A sampler with a `where` counts as its whole table: the admins' sampler made `users` <=49,568
  against 7,389 in the sample.
- Past an inflated parent. An `of` table scales with its parent, so `events` went to ~1,488,825 against 7,438.
- A window on a column with no index. MySQL guesses a third of the table: `events` was ~497,936 against 55,885.
- Rows a cycle adds in rounds. Those show as upper bounds.
- Any window on Postgres. Each `since` counts as its whole table. See [On Postgres](#on-postgres).
- Recent changes, when the statistics are stale. Run `ANALYZE TABLE` on MySQL or `ANALYZE` on Postgres.

The real counts come from a run. Start with a short window, read the counts, and widen it.

## What each warning means

`tapas validate` prints these to stderr, and `--strict` makes it fail on any of them. The first four need a source,
because they compare the config with its schema. `tapas plan` prints those four too.

### Looks like … but no sanitize rule covers it

```text
warning: users.recovery_email looks like an email address, but no sanitize rule covers it; add a rule, or `keep` to leave it as it is
```

The column's name suggests personal data, and no rule matches it. Add a rule, or `keep` if the values aren't personal.
The check reads names only, so it misses what a name doesn't say, such as `street` or `card_number`.
[Checks](sanitization.md#checks) lists the names it knows and the ones it skips.

### No sampler reaches this table

```text
warning: gift_cards: no sampler reaches this table, so the sample has none of its rows; add one, or write `limit: empty` to leave it out
```

No sampler or reference reaches a table of the source, so the copy will have it empty. Add a sampler, or say that's
what you want:

```yaml
  - table: gift_cards
    limit: empty
```

### Repeats foreign key …, which tapas follows already

```text
warning: tapas.yml sampler #5 (users): deps users.referred_by_id -> users.id repeats foreign key users_referred_by_fk, which tapas follows already
```

The `deps` says what a foreign key already does. Delete it. To list every reference yourself instead, set
`foreign_keys: false`.

### `limit: all` copies every row of …

```text
warning: tapas.yml sampler #1 (events): `limit: all` copies every row of events, which the source estimates at 1488825 rows
```

The sampler copies a table that the source estimates at 1,000,000 rows or more. See
[Cutting a huge table](#cutting-a-huge-table).

### Adds nothing, or is not needed

```text
warning: tapas.yml sampler #2 (countries) adds nothing, since tapas.yml sampler #1 (countries) keeps every row of countries
warning: tapas.yml sampler #3 (users): deps users.country_id -> countries.id is not needed, since tapas.yml sampler #1 (countries) keeps every row of countries
```

A table kept whole needs nothing else: other samplers on it take no rows, and a `deps` into it brings nothing. Delete
them. These two need no source.

## Safe settings for a shared source

When others use the source too, such as a QA server or a replica, make tapas gentle on it:

```sh
tapas tapas.yml --since '2 weeks' -o sample.sql --connections 2 --chunk-size 1000
```

- [`--connections`](cli.md#--connections), 8 by default, is how many queries tapas runs on the source at once.
- [`--chunk-size`](cli.md#--chunk-size), 5000 by default, is how many values go in one `IN (...)` list. Smaller lists
  make shorter queries, so each holds the server for less time. There are more of them.
- tapas opens read-only sessions, runs each query in its own transaction, and leaves the isolation level at the
  server's default. Leave it there: `READ UNCOMMITTED` would let tapas copy rows that are later rolled back, so the
  sample could hold values that never existed and references to rows that don't.
- [`--transaction`](cli.md#--transaction) changes how tapas writes to a target, not how it reads the source. `table`,
  the default, commits each table as it finishes, so its locks are short and a rollback is quick. `run`, which you opt
  into, makes the load all or nothing, but holds its locks until the whole load commits.
- Tell your DBAs before a large run: when, how many connections, and the largest tables `tapas plan` shows.

## Timeouts tapas sets

tapas sets these on the connections it opens, so a run fails instead of hanging on a server that never answers, and a
long run isn't cut off while one side waits for the other. Where the driver reads the setting from a URL, a URL that
sets its own keeps it.

| Setting | tapas's value | Why | To set your own in the URL |
| --- | --- | --- | --- |
| Connect timeout | 30s, both sides | A host behind a firewall that drops packets would hang the run. | Postgres: `connect_timeout=10`, in seconds. MySQL: none, the driver reads no such option. |
| TCP keepalives | a probe after 60s idle, both sides | NAT gateways, load balancers and firewalls drop connections idle longer than their timeout, Azure's after 4 minutes. A probe a minute keeps the connection alive and costs nothing. | MySQL: `tcp_keepalive=30000`, in milliseconds. Postgres: `keepalives_idle=30`, in seconds, or `keepalives=0` to turn them off. |
| `net_write_timeout` | at least an hour, MySQL source | MySQL closes a query whose client stops reading for longer, 60s by default, and tapas stops reading while the target catches up. A higher value the server has stays. | None: the driver reads no session variable from a URL. |
| `idle_in_transaction_session_timeout` | 0 (off), Postgres target | The target's transaction sits idle while tapas waits for the source's rows. | `options=-c%20idle_in_transaction_session_timeout%3D10min` |

The limits:

- A Postgres URL that sets `keepalives_idle=7200`, the driver's own default, gets 60s: the driver can't tell it from
  no setting.
- The keepalive interval and the number of probes stay the system's.
- On Postgres the connect timeout covers opening the TCP connection; on MySQL it covers the whole handshake.

## On Postgres

The loop is the same. What differs:

- The forecast has no estimate for a window, so every `since` counts as its whole table:

  ```text
  forecast: rows each table adds to the sample, largest first (estimates from the source's statistics, not counts)
    <=1500000 rows  events  tapas.yml sampler #2 (events)  (upper bound)
    <=600000 rows  line_items  tapas.yml sampler #8 (line_items)  (upper bound)
  …
  forecast: total <=2612065 rows (an upper bound)
  ```

- `--explain` needs MySQL: `Error: --explain works with a MySQL source only, not Postgres`.
- `where` and `order_by` are SQL in the source's dialect. On a `boolean` column, write `where: admin`, not
  `where: admin = 1`. See [the error](#operator-does-not-exist-boolean--integer).
- A target needs a superuser, or on Postgres 15 and later `GRANT SET ON PARAMETER session_replication_role` to its
  user, because tapas turns off the target's foreign key checks while it loads. See
  [the error](#permission-denied-to-set-parameter-session_replication_role).

## Troubleshooting

The errors you're most likely to meet, as tapas prints them, and the fix. Each error starts with where it happened:
the source or the target, its host, port and database (never the user or password), and what tapas was doing. When
tapas recognises the cause, a `hint:` line says what to do.

### Connecting to the source or the target

```text
Error: connecting to the source (mysql://db.internal:3306/shop) to read its tables

Caused by:
    Connection refused (os error 61)

hint: nothing accepted the connection at db.internal:3306. Check the host and port in --source (or TAPAS_SOURCE_URL), and that the server is up and reachable from here
```

The hint depends on the cause:

- Nothing listens at the host and port: check them, and that the server is up.
- The connection timed out: a firewall, security group or VPN that isn't up. tapas gives up after 30 seconds; see
  [Timeouts tapas sets](#timeouts-tapas-sets).
- The host didn't resolve: check its spelling, and your VPN or DNS.
- `Access denied` (MySQL 1045) or `password authentication failed` (Postgres): check the user and password, and
  percent-encode special characters in the password: `@` as `%40`, `/` as `%2F`, `#` as `%23`. An unencoded `/` or `@`
  makes part of the password read as the host or the database, so tapas shows no location at all and says so.
- An unknown database: check the name at the end of the URL.
- A certificate that isn't from a public authority, such as Amazon RDS's: tapas trusts only public ones. On Postgres,
  `?sslmode=disable` connects without TLS, if your network allows it.

### Too many connections

```text
Error: connecting to the source (mysql://db.internal:3306/shop) to read users

Caused by:
    0: tapas.yml sampler #2 (users)
    1: running SELECT * FROM `users` WHERE (id % 3 = 0)
    2: ERROR 1226 (42000): User 'tapas' has exceeded the 'max_user_connections' resource (current value: 2)

hint: the source refused another connection; lower --connections, or raise max_connections or max_user_connections on it
```

tapas opens up to [`--connections`](cli.md#--connections) connections to the source, and one to the target. Lower
`--connections`, or ask the DBA for more.

### Lost the connection to the source

```text
Error: lost the connection to the source (mysql://db.internal:3306/shop) while reading orders

Caused by:
    0: tapas.yml sampler #3 (orders)
    1: running SELECT * FROM `orders` WHERE `user_id` IN (<users.id>)
    2: bytes remaining on stream

hint: the source server, or something between, closed the connection: a KILL, a restart, a failover, or a network or proxy timeout. Check the source's error log, then run again
```

The source closed a query's connection. Check its error log, then run again.

A slow target can cause it. A source query streams its rows to tapas, and while the target is slow to take them, tapas
stops reading. MySQL closes a connection that isn't read for longer than `net_write_timeout`, which tapas raises to an
hour (see [Timeouts tapas sets](#timeouts-tapas-sets)); a proxy or load balancer between may have a shorter idle
timeout. A Postgres `statement_timeout` cancels a query that runs too long either way. When the query had waited 10s or more for
the target, the hint says how long:

```text
hint: before this, the query waited 1m12s at once for the target to take its rows. tapas raises the source's net_write_timeout to an hour, so a proxy or load balancer between with a shorter idle timeout likely closed the connection, and the slow side is the target. Raise that idle timeout, or lower --connections so the target keeps up
```

Find out why the target is slow (a lock, a busy server), lower `--connections`, or have the timeout raised.

### Lost the connection to the target

```text
Error: lost the connection to the target (mysql://localhost:3306/shop_dev) while writing orders

Caused by:
    0: running INSERT INTO `orders` (`id`, `user_id`, `total`) VALUES …
    1: connection closed

hint: the target server, or something between, closed the connection: a KILL, a restart or a network drop. Check the target's error log
hint: the target kept countries and users, committed before the run stopped, and rolled back the rest
```

The second hint says what the target kept. With the default `--transaction table`, the tables that committed before
the failure stay, and running again completes the sample.

A target can also close a connection that waited too long for the source's rows. On Postgres, where the `--target`
URL sets a short `idle_in_transaction_session_timeout`, the reason shows:

```text
Error: lost the connection to the target (postgres://localhost:5432/shop_dev) while writing users

Caused by:
    0: running INSERT INTO "users" ("id", "email", "admin") OVERRIDING SYSTEM VALUE VALUES …
    1: FATAL: terminating connection due to idle-in-transaction timeout

hint: tapas keeps a transaction open on the target while it waits for the other side, and the idle_in_transaction_session_timeout the --target URL sets ended it. Raise it there, or leave it out and tapas turns it off
hint: the target kept countries, committed before the run stopped, and rolled back the rest
```

On MySQL the server's `wait_timeout`, or a proxy's idle timeout, does the same. When the connection had sat idle for
10s or more, the hint says how long.

### Can't tell whether this commit landed

```text
hint: tapas can't tell whether this commit landed; check those tables on the target before you run again
```

The connection was lost while the target committed, so the tables named in the error may or may not hold their rows.
Look at them before you run again. A re-run skips or overwrites rows that clash on a key, as
[`--on-conflict`](cli.md#--on-conflict) says, but a table without a unique key gets its rows twice.

### Have a limit with since

```text
Error: 3 sampler(s) have a limit with since, starting with tapas.yml sampler #2 (events). Pass --since, such as --since '2 weeks', or --since ever to keep every row
```

A run needs `--since` when a sampler has a `since`. `--since ever` takes every row.

### Unknown field

```text
Error: parsing tapas.yml

Caused by:
    samplers[0]: unknown field `limt`, expected one of `table`, `name`, `where`, `order_by`, `limit`, `of`, `deps`, `batch_rows` at line 3 column 5
```

A key is misspelled. The message lists the keys that fit there. See [Configuration](configuration.md).

### No sampler extracts …

```text
Error: tapas.yml sampler #1 (line_items): line_items.order_id depends on orders.id, but no sampler extracts orders
```

An `of` names a parent table that no sampler extracts. Add a sampler for the parent. A `deps` needs none, since it
pulls in the rows it points at.

### A row limit can't be used on a sampler that depends on its own cycle

```text
Error: tapas.yml sampler #7 (addresses): a row limit can't be used on a sampler that depends on its own cycle (addresses, users), because it runs in rounds
```

Drop the row limit, or use `since`. `tapas validate` shows this only with `--since`, so check with `tapas plan` or
`tapas validate --since`.

### Foreign key … says it points at …

```text
Error: tapas.yml sampler #1 (orders): orders.user_id points at addresses.id, but foreign key orders_user_fk says it points at users.id
```

A `deps` contradicts a foreign key. Fix the `deps`, or delete it, since tapas follows the foreign key anyway.

### Can't be sanitized, because a reference follows it

```text
Error: tapas.yml sanitize.columns.*_id: orders.user_id can't be sanitized, because a reference follows it. Add `user_id: keep` under sanitize.tables.orders
```

Changing a column that a reference follows would break the reference. Add the `keep` the message gives.

### Has no column

```text
Error: tapas.yml sanitize.tables.users.emial: users has no column emial
```

A sanitize rule names a column the table lacks. Fix the name. A run checks this before it reads any rows;
`tapas validate` doesn't.

### Table doesn't exist

```text
Error: reading userz from the source (mysql://host:3306/shop)

Caused by:
    0: tapas.yml sampler #1 (userz)
    1: running SELECT * FROM `userz`
    2: ERROR 1146 (42S02): Table 'shop.userz' doesn't exist
```

A sampler names a table the source lacks. `tapas validate` doesn't catch it. Fix the name.

### Needs --sanitize-seed

```text
Error: --transaction table, the default, needs --sanitize-seed: the sanitize rules have `fake` values, and a re-run with another seed would fake the same person differently. Pass --sanitize-seed, or --transaction run to commit once
```

A target run commits per table by default, and a re-run must fake each value the same way. Set a seed, as in
[step 7](#7-load-a-database), or pass `--transaction run`.

### Cannot be null

```text
Error: writing users to the target (mysql://localhost:3306/shop_dev)

Caused by:
    0: running INSERT INTO `users` (`id`, `email`, `first_name`, `last_name`, `phone`, `date_of_birth`, `password_digest`, `country_id`, `referred_by_id`, `admin`, `created_at`, `updated_at`) VALUES …
    1: ERROR 1048 (23000): Column 'password_digest' cannot be null

hint: the target kept countries, committed before the run stopped, and rolled back the rest
```

A `null` rule on a `NOT NULL` column. Use a value, such as `{ value: Redacted }`.

### Unknown column

```text
Error: writing users to the target (mysql://localhost:3306/shop_dev)

Caused by:
    0: running INSERT INTO `users` (`id`, `email`, `first_name`, `last_name`, `phone`, `date_of_birth`, `password_digest`, `country_id`, `referred_by_id`, `admin`, `created_at`, `updated_at`, `recovery_email`) VALUES …
    1: ERROR 1054 (42S22): Unknown column 'recovery_email' in 'field list'

hint: the target kept countries, committed before the run stopped, and rolled back the rest
```

The target's schema is behind the source's. Run the migrations on the target, then run tapas again.

### Packet is larger than max_allowed_packet

```text
Error: writing events to the target (mysql://localhost:3306/shop_dev)

Caused by:
    0: running INSERT INTO `events` (`id`, `user_id`, `name`, `payload`, `created_at`) VALUES …
    1: Packet is larger than max_allowed_packet

hint: put fewer rows in each INSERT: `batch_rows: 50` for that table, or --batch-rows, or raise max_allowed_packet on the target
hint: the target kept countries, committed before the run stopped, and rolled back the rest
```

An `INSERT` is bigger than the MySQL target accepts. Put fewer rows in each, for that table with `batch_rows: 50`, or
for all with [`--batch-rows`](cli.md#--batch-rows). Or raise `max_allowed_packet` on the target.

### operator does not exist: boolean = integer

```text
Error: reading users from the source (postgres://host:5432/shop)

Caused by:
    0: cycle addresses, users
    1: tapas.yml sampler #6 (users)
    2: running SELECT * FROM "users" WHERE (admin = 1)
    3: ERROR: operator does not exist: boolean = integer
       HINT: No operator matches the given name and argument types. You might need to add explicit type casts.
```

A `where` written for MySQL ran on Postgres. Write it in Postgres's SQL: `where: admin`.

### permission denied to set parameter "session_replication_role"

```text
Error: setting up the target (postgres://localhost:5432/shop_dev)

Caused by:
    ERROR: permission denied to set parameter "session_replication_role"

hint: skipping the target's foreign key checks takes a superuser, or on Postgres 15 and later, GRANT SET ON PARAMETER session_replication_role TO the user
```

Run as a superuser, or grant the parameter to the target's user, here `writer`:

```sql
GRANT SET ON PARAMETER session_replication_role TO writer;
```

### Over --max-rows

```text
Error: cycle line_items, orders, payments

Caused by:
    0: tapas.yml sampler #9 (line_items)
    1: stopped after writing 10403 rows, over --max-rows 10000; orders has the most rows (6838)
```

The sample grew past [`--max-rows`](cli.md#--max-rows), a guard you set. Tighten the config, or raise the limit.

### --tui needs a terminal

```text
Error: --tui needs a terminal, but stdout isn't one; leave --tui out to run without the screen
```

`--tui` needs an interactive terminal. In CI or a pipe, leave it out.

### The progress screen can't start

```text
Error: the progress screen can't start; leave --tui out to run without it

Caused by:
    Device not configured (os error 6)
```

stdout is a terminal, but tapas couldn't take it over, as when it runs with no controlling terminal. The run stops
before it opens the output, so nothing was written. Leave `--tui` out; the log and its
[heartbeat](cli.md#progress-and-the-heartbeat) say what the run does instead.

### Unexpected argument '--plan'

```text
error: unexpected argument '--plan' found

  tip: to pass '--plan' as a value, use '-- --plan'

Usage: tapas run --source <SOURCE> <CONFIGS>...
```

tapas 2.0 replaced `--plan` and `--validate` with subcommands: write `tapas plan tapas.yml` and
`tapas validate tapas.yml`. See [Upgrading from the mode flags](cli.md#upgrading-from-the-mode-flags).
