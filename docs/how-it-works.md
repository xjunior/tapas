# How it works

Take 1,000 orders. Now ask: which users placed them? Which line items belong to them? Which country is each user in?
Each answer is a row you only know you need once you have the one before it.

`LIMIT 1000` can't answer it. It cuts each table on its own, so orders point at users who got cut. tapas does it the
other way round: it **starts from the rows you asked for and follows the references until nothing is left dangling.**

## deps and of: up and down the reference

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

Rule of thumb: **`deps` keeps the sample whole, `of` keeps it small.** Parents get `deps`, children get `of`. More
examples, and the mistakes to avoid, are in [`of` and `deps`](configuration.md#which-one-do-i-use).

## One sample, in four steps

Here is the config from the [quick start](../README.md#quick-start), drawn as what tapas sees. tapas *follows* a
table when it needs that table's rows to know what to ask for, so the arrow points from the table read first to the
table that follows it:

```
                     ┌──► users        "who placed them?"  (deps, plus every admin)
   orders ───────────┤
   (within --since)  └──► line_items   "their items"       (of)

   countries           taken whole, so no user needs to ask for their country
```

1. **Plan.** It reads your YAML and the source's foreign keys, turns every `deps` and `of` into an arrow, and works
   out an order. `--plan` stops here and prints the queries.
2. **Extract.** It runs each table's query once the tables it follows are done. Orders go first, then `users` and
   `line_items` run side by side.
3. **Remember.** It keeps only what children will need: the `id`s, not the rows. `users` asks for
   `id IN (<the user_ids we saw>)`.
4. **Write.** Rows stream out as `INSERT`s to a file or a target database.

## What to expect

- **`--plan` is free.** It reads your config and the source's foreign keys and prints the queries. It touches no
  data, so check a new config with it first.
- **Independent work runs at once.** Tables that don't follow each other, and the chunks of a long list, are read in
  parallel.
- **Memory stays flat.** Rows stream through. tapas holds the ids that children need, never the tables. A slow disk or
  target slows the reads down instead of filling memory.
- **A failed run leaves nothing behind.** tapas keeps the sample only if the whole run worked: see
  [The output](cli.md#the-output).
- **The source is only read.** tapas opens read-only connections and sends no writes to it.

## Tricks worth knowing

**Full tables need no values.** A table is *full* when a sampler takes every row, with no `where` and no window. Its
children then need no list of ids: `of` becomes `column IS NOT NULL`. One exception: `deps` from a full child. Say every
car is taken, and `owners` is not. Cars point at only some owners, so `owners` is asked for `id IN (<the cars' owner_ids>)`.

**Long lists are chunked.** A long list of ids becomes several `IN (...)` queries of `--chunk-size`, run in parallel.

**No double asking.** When two children point at the same parent rows, the second query leaves out the values the
first already asked for. Two children, one query.

**Cycles run in rounds.** `employees.manager_id → employees.id` has no "first". tapas seeds the cycle, then repeats
the queries that follow it, each time with only the values found since last round. When a round writes nothing new, the
cycle is closed.

## Safe by construction

- **No row twice.** Where a table can get the same row from two places, tapas drops the repeats. A table with a single
  sampler, outside a cycle, can't get one, and skips the check.
- **Fakes that still join.** A fake is derived from the original value, lowercased, and the run's seed. The same email
  becomes the same fake in every table, so what matched still matches.
- **Sanitizing happens last.** Duplicates and kept values come from the original values, so a reference never breaks
  because a column was masked.

Changing tapas itself? The internals are in [Development](development.md#architecture).
