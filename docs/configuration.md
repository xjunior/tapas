# Configuration

A config is a YAML file with a list of samplers. Each sampler picks rows from one table, and its `limit` says how far
it reaches.

```yaml
samplers:
  - table: users
    where: activated_at IS NOT NULL
    limit: all
```

A table with no sampler, or a sampler with no `limit` and no `of`, brings no rows of its own. tapas extracts it only
when another table's [`deps`](#of-and-deps) point at it.

A config can also say how to replace sensitive values, under `sanitize:` (see [Sanitization](sanitization.md)), and
whether to follow foreign keys, under `foreign_keys:` (see [Foreign keys](#foreign-keys)). `tapas validate --source` checks
the config against the source's schema: see [Checking the schema](cli.md#checking-the-schema).

## Files

Pass as many files as you like. Quote a glob and tapas expands it itself, `**` included.

```sh
tapas 'apps/**/tapas.yml' shared.yml -o sample.sql
```

tapas merges all the files' samplers into one list, so a sampler in one file can follow a table another file extracts.
A file can hold only samplers, only [`sanitize:`](sanitization.md#many-files) rules, or both.
A pattern that matches nothing is an error, and tapas reads a file matched twice once. Unknown keys are errors too, so
a typo like `limt: 100` never goes unnoticed.

## Sampler keys

| Key | Meaning |
| --- | --- |
| `table` | The table to read. |
| `limit` | How far the sampler reaches. Use `all`, a row count, or `since`. See [Limits](#limits). |
| `where` | A plain SQL condition, such as `state <> 'draft'`, in the source's SQL. Needs a `limit` or `of`. |
| `order_by` | Plain SQL, such as `id DESC`, in the source's SQL. Mostly useful with a row count. Needs a `limit` or `of`. |
| `of` | `my_column: table.column`. Takes only rows that belong to rows already in the sample. For several columns, use [a list of maps](#several-columns). |
| `deps` | `my_column: table.column`. The rows this table points at come along. For several columns, use [a list of maps](#several-columns). |
| `name` | Lets an `of` follow just this sampler's rows. |
| `batch_rows` | The most rows in one `INSERT` for this table. See [Wide rows](#wide-rows). |

A table gets every row any of its samplers picks, each row once. Add as many samplers per table as you need.

```yaml
- table: users
  order_by: id DESC
  limit: 100                      # the 100 newest users...
- table: users
  where: admin = 1
  limit: all                      # ...and every admin
```

## Limits

`limit` takes one of these forms.

| Write | Rows taken |
| --- | --- |
| `limit: all` | Every row that matches `where`. |
| `limit: 100` | At most 100, after `where` and `order_by`. |
| `limit: empty` | None. Names a table to leave out on purpose. |
| `limit: { since: created_at }` | Rows whose `created_at` is within `--since`. |
| `limit: { rows: 100, since: created_at }` | At most 100 of those, after `order_by`. |

`limit: 100` is short for `limit: { rows: 100 }`, and `limit: all` for `limit: { rows: all }`. In the map, `rows`
defaults to `all`, and `since` takes one column or a list. A row matches when any listed column is recent enough.

```yaml
- table: events
  order_by: id DESC
  limit: { rows: 1000, since: created_at }   # the 1000 newest events inside --since
```

A sampler with no `limit` takes no rows of its own. With `of` it takes the rows that belong to its parents. With only
`deps` it brings no rows and just says what its rows point at. Two cases are errors, since the sampler can't pick a row.

- A sampler with only `table`. Write `limit: all` to copy the whole table.
- A sampler with `where` or `order_by` but no `limit` or `of`.

`limit: empty` is for a table you don't want in the sample, such as `audit_log`. It runs no query, and takes no `where`,
`order_by`, `of` or `since`. The table still counts as reached, so `tapas validate --source` doesn't warn that no sampler
reaches it. It can't stop a reference: if a sampled table's `deps` or foreign key points at it, the rows it needs come
along, as for any table.

The old `time_column: created_at` is now `limit: { since: created_at }`.

## `of` and `deps`

Both name a column and the row it refers to. They work on different sides of that reference.

`of` narrows the sampler it's on. This sampler takes the line items of the orders in the sample, and no others.

```yaml
- table: line_items
  of:
    order_id: orders.id
```

With several entries, a row must match all of them.

`deps` grows the table it points at. Every order in the sample brings the user who placed it.

```yaml
- table: orders
  limit: { since: created_at }
  deps:
    user_id: users.id
```

`deps` belongs to the table, not to the sampler you write it on. Every row of `orders`, however it got into the
sample, brings its user. Those users bring whatever their own `deps` point at, and so on. List each reference once.

Three things follow from that.

- A table reached only through `deps` needs no sampler of its own.
- A table that already takes every row isn't pulled again.
- A sampler with only `deps` takes no rows. The table's rows come only from its other samplers and from `deps` that
  point at it.

### Which one do I use?

`deps` brings the parents your rows point at. `of` takes the children that belong to your rows. Both
examples use `orders.user_id → users.id` and `line_items.order_id → orders.id`.

Use `deps` when every order should bring its user.

```yaml
- table: orders
  limit: { since: created_at }
  deps:
    user_id: users.id
```

The plan reads `orders` within `--since`, then `users WHERE id IN (<orders.user_id>)`. Write it once on `orders` and it
holds for every order, however it got into the sample.

Use `of` when you want only the items of those orders.

```yaml
- table: line_items
  of:
    order_id: orders.id
```

The plan reads `line_items WHERE order_id IN (<orders.id>)`. Nothing else from `line_items` comes along.

The [quick start](../README.md#quick-start) uses both. `orders` is the starting point and brings its
users with `deps`. `line_items` hangs off orders with `of`.

#### Don't, do

Don't use `of` to get parents. When `orders` takes every row, `of` asks for no values at all.

```yaml
# Don't: becomes `users WHERE id IS NOT NULL`, the whole users table
- table: orders
  limit: all
- table: users
  of: { id: orders.user_id }

# Do: becomes `users WHERE id IN (<orders.user_id>)`, only the users that orders point at
- table: orders
  limit: all
  deps:
    user_id: users.id
```

Don't write `deps` the schema already states. If `orders.user_id` has a foreign key, tapas follows it on its own.

```yaml
# Don't: says nothing the foreign key doesn't
- table: orders
  limit: { since: created_at }
  deps:
    user_id: users.id

# Do: leave it out. Keep `deps` for references the schema doesn't have.
- table: orders
  limit: { since: created_at }
```

Don't expect `deps` to take children. `deps` only adds parents. To get the orders of 10 users, put `of` on the child.

```yaml
- table: users
  limit: 10
- table: orders
  of: { user_id: users.id }     # the orders of those 10 users
```

Don't start a sample from `of` or `deps` alone. A sampler with no `limit` and no `of` takes no rows.

```yaml
# Don't: reads nothing by itself
- table: audit_logs
  deps:
    user_id: users.id

# Do: give it a limit, or an `of`
- table: audit_logs
  limit: { since: created_at }
```

Don't read several `of` entries as "or". A row must match all of them.

```yaml
# Don't: only rows that belong to a user AND an org
- table: invoices
  of:
    user_id: users.id
    org_id: orgs.id

# Do: two samplers, each row from either
- table: invoices
  of: { user_id: users.id }
- table: invoices
  of: { org_id: orgs.id }
```

Two more limits apply. `deps` can't follow a [named sampler](#following-one-sampler) (use `of`), and a sampler that
runs in rounds can't cap its rows. See [Limitations](limitations.md#configuration).

### Several columns

A key made of several columns is one reference. Write it as a list item, with every column pointing at the same
table.

```yaml
- table: memberships
  limit: 100
  deps:
    - { tenant_id: users.tenant_id, user_id: users.id }   # one reference: the user of that tenant
    - { created_by: users.id }                             # another
- table: notes
  of:
    - { tenant_id: users.tenant_id, user_id: users.id }
```

A plain map such as `deps: { user_id: users.id }` is a list of references with one column each, so each entry stands alone.
The order of the columns doesn't matter, and two references may share a column, as `tenant_id` often is.
A row whose key has a NULL column points at nothing, so it brings nothing along. A foreign key with
`MATCH SIMPLE`, the default, behaves the same way.

| You want | Write |
| --- | --- |
| The rows that belong to what's in the sample | `of` on the child |
| The rows that what's in the sample points at | `deps` on the child |

## Foreign keys

Most schemas already say what points at what, so tapas reads the source's foreign keys and follows them like `deps`.
This config needs no `deps` at all.

```yaml
samplers:
  - table: orders
    limit: { since: created_at }   # every user, territory and so on the orders point at comes along
```

Every table the sample reaches brings what its foreign keys point at, and so on up the chain. Keys of tables the
sample never reaches are ignored. A key over several columns works too, and so does one that points at its own table.

Declared `deps` add to the foreign keys, for references the schema doesn't state, as many Rails apps don't. A `deps` entry that
says the same as a key is the same reference. One that says a key's columns point at another table is an error.
The error looks like this.

```
config sampler #1 (orders): orders.user_id points at accounts.id, but foreign key orders_user_fk says it
points at users.id
```

To follow only the `deps` and `of` you declare, write `foreign_keys: false` at the top of a config, or pass
[`--disable-foreign-keys`](cli.md#--disable-foreign-keys), which also overrides `foreign_keys: true`. When several
files set `foreign_keys`, they must agree.

## Wide rows

tapas writes up to `--batch-rows` rows (500) in one `INSERT`. A table with wide rows, such as stored HTML or JSON, can
make that statement bigger than the target accepts. MySQL closes the connection when a statement passes its
`max_allowed_packet`, and the run fails with `Connection to the server is closed`. Give that table a smaller batch and
keep the default everywhere else.

```yaml
- table: report_artifacts
  limit: { since: created_at }
  batch_rows: 20            # 20 rows per INSERT for this table, instead of --batch-rows
```

`batch_rows` belongs to the table, as `deps` does. Every row of the table is written in batches of that size,
whichever sampler brought it in, and it replaces `--batch-rows` for the table. Two samplers of one table may repeat the
same value but not give different ones. It must be at least 1.

## Time windows

`since` in a `limit` marks the samplers that `--since` sizes.

```yaml
- table: projects
  limit:
    since: [created_at, updated_at]       # created or updated within --since
- table: project_tasks
  of:
    project_id: projects.id               # follows its projects, no window of its own
```

Put `since` on the tables the sample starts from, and let `of` and `deps` carry the window to the rest.

As soon as any sampler has a `since`, every run needs `--since`. See [Command line](cli.md#--since).

## Following one sampler

Sometimes you copy a table whole but only some of its rows should lead anywhere. Name the sampler that picks them and
follow it with `of`.

```yaml
- table: written_off_projects             # every write-off
  limit: all
- table: written_off_projects
  name: recent_write_offs
  limit:
    since: [created_at, updated_at]
- table: projects
  of:
    id: recent_write_offs.project_id      # but only recent ones bring their project
```

A name can't match a table name or another sampler's name. `deps` always names a table. Only `of` follows a name.

## Cycles

Tables can lead to each other, or to themselves.

```yaml
# An employee, their manager, their manager's manager, ...
- table: employees
  where: id = 40
  limit: all
  deps:
    manager_id: employees.id

# The projects of recent tasks, and every task of those projects.
- table: project_tasks
  limit: { since: updated_at }
  deps:
    project_id: projects.id
- table: project_tasks
  of:
    project_id: projects.id
```

tapas extracts a cycle in rounds until a round finds nothing new. A sampler that runs in rounds can't cap its rows.
`limit: all` and `since` work, but `limit: 100` doesn't.
`tapas plan` shows each cycle and marks the samplers that run in rounds.

## Everything in one file

This config shows every option. A real one uses a fraction of them.

```yaml
# tapas plan tapas.yml --since '2 weeks'

# Follow the source's foreign keys as well as the `deps` below. This is the default; `false` follows only what
# you declare. Several files may set it, but they must agree.
foreign_keys: true

samplers:
  # `limit: all` takes every row that matches `where`, or every row without one.
  - table: countries
    limit: all

  # A row count, with `order_by` choosing which rows. `deps` brings along the rows these point at.
  - table: users
    order_by: id DESC
    limit: 100
    deps:
      country_id: countries.id

  # Another sampler of the same table adds its rows. A row picked twice is written once.
  - table: users
    where: admin = 1
    limit: all

  # A time window: rows whose column is within --since. Several columns match when any one is recent enough.
  - table: orders
    limit: { since: created_at }
    deps:
      user_id: users.id

  # A count and a window together: at most 1000 of the rows within --since, after `order_by`.
  - table: events
    order_by: id DESC
    limit: { rows: 1000, since: [created_at, updated_at] }

  # `of` takes only the rows that belong to rows already in the sample. `deps` on a table nothing samples
  # (products) is enough to bring its rows along.
  - table: line_items
    of:
      order_id: orders.id
    deps:
      product_id: products.id

  # Several columns make one reference: a list item, every column pointing at one table. This works in `of` too.
  - table: invoices
    limit: { since: issued_at }
  - table: invoice_lines
    of:
      - { tenant_id: invoices.tenant_id, invoice_id: invoices.id }
  - table: payments
    limit: { since: paid_at }
    deps:
      - { tenant_id: invoices.tenant_id, invoice_id: invoices.id }   # one reference...
      - { created_by: users.id }                                      # ...and another

  # A table with wide rows gets smaller INSERTs than --batch-rows, so a statement stays under the target's
  # max_allowed_packet.
  - table: report_artifacts
    limit: { since: created_at }
    batch_rows: 20

  # A named sampler lets `of` follow just its rows: every write-off is copied, but only recent ones bring
  # their project.
  - table: written_off_projects
    limit: all
  - table: written_off_projects
    name: recent_write_offs
    limit: { since: [created_at, updated_at] }
  - table: projects
    of:
      id: recent_write_offs.project_id

  # A table that points at itself: an employee, their manager, their manager's manager, ...
  - table: employees
    where: id = 40
    limit: all
    deps:
      manager_id: employees.id

# Replace sensitive values on the way out. See Sanitization.
sanitize:
  columns:                                # every table; list the `keep` exceptions first
    "*_id": keep
    "*email*": { fake: email }
    "*notes*": { value: Redacted }
    "*encrypted*": null
  tables:                                 # one table; wins over `columns`
    users:
      name: { fake: name }
      login: { template: "user_{id}" }
      recovery_email: keep
    payments:
      card_number: { fake: credit_card }
```

## Drafting a config with `tapas init`

[`tapas init`](cli.md#tapas-init) turns the source's catalogs into a starter config. It guesses from names, types and
estimated row counts, never from rows, so treat the result as a draft and read each comment. It lists every base table,
parents first, and gives each one exactly one sampler.

**How much of a table.** Row counts are the source's estimates, as old as its statistics.

| The table | It gets | Why |
| --- | --- | --- |
| Estimated at 10,000 rows or fewer | `limit: all` | Small enough to keep whole. |
| Larger, with a timestamp or date column | `limit: { since: <column> }` | The window `--since` sizes. The column is `created_at`, then `updated_at`, then the first timestamp or date column in table order. A column that looks sensitive, such as a birth date, and `deleted_at` or `discarded_at` never count. |
| Larger, with none | `order_by: <primary key> DESC`, `limit: 100` | The newest rows, if keys grow. With no primary key, `limit: 100` alone. |
| With no estimate yet | The larger rules | Postgres has none until a table is analyzed. Bounded is the safe guess. |

**What it follows.** `foreign_keys: false` comes first in the draft, and every foreign key is written out, so one file
says everything the sample follows. A `deps` that repeats a foreign key tapas follows already is a
[warning](cli.md#checking-the-schema), which is why the draft turns following off. Delete the line and the entries to
follow the source's keys instead.

| The foreign key | It becomes | Why |
| --- | --- | --- |
| From a table that nothing points at, to a parent that isn't kept whole | `of` on the child, to its largest such parent | The child exists only to hang off a parent already sampled, so it has no limit of its own. Its other keys become `deps`. |
| Any other, to a parent that isn't kept whole | An entry in `deps` | The rows a table points at come along. |
| To a parent kept whole | A comment, no `deps` | The rows are all there. A `deps` would be [a warning](cli.md#tapas-validate). |

A child whose parents are all kept whole gets a limit of its own, since `of` a whole table would copy all of it.

**Order and cycles.** Tables are listed parents first, by name within each step. A foreign-key cycle has no first table,
so the table with the fewest parents still unlisted goes next, the first by name on a tie, and its comment names the
parents it came before. A table that points at itself orders nothing. The listing only sets the order of the file: tapas
runs a cycle in rounds either way, and still follows every key.

**Sensitive columns.** Each column the classifier flags (see [Checking the schema](cli.md#checking-the-schema)) gets an
active rule under `sanitize.tables`, with a comment on what it looks like, so a first run doesn't copy it. Rules name a
table and a column, never a pattern, so `email_id` isn't caught by a rule for `email`.

| Looks like | Rule |
| --- | --- |
| An email, phone, first name, last name, other name, date of birth | `{ fake: email }`, `phone`, `first_name`, `last_name`, `name`, `date_of_birth` |
| A government ID, a card or bank account | `{ fake: ssn }`, `{ fake: credit_card }`: digits, so they fit a number column |
| A secret | `null`. Use `{ value: Redacted }` if the column is `NOT NULL`. |
| Any of the text fakes above, in a numeric column | `null` |
| Any column a foreign key follows, on either side | `keep`, since a fake would break the reference |

The rules are guesses from a name. Check each one, and add the columns the classifier can't see.

## Writing good samplers

- Not sure where to start? [Draft a config](#drafting-a-config-with-tapas-init) and edit it.
- Start from the tables your sample is about, give them a `limit` with `since`, and follow references from there.
- Prefer `of` and `deps` to subqueries in `where`. They keep every reference intact, and tapas can run them in
  parallel.
- Keep `where` for conditions on the table's own columns, such as `state NOT IN ('draft')`.
- Run `tapas plan` after every change, and `tapas validate --source` in CI. It warns about columns that look sensitive and no
  `sanitize` rule covers, tables no sampler reaches, and a `limit: all` on a large table.
