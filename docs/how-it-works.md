# How it works

Take 1,000 orders. Now ask which users placed them, which line items belong to them, and which country each user lives
in. You only learn which row you need next once you have the one before it.

`LIMIT 1000` can't answer that. It cuts each table on its own, so orders point at users who got cut. tapas works the
other way round. It starts from the rows you asked for and follows the references until nothing is left dangling.

This page explains how, and what to expect of a run. To write a config, see [Configuration](configuration.md). To
change tapas itself, see [Development](development.md#architecture).

## Up and down a reference

A reference such as `orders.user_id → users.id` can be followed two ways.

- Up, from an order to the user it points at. tapas follows every foreign key up on its own, and a `deps` entry adds a
  reference the schema doesn't declare.
- Down, from a user to their orders. Only an `of` goes down, so you choose which children come along.

```yaml
- table: orders
  limit: { since: created_at }
  deps:
    shipping_address_id: addresses.id   # up: every order brings the address it ships to
- table: line_items
  of:
    order_id: orders.id                 # down: only the items of those orders
```

```
   users, addresses  ◄── foreign keys, deps ──  orders  ── of ──►  line_items
   (parents)                                                       (children)
```

Going up keeps the sample whole: no row points at a missing one. Going down keeps it small.
[Which one do I use?](configuration.md#which-one-do-i-use) has more examples, and the mistakes to avoid.

## One sample, in four steps

This is the config from the [quick start](../README.md#quick-start), drawn the way tapas sees it. Each arrow points
from a table tapas reads first to one it reads next, with the values it found.

```
   orders ─────┬──► line_items ──► products     "their items, and what they bought"
   (--since)   │    (of)           (foreign key)
               └──► users                       "who placed them"
                    (foreign key)

   users        and the ones who signed up within --since
   countries    taken whole, so no user asks for their country
```

1. Plan. tapas reads your YAML and the source's foreign keys, turns each `of`, `deps` and key into an arrow, and works
   out an order. `tapas plan` stops here and prints the queries.
2. Extract. tapas runs each table's queries once the tables they follow have found their values. `orders` and
   `countries` go first, and the items of the orders follow. Then `users` and `products` run side by side.
3. Remember. tapas keeps only what the next tables need, which means the ids and not the rows. `users` asks for
   `id IN (<the user_ids it saw>)`.
4. Write. Rows stream out as `INSERT`s, to a file or a target database.

tapas never holds a whole table in memory.

## What to expect

- `tapas plan` reads no rows. It reads your config, and with a source the foreign keys and the table statistics, then
  prints the queries and a size forecast. Run it after every change.
- Independent work runs at once. Tables that don't follow each other run in parallel, and so do the chunks of a long
  list.
- Memory stays flat. Rows stream through, and tapas holds the ids that later tables need, never the tables. A slow
  disk or target slows the reads down instead of filling memory. A source query that waits too long can be closed by
  the source server; see [Lost the connection to the source](tuning.md#lost-the-connection-to-the-source).
- A slow target shows. Every minute the log's [heartbeat](cli.md#progress-and-the-heartbeat) names what still runs,
  including the statement or commit the writer is on, for how long, and how many statements wait behind it.
- A failed run to a file leaves nothing behind. tapas keeps the file only if the whole run worked. See
  [The output](cli.md#the-output).
- A failed `--target` run keeps the tables that committed before the failure, since each table commits as it finishes.
  After the failure tapas sends nothing more to the target, so a table still queued rolls back. Run it again with the
  same [seed](cli.md#--sanitize-seed): the rows the target has are skipped or overwritten, as
  [`--on-conflict`](cli.md#--on-conflict) says. [`--transaction run`](cli.md#--transaction) makes a run all or
  nothing instead.
- tapas only reads the source. It opens read-only connections and sends no changes to it.

## Tricks worth knowing

Full tables need no values. A table is full when a sampler takes every row, with no `where` and no window. The tables
below it then need no list of ids, and an `of` becomes `column IS NOT NULL`. A pull up from a full table is the
exception. Say tapas takes every order but not every user. Orders point at only some users, so tapas still asks
`users` for `id IN (<the orders' user_ids>)`.

A sampler that adds nothing never runs. When one sampler takes every row of a table, tapas skips the table's other
unnamed samplers, since their rows are already in the sample. A named sampler still runs, because an `of` can follow
its rows.

Long lists are chunked. tapas turns a long list of ids into several `IN (...)` queries of
[`--chunk-size`](cli.md#--chunk-size) values, and runs them in parallel.

tapas doesn't ask twice. When two tables point at the same parent rows, the second pull leaves out the values the first
already asked for.

Cycles run in rounds. In `users.referred_by_id → users.id` no row comes first. tapas seeds the cycle, then repeats the
queries that follow it, each time with only the values it found since the last round. When a round adds nothing, the
cycle is closed.

## Sanitizing in place

`tapas sanitize` skips the sampling. It reads the database's tables, columns and keys, applies the `sanitize:` rules to
each table, and either runs the `UPDATE`s or writes them to a script.

1. Resolve. tapas matches every rule and glob against the real columns, in one query, and refuses a rule that names
   something missing or breaks a reference.
2. Slice. A table with a whole-number primary key is cut into key ranges, which tapas finds with a keyset query, so an
   `UPDATE` touches a bounded number of rows through the key's index, and nothing pages with `OFFSET`.
3. Update. Each slice is one `UPDATE`, in one transaction for the run or one for each table. A table's first statement
   notes it in `_tapas_sanitized`, so finishing it twice is refused.

See [Sanitizing in place](sanitization.md#sanitizing-in-place) for what the replacements are.

## Safe by construction

- No row appears twice. Where a table can get the same row from two places, tapas drops the repeats, matching rows by
  primary key, or by all their values when the table has none. If the row changed between the two reads, the first
  one stays. A table with a single sampler, outside a cycle, can't get a repeat, and tapas skips the check.
- Fakes still match. tapas derives a fake from the original value, lowercased, and the run's seed. The same email
  becomes the same fake in every table, so what matched still matches. See
  [Consistent fakes](sanitization.md#consistent-fakes).
- Sanitizing happens last. Repeats and the values the next tables need come from the original values, so a reference
  never breaks because a column was masked.
