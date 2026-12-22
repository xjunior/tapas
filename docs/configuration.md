# Configuration

This is the reference for `tapas.yml`: every key, what it does, and the SQL it becomes. Read it when you write or
edit a config. To choose limits for your tables, read the [tuning guide](tuning.md). Flags are in
[Command line](cli.md), and the `sanitize:` rules in [Sanitization](sanitization.md).

The examples use the shop from the tuning guide, where `orders.user_id` has a foreign key to `users` and
`orders.shipping_address_id` has none. A config has three top-level keys, and a run needs `samplers`. [`tapas sanitize`](cli.md#tapas-sanitize) reads only
`sanitize` and ignores the rest:

```yaml
foreign_keys: true                # follow the source's foreign keys; the default
samplers:                         # which rows to take
  - table: users
    where: admin = 1
    limit: all                    # every admin
sanitize:                         # what to replace on the way out
  tables:
    users:
      email: { fake: email }
```

`sanitize` holds `columns`, `tables` and `encryption`, which [Sanitization](sanitization.md) describes.

[tapas.example.yml](../tapas.example.yml) uses every key, with a comment on each.

- [Files](#files) · [Sampler keys](#sampler-keys) · [Limits](#limits) · [Foreign keys](#foreign-keys) ·
  [`of` and `deps`](#of-and-deps) · [Several columns](#several-columns)
- [Wide rows](#wide-rows) · [Time windows](#time-windows) · [Following one sampler](#following-one-sampler) ·
  [Cycles](#cycles) · [Drafting a config with `tapas init`](#drafting-a-config-with-tapas-init)

## Files

Pass several files, or quote a glob and tapas expands it itself, `**` included:

```sh
tapas 'apps/**/tapas.yml' shared.yml -o sample.sql
```

tapas merges the samplers of every file into one list, so a sampler in one file can follow a table that another file
extracts. A file can hold samplers, [`sanitize:`](sanitization.md#many-files) rules, or both, but one of them must
have a sampler. A pattern that matches nothing is an error, and a file matched twice is read once.

Unknown keys are errors, so a typo such as `limt: 100` fails with the keys that fit there. See
[Unknown field](tuning.md#unknown-field).

## Sampler keys

| Key | Meaning |
| --- | --- |
| `table` | The table to read. |
| `limit` | How many rows, and how recent. See [Limits](#limits). |
| `where` | A condition on the table's own columns, in the source's SQL, such as `state <> 'refunded'`. |
| `order_by` | An ordering in the source's SQL, such as `id DESC`. It decides which rows a row limit keeps. |
| `of` | `column: table.column`. Takes only the rows that belong to rows already in the sample. See [`of`](#of-the-rows-that-belong-to-the-sample). |
| `deps` | `column: table.column`. Brings the rows that this table's rows point at. See [`deps`](#deps-the-rows-a-table-points-at). |
| `name` | A name for the sampler, so that an `of` can follow just its rows. See [Following one sampler](#following-one-sampler). |
| `batch_rows` | The most rows in one `INSERT` for this table. See [Wide rows](#wide-rows). |

A table gets every row that any of its samplers takes, each row once. Give a table as many samplers as you need:

```yaml
- table: users
  order_by: id DESC
  limit: 100                      # the 100 newest users...
- table: users
  where: admin = 1
  limit: all                      # ...and every admin
```

To follow another table, use `of` or `deps` rather than a subquery in `where`. They keep every reference intact, and
tapas runs them in parallel.

## Limits

| Write | Rows taken |
| --- | --- |
| `limit: all` | Every row that matches `where`. |
| `limit: 100` | At most 100, in `order_by` order. Without `order_by`, the source picks which. |
| `limit: { since: created_at }` | The rows whose `created_at` is within `--since`. See [Time windows](#time-windows). |
| `limit: { rows: 100, since: created_at }` | At most 100 of those. |
| `limit: empty` | None: the table is left out on purpose. |

`limit: 100` is short for `limit: { rows: 100 }`, and `rows` defaults to `all`.

```yaml
- table: events
  order_by: id DESC
  limit: { rows: 1000, since: created_at }   # the 1000 newest events within --since
```

A sampler without a `limit` takes no rows of its own:

- With `of`, it takes the rows that belong to its parents.
- With only `deps`, it takes no rows, and says what the table's rows point at.
- With nothing else, or with `where` or `order_by`, it's an error, since it can't pick a row. Write `limit: all` to
  take every row.

`limit: empty` names a table you leave out on purpose, such as an audit log, so `tapas validate` doesn't warn that no
sampler reaches it. It runs no query, and takes no `where`, `order_by`, `of` or `since`. It can't stop a reference: if
a `deps` or a foreign key points at the table, the rows they need still come along.

## Foreign keys

tapas reads the source's foreign keys and follows them up from every table in the sample. An order brings the user it
points at, the user brings their country, and so on up the chain:

```yaml
- table: orders
  limit: { since: created_at }    # and the users they point at, with those users' countries
```

`tapas plan` shows what each key pulls in:

```text
users  (cycle: users; after orders, users; keeps country_id, referred_by_id)
  pulled in by foreign key orders_user_fk
    SELECT * FROM `users` WHERE `id` IN (<orders.user_id>)
  pulled in by foreign key users_referred_by_fk  (in rounds)
    SELECT * FROM `users` WHERE `id` IN (<users.referred_by_id>)
```

Keys of tables the sample never reaches don't count. A key over several columns works, and so does one that points at
its own table, such as `users.referred_by_id` (see [Cycles](#cycles)). A key only goes up, from a row to the row it
points at. To take the rows below, use [`of`](#of-the-rows-that-belong-to-the-sample).

To follow only what the config declares, write `foreign_keys: false` at the top of a config, or pass
[`--disable-foreign-keys`](cli.md#--disable-foreign-keys), which wins over `foreign_keys: true`. When several files set
`foreign_keys`, they must agree.

## `of` and `deps`

Both follow a reference, from opposite ends, and both go on the table that holds the column. `deps` brings the rows
that table points at. `of` takes only its rows that point at what's already in the sample.

### `deps`: the rows a table points at

A `deps` entry is a foreign key the schema doesn't declare, as in many Rails apps. The shop has no key on
`orders.shipping_address_id`, so this brings the address each order ships to:

```yaml
- table: orders
  limit: { since: created_at }
  deps:
    shipping_address_id: addresses.id   # no foreign key in the schema
```

The plan reads `` SELECT * FROM `addresses` WHERE `id` IN (<orders.shipping_address_id>) ``.

`deps` belongs to the table, not to the sampler you write it on. Every row of `orders`, however it got into the sample,
brings its address, and each address brings what its own keys and `deps` point at. So:

- Write each reference once, on any sampler of the table.
- A table that only `deps` and foreign keys reach needs no sampler of its own.
- A table that a sampler keeps whole isn't pulled again: its rows are all there.

A `deps` entry that repeats a foreign key is a [warning](tuning.md#repeats-foreign-key--which-tapas-follows-already),
and one that says a key's columns point at another table is an
[error](tuning.md#foreign-key--says-it-points-at-).

### `of`: the rows that belong to the sample

`of` narrows its sampler to the rows that belong to rows already in the sample. These are the items of the sampled
orders, and no others:

```yaml
- table: orders
  limit: { since: created_at }
- table: line_items
  of:
    order_id: orders.id           # the items of those orders
```

The plan reads `` SELECT * FROM `line_items` WHERE `order_id` IN (<orders.id>) ``. With several entries, a row must
match all of them. `of` belongs to its sampler: it narrows no other sampler of the table. An `of` and the foreign key
back to its parent make a [cycle](#cycles).

### Which one do I use?

| You want | Write |
| --- | --- |
| The rows your rows point at, when no foreign key says so | `deps` |
| The rows that belong to your rows | `of` |

#### Don't, do

Don't use `of` to get parents. When the child keeps every row, `of` asks for no values, and takes the whole parent
table.

```yaml
# Don't: becomes `addresses WHERE id IS NOT NULL`, every address
- table: orders
  limit: all
- table: addresses
  of: { id: orders.shipping_address_id }

# Do: becomes `addresses WHERE id IN (<orders.shipping_address_id>)`, the addresses orders point at
- table: orders
  limit: all
  deps:
    shipping_address_id: addresses.id
```

Don't expect `deps` to take children. It only brings parents. To get the orders of 10 users, put `of` on the orders.

```yaml
- table: users
  order_by: id DESC
  limit: 10
- table: orders
  of: { user_id: users.id }       # the orders of those 10 users
```

Don't read several `of` entries as "or". A row must match all of them.

```yaml
# Don't: only the orders whose user AND shipping address are both in the sample
- table: orders
  of:
    user_id: users.id
    shipping_address_id: addresses.id

# Do: two samplers, so an order comes along for either
- table: orders
  of: { user_id: users.id }
- table: orders
  of: { shipping_address_id: addresses.id }
```

### Several columns

A key over several columns is one reference. Write it as a list item, with every column pointing at the same table.
Here each tenant numbers its own users:

```yaml
- table: memberships
  order_by: id DESC
  limit: 100
  deps:
    - { tenant_id: users.tenant_id, user_id: users.id }      # the member, in that tenant
    - { tenant_id: users.tenant_id, created_by: users.id }   # who added them, in the same tenant
- table: notes
  of:
    - { tenant_id: users.tenant_id, user_id: users.id }      # the notes of those users
```

The plan reads `` SELECT * FROM `notes` WHERE (`tenant_id`, `user_id`) IN (<users.(tenant_id, id)>) ``.

A plain map, such as `deps: { user_id: users.id }`, is a list of one-column references, so each entry stands alone.
The order of the columns doesn't matter, and two references may share a column, as `tenant_id` does here. A row with a
`NULL` in a key points at nothing and brings nothing, as a foreign key with `MATCH SIMPLE`, the default, behaves.

## Wide rows

tapas writes up to [`--batch-rows`](cli.md#--batch-rows) rows (500) in one `INSERT`. With wide rows, such as large
JSON or text, that statement can be bigger than a MySQL target accepts, and the run fails with
[`Packet is larger than max_allowed_packet`](tuning.md#packet-is-larger-than-max_allowed_packet). Give that table
smaller batches, and keep the default for the rest:

```yaml
- table: events
  limit: { since: created_at }
  batch_rows: 50                  # 50 rows per INSERT for this table, instead of --batch-rows
```

`batch_rows` belongs to the table, as `deps` does. Every row of the table goes in batches of that size, whichever
sampler brought it, in a file or a target. Two samplers of one table may repeat the value but not differ. It must be at
least 1.

## Time windows

`since` in a `limit` marks the samplers that [`--since`](cli.md#--since) sizes. It takes one column or a list, and a
row matches when any of them is within the window:

```yaml
- table: orders
  limit:
    since: [created_at, updated_at]   # placed or changed within --since
- table: payments
  of:
    order_id: orders.id               # follows its orders, with no window of its own
```

With `--since '2 weeks'` on MySQL, the plan reads:

```sql
SELECT * FROM `orders` WHERE (`created_at` >= CURDATE() - INTERVAL 2 WEEK OR `updated_at` >= CURDATE() - INTERVAL 2 WEEK)
```

Put `since` on the tables the sample starts from, and let `of`, `deps` and foreign keys carry the window to the rest.
Once any sampler has a `since`, a run needs `--since`. To choose between a window and a row limit, see
[`since` or a row limit](tuning.md#since-or-a-row-limit).

## Following one sampler

Name a sampler, and an `of` can follow just its rows instead of every row of the table. Here users come in from
several places, but only the admins bring their orders:

```yaml
- table: users
  limit: { since: created_at }
- table: users
  name: admins
  where: admin = 1
  limit: all
- table: orders
  of:
    user_id: admins.id            # the orders of admins, not of every user in the sample
```

The plan reads `` SELECT * FROM `orders` WHERE `user_id` IN (<admins.id>) ``. A name can't be a table's name, or
another sampler's. `deps` always points at a table, so only `of` follows a name.

## Cycles

Tables can lead to each other, or to themselves. `users.referred_by_id` points at `users`, so one user brings the user
who referred them, and that one brings theirs:

```yaml
- table: users
  where: id = 51
  limit: all                      # user 51, who referred them, who referred that one, ...
```

An `of` and the foreign key back to its parent make a cycle too:

```yaml
- table: orders
  limit: { since: created_at }    # recent orders bring their users...
- table: orders
  of: { user_id: users.id }       # ...and those users bring all their orders
```

tapas runs a cycle in rounds, until a round adds nothing. `tapas plan` lists the cycles and marks the samplers that
run `(in rounds)`, and a run logs each round:

```text
[   0.05s] cycle orders, users: round 1 added 6838 rows
[   0.14s] cycle orders, users: round 2 added 20515 rows
[   0.14s] cycle orders, users: round 3 added 4 rows
[   0.14s] cycle orders, users: round 4 added 0 rows
```

A sampler that runs in rounds can't have a row limit, because it runs again each round. Use `limit: all`, a `since`,
or an `of` there. See [the error](tuning.md#a-row-limit-cant-be-used-on-a-sampler-that-depends-on-its-own-cycle).

## Drafting a config with `tapas init`

[`tapas init`](cli.md#tapas-init) turns the source's catalogs into a starter config. It guesses from names, types and
estimated row counts, never from rows, so treat the result as a draft and read each comment. It lists every base table,
parents first, and gives each one exactly one sampler. [Step 1 of the tuning guide](tuning.md#1-draft-a-config) shows
a real draft.

**How much of a table.** Row counts are the source's estimates, as old as its statistics.

| The table | It gets | Why |
| --- | --- | --- |
| Estimated at 10,000 rows or fewer | `limit: all` | Small enough to keep whole. |
| Larger, with a timestamp or date column | `limit: { since: <column> }` | The window `--since` sizes. The column is `created_at`, then `updated_at`, then the first timestamp or date column in table order. A column that looks sensitive, such as a birth date, and `deleted_at` or `discarded_at` never count. |
| Larger, with none | `order_by: <primary key> DESC`, `limit: 100` | The newest rows, if keys grow. With no primary key, `limit: 100` alone. |
| With no estimate yet | The larger rules | Postgres has none until a table is analyzed. Bounded is the safe guess. |

**What it follows.** `foreign_keys: false` comes first in the draft, and every foreign key is written out, so one file
says everything the sample follows. A `deps` that repeats a foreign key tapas follows already is a
[warning](tuning.md#repeats-foreign-key--which-tapas-follows-already), which is why the draft turns following off.
Delete the line and the entries to follow the source's keys instead.

| The foreign key | It becomes | Why |
| --- | --- | --- |
| From a table that nothing points at, to a parent that isn't kept whole | `of` on the child, to its largest such parent | The child exists only to hang off a parent already sampled, so it has no limit of its own. Its other keys become `deps`. |
| Any other, to a parent that isn't kept whole | An entry in `deps` | The rows a table points at come along. |
| To a parent kept whole | A comment, no `deps` | The rows are all there. A `deps` would be [a warning](tuning.md#adds-nothing-or-is-not-needed). |

A child whose parents are all kept whole gets a limit of its own, since `of` a whole table would copy all of it.

**Order and cycles.** Tables are listed parents first, by name within each step. A foreign-key cycle has no first table,
so the table with the fewest parents still unlisted goes next, the first by name on a tie, and its comment names the
parents it came before. A table that points at itself orders nothing. The listing only sets the order of the file: tapas
runs a cycle in rounds either way, and still follows every key.

**Sensitive columns.** Each column whose name [looks personal](sanitization.md#checks) gets an active rule under
`sanitize.tables`, with a comment on what it looks like, so a first run doesn't copy it. Rules name a table and a
column, never a glob, so `email_id` isn't caught by a rule for `email`.

| Looks like | Rule |
| --- | --- |
| An email, phone, first name, last name, other name, date of birth | `{ fake: email }`, `phone`, `first_name`, `last_name`, `name`, `date_of_birth` |
| A government ID, a card or bank account | `{ fake: ssn }`, `{ fake: credit_card }`: digits, so they fit a number column |
| A secret | `null`. Use `{ value: Redacted }` if the column is `NOT NULL`. |
| Any of the text fakes above, in a numeric column | `null` |
| Any of the fakes above, in a [bit column](sanitization.md#bit-columns) | `null`, since no fake makes bits |
| Any column a foreign key follows, on either side | `keep`, since a fake would break the reference |

The rules are guesses from a name. Check each one, and add the columns the names don't give away.
