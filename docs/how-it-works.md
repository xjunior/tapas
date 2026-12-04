# How it works

Take 1,000 orders. Now ask which users placed them, which line items belong to them, and which country each user lives
in. You only learn which row you need next once you have the one before it.

`LIMIT 1000` can't answer that. It cuts each table on its own, so orders point at users who got cut. tapas works the
other way round. It starts from the rows you asked for and follows the references until nothing is left dangling.

## deps and of, up and down the reference

Two words in your YAML decide which way tapas walks a reference like `orders.user_id → users.id`.

```yaml
- table: orders
  limit: { since: created_at }
  deps:
    user_id: users.id        # up: every order brings the user who placed it

- table: line_items
  of:
    order_id: orders.id      # down: only the items of those orders
```

```
   users          ◄── deps ──  orders  ── of ──►  line_items
   (parents)                                       (children)
```

Here is the rule of thumb. `deps` keeps the sample whole, and `of` keeps it small. Parents get `deps` and children get
`of`. [`of` and `deps`](configuration.md#which-one-do-i-use) has more examples and the mistakes to avoid.

## One sample, in four steps

Here is the config from the [quick start](../README.md#quick-start), drawn the way tapas sees it. tapas follows a
table when it needs that table's rows to know what to ask for, so each arrow points from the table tapas reads first to
the table that follows it.

```
                     ┌──► users        "who placed them?"  (deps, plus every admin)
   orders ───────────┤
   (within --since)  └──► line_items   "their items"       (of)

   countries           taken whole, so no user needs to ask for their country
```

1. Plan. tapas reads your YAML and the source's foreign keys, turns every `deps` and `of` into an arrow, and works out
   an order. `tapas plan` stops here and prints the queries.
2. Extract. tapas runs each table's query once the tables it follows are done. Orders go first, then `users` and
   `line_items` run side by side.
3. Remember. tapas keeps only what children need, which means the `id`s and not the rows. `users` asks for
   `id IN (<the user_ids we saw>)`.
4. Write. Rows stream out as `INSERT`s to a file or a target database.

tapas never holds a whole table in memory.

## What to expect

- `tapas plan` costs nothing. It reads your config and the source's foreign keys and prints the queries. It touches no
  data, so run it on every new config.
- Independent work runs at once. Tables that don't follow each other run in parallel, and so do the chunks of a long
  list.
- Memory stays flat. Rows stream through, and tapas holds the ids that children need, never the tables. A slow disk or
  target slows the reads down instead of filling memory.
- A failed run to a file leaves nothing behind. tapas keeps the sample only if the whole run worked. See
  [The output](cli.md#the-output). A `--target` run commits each table as it finishes, so a failed run keeps the
  tables already done. [`--transaction run`](cli.md#--transaction) makes it all or nothing.
- A target takes a re-run. Rows the table already has are skipped or overwritten, so you can run the same command
  again after a failure. See [`--on-conflict`](cli.md#--on-conflict).
- tapas only reads the source. It opens read-only connections and sends no changes to it.

## Tricks worth knowing

Full tables need no values. A table is full when a sampler takes every row, with no `where` and no window. Its children
then need no list of ids, and `of` becomes `column IS NOT NULL`. There is one exception, `deps` from a full child. Say
tapas takes every car but not every owner. Cars point at only some owners, so tapas asks `owners` for
`id IN (<the cars' owner_ids>)`.

A sampler that adds nothing never runs. When one sampler takes every row of a table, tapas skips the table's other
unnamed samplers, since their rows are already in the sample. A named sampler still runs, because `of` can follow it
by name.

Long lists are chunked. tapas turns a long list of ids into several `IN (...)` queries of `--chunk-size` and runs them
in parallel.

tapas never asks twice. When two children point at the same parent rows, the second query leaves out the values the
first already asked for. Two children cost one query.

Cycles run in rounds. In `employees.manager_id → employees.id` no row comes first. tapas seeds the cycle, then repeats
the queries that follow it, each time with only the values it found since the last round. When a round writes nothing
new, the cycle is closed.

## Safe by construction

- No row appears twice. Where a table can get the same row from two places, tapas drops the repeats, matching rows by
  primary key. If the row changed between the two reads, the first one stays. A table with a single sampler, outside a
  cycle, can't get one, and tapas skips the check.
- Fakes still join. tapas derives a fake from the original value, lowercased, and the run's seed. The same email
  becomes the same fake in every table, so what matched still matches.
- Sanitizing happens last. Duplicates and kept values come from the original values, so a reference never breaks
  because a column was masked.

Changing tapas itself? The internals are in [Development](development.md#architecture).
