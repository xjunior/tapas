# Sanitization

tapas replaces sensitive values as it writes them, so a sample carries no personal data out of production. Read this
before you share a sample. Rules match column names, and each one says what the values become: an invented value, a
fixed one, `NULL`, or text built from the row's other columns.

```yaml
samplers:
  - table: users
    limit: { since: created_at }
  - table: addresses
    of: { user_id: users.id }

sanitize:
  columns:                                # every table
    "*_id": keep
    "*email*": { fake: email }
  tables:                                 # one table; wins over `columns`
    users:
      first_name: { fake: first_name }
      last_name: { fake: last_name }
      date_of_birth: null
      password_digest: { value: Redacted }
    addresses:
      street: { template: "{id} Main St" }
```

## Replacements

| Replacement | The values become |
| --- | --- |
| `{ fake: email }` | An invented value of that kind. See [Fake values](#fake-values). |
| `{ value: Redacted }` | That text or number. |
| `{ template: "user_{id}@example.com" }` | The text, with each `{column}` replaced by that column's value in the same row. |
| `null` | `NULL`. |
| `keep` | Themselves. Use it for exceptions to a broader rule, and to tell [`tapas validate`](cli.md#tapas-validate) that a column that looks sensitive is fine. |

`NULL` and empty values stay as they are, whatever the replacement. A sanitized sample keeps the same gaps as the
source.

## Fake values

A fake looks like the real thing, so your forms, validations and views behave as they do in production. None of them
can belong to a real person.

| `fake:` | Example | Why it's safe |
| --- | --- | --- |
| `first_name` | `Ivan` | |
| `last_name` | `Moreau` | |
| `name` | `Omar Smith` | |
| `email` | `priya.weber.1cm4dxq7di10h@example.org` | `example.com`, `.net` and `.org` are reserved domains. |
| `username` | `ana_3gv81av2a2877` | |
| `phone` | `314-555-0109` | `555-0100` to `555-0199` is set aside for fiction. |
| `ssn` | `945558767` | Areas 900 to 999 are never issued. Digits only, so it fits a numeric column. |
| `credit_card` | `4000000814101129` | Passes the Luhn check, in the `400000` test range. Digits only. |
| `street_address` | `3262 Orchard St` | |
| `secondary_address` | `Apt. 138` | |
| `city` | `Kingston` | |
| `state` | `OK` | |
| `zip` | `95147` | |
| `company` | `Jensen Group` | |
| `date_of_birth` | `1979-08-27` | Between 1945 and 2005. |
| `ip` | `198.51.100.245` | From the documentation networks. |
| `lorem` | `Minim amet eiusmod ipsum dolore enim ex magna ad adipiscing sit.` | |

tapas cuts a fake that is longer than its column to fit.

## Consistent fakes

A fake comes from the original value. The same value gets the same fake everywhere it appears, in every row, table
and column that uses the same `fake:`. Data that matched in the source still matches in the sample.

```yaml
sanitize:
  columns:
    "*email*": { fake: email }
```

| Source | Sample |
| --- | --- |
| `users.email = 'ana@corp.com'` | `users.email = 'priya.weber.1cm4dxq7di10h@example.org'` |
| `orders.customer_email = 'ANA@corp.com'` | `orders.customer_email = 'priya.weber.1cm4dxq7di10h@example.org'` |
| `users.email = 'bo@corp.com'` | `users.email = 'tariq.singh.1gjn9dkupot7p@example.com'` |

- Case doesn't count. `Ana@corp.com` and `ana@corp.com` get the same fake, because MySQL's usual collations treat
  them as equal. Postgres values get the same fakes as MySQL ones.
- Different values get different fakes. `email` and `username` end with a part of the original value's hash, so two
  different emails practically never collide in a unique index.
- Only the same kind of fake lines up. `first_name` of `Ana` and `name` of `Ana Lee` are unrelated.

Within a run, fakes always agree. Across runs, they agree only with the same
[`--sanitize-seed`](cli.md#--sanitize-seed). Without one, each run picks its own seed, so nobody can link samples taken
on different days.

A re-run onto a target that has part of the sample needs the same seed. With another one, the same person gets a
different fake, and the target ends up with two. That's why a `--target` run, which commits per table by default so
it can be re-run, refuses to start without `--sanitize-seed` when any rule is `fake`, unless you pass
[`--transaction run`](cli.md#--transaction). Rules that are `value`, `template`, `keep` or `null` don't use the seed.

Keep a fixed seed secret. With it, anyone can fake every candidate value, every possible SSN for example, and match
the results against your sample.

## Which rule wins

For each column, the first of these rules that matches wins.

1. The table's rule naming the column.
2. The table's first glob that matches.
3. A `columns` rule naming the column.
4. The first `columns` glob that matches.

Globs match the whole column name and ignore case. `*email*` matches `email` and `recipient_email`, while `email`
matches only `email`. List `keep` exceptions before the globs they override, as `"*_id": keep` is above.

## Many files

Each file can have its own `sanitize:`, so a component's `tapas.yml` sanitizes the tables it samples.

```yaml
# components/payroll/tapas.yml
samplers:
  - table: payroll_runs
    limit: all
    deps:
      employee_id: employees.id
sanitize:
  tables:
    employees:                          # reached only through deps, and still covered
      ssn: { fake: ssn }
```

```yaml
# tapas/shared.yml
sanitize:
  columns:
    "*email*": { fake: email }
```

No rule depends on the order your files load in, because of three limits.

- Only one file can have `sanitize.columns`.
- Several files can have rules for the same table, but not for the same column.
- Two files' globs can't both match the same column. Name the column in one of them.

## Checks

`tapas validate --source` and `tapas plan --source` warn about each column whose name looks personal and that no rule
covers, so a new column doesn't slip through:

```text
warning: users.recovery_email looks like an email address, but no sanitize rule covers it; add a rule, or `keep` to leave it as it is
```

The check reads names only. It ignores case and separators, so `Email`, `e_mail` and `userEmail` are alike.

| Looks like | When the name has |
| --- | --- |
| A secret | `password`, `passwd`, `token`, `secret`, `apikey`, `accesskey` or `privatekey`, or the word `pwd` |
| An email address | `email` |
| A phone number | `phone` |
| A government ID | `socialsecurity` or `passport`, or the word `ssn` |
| A person's name | `firstname`, `lastname`, `fullname` or `surname` |
| A date of birth | `birth`, or the word `dob` |
| Payment details | `creditcard`, or the word `iban` |

It skips a name that only describes or points at such data: one that starts with `is` or `has`, or ends with `id`,
`ids`, `at`, `on`, `count`, `type`, `kind`, `status`, `verified`, `confirmed`, `sent` or `enabled`, such as
`email_id` or `phone_verified`. It misses what a name doesn't say, such as `street`, `card_number`, or a `notes` column
full of emails. Write rules for those yourself.

Before it extracts anything, a run reads the columns of the tables your rules cover, in one query. It refuses to start
when any of these happens.

- A table's rule names a column the table doesn't have. This way a typo can't let a column through.
- A rule matches a column that a reference follows, from either side of a foreign key, `deps` or `of`. Changing it
  would break the reference. See [the error](tuning.md#cant-be-sanitized-because-a-reference-follows-it).
- A text fake, a template, or a value that isn't a number goes into a numeric column.
- A fake, a template, or a value that isn't made of `0`s and `1`s goes into a Postgres `bit` or `bit varying` column.
  See [Bit columns](#bit-columns).
- A fake, or a value that isn't a finite number, goes into a MySQL `bit` column.
- A `value` is longer than its column.
- A template uses a column that is missing, or sanitized too. A sanitized column would put its original value back.

`tapas validate` doesn't make these checks; only a run does. `tapas plan` lists each table's own rules, but not which
columns the globs match.

### Bit columns

A Postgres `bit` or `bit varying` column holds a string of bits, which is neither a number nor text. No fake makes
one, so such a column takes only `null`, `keep`, or a `value` of `0`s and `1`s:

```yaml
sanitize:
  tables:
    devices:
      flags: { value: "00001111" }      # a bit(8)
      pin: null
```

- Quote the value. YAML reads a long run of digits as a number, and rounds it.
- A `bit(8)` takes exactly eight bits. tapas refuses a value that is too long, and Postgres refuses one that is too
  short as it loads the row.

MySQL's `bit` holds a number, kept as bits. No fake makes one either, not even a fake of digits such as `ssn`, so
the column takes only `null`, `keep`, or a `value` that is that number:

```yaml
sanitize:
  tables:
    devices:
      flags: { value: 7 }               # a bit(8) then holds 00000111
      active: { value: 1 }              # a bit(1)
```

- Write the decimal number, not its bits: `7`, not `00000111`, which MySQL reads as one hundred and eleven.
- tapas writes the number as it is, without quotes: MySQL reads a quoted `'7'` as the character's bits, 55.
- A number that doesn't fit the column is MySQL's to refuse or round, as for any numeric column.
- The number must be finite. tapas refuses `inf` and `nan`, which a float column takes.

## Sanitizing in place

[`tapas sanitize`](cli.md#tapas-sanitize) applies the same `sanitize:` rules to a whole database, so one `tapas.yml`
defines what is cleaned in a sample and in a QA restore. It writes `UPDATE`s, and the database makes every replacement.

```yaml
sanitize:
  columns:
    "*email*": { fake: email }
  tables:
    users:
      ssn: { fake: ssn }
      password_digest: { value: Redacted }
```

```sql
-- MySQL
UPDATE `users` SET
  `email` = CASE WHEN `email` IS NULL OR `email` = '' THEN `email` ELSE LEFT(CONCAT(ELT(1 + MOD(…), 'ada', …), '.', …,
            SUBSTRING(SHA2(CONCAT(@tapas_secret, ':email:', LOWER(CAST(`email` AS CHAR))), 256), 33, 12),
            '@example.', ELT(1 + MOD(…), 'com', 'net', 'org')), 255) END,
  `password_digest` = CASE WHEN `password_digest` IS NULL OR `password_digest` = '' THEN `password_digest`
                      ELSE 'Redacted' END
WHERE `id` > 50000 AND `id` <= 100000;
```

- `null`, `value`, `template` and `keep` mean what they do in a sample. `NULL` and empty values stay as they are.
- A fake is a SHA-256 of the secret, the fake's name and the lowercased value, which picks from the same lists and
  ranges as [Fake values](#fake-values). There is no `RAND()`. The same value and secret give the same fake in every
  row, table and run, so joins on a sanitized column still match, and `--secret` is what keeps it secret. Without
  the secret, nobody can fake candidate values and match them against the result.
- These fakes aren't the ones `tapas run` makes. `run` makes its fakes in Rust from `--sanitize-seed`, and `sanitize`
  makes them in SQL from `--secret`, so the same email gets a different fake from each.
- A fake is cut to its column's length. A Postgres column of another type, such as `date`, `bytea` or a number,
  gets a cast from the text the fake makes.
- A rule that matches a column a reference follows is refused, as in a run. References come from the database's
  foreign keys, on both sides, and from the `deps` and `of` of your configs.

## How values are written

tapas writes fixed and fake values as quoted strings. A template becomes SQL that the database runs as it loads the
row, cut to the column's size. A `NULL` column makes the whole value `NULL`. With `email` as a template and
`first_name` as a fake:

```sql
-- MySQL
INSERT INTO `users` (`id`, `email`, `first_name`, …) VALUES
(12, LEFT(CONCAT('user_', 12, '@example.com'), 255), 'Mateo', …);
-- Postgres
INSERT INTO "users" ("id", "email", "first_name", …) OVERRIDING SYSTEM VALUE VALUES
('12', LEFT(CAST('user_' || '12' || '@example.com' AS text), 255), 'Mateo', …);
```

tapas works out duplicate rows and the values children follow from the original values, before sanitizing. So
sanitizing never changes which rows land in the sample.
