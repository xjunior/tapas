//! What Postgres's SQL looks like.

use crate::db::dialect::Syntax;
use crate::schema::{Trigger, TypeFamily};
use crate::sql::OnConflict;

/// Postgres's [`Syntax`].
pub(crate) struct Postgres;

impl Syntax for Postgres {
    const NAME: &'static str = "Postgres";
    const QUOTE: u8 = b'"';
    const BINARY_PREFIX: &'static [u8] = b"'\\x";
    const EMPTY_BINARY: &'static [u8] = b"'\\x'";
    const BACKSLASH_ESCAPES: bool = false;
    // Identity columns declared GENERATED ALWAYS take the copied values too.
    const VALUES_CLAUSE: &'static [u8] = b") OVERRIDING SYSTEM VALUE VALUES\n";
    // A replica's role skips foreign key checks, which a sample's tables can't pass in the order
    // they're written.
    const FILE_HEADER: &'static [u8] = b"SET client_encoding = 'UTF8';\n\
          SET standard_conforming_strings = on;\n\
          SET session_replication_role = replica;\n\n";
    const FOREIGN_KEYS_QUERY: &'static str = "SELECT c.conname, t.relname, a.attname, p.relname, pa.attname \
         FROM pg_constraint c \
         JOIN pg_class t ON t.oid = c.conrelid \
         JOIN pg_class p ON p.oid = c.confrelid \
         CROSS JOIN LATERAL unnest(c.conkey, c.confkey) WITH ORDINALITY AS k(child, parent, position) \
         JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.child \
         JOIN pg_attribute pa ON pa.attrelid = c.confrelid AND pa.attnum = k.parent \
         WHERE c.contype = 'f' AND t.relnamespace = current_schema()::regnamespace \
         AND p.relnamespace = current_schema()::regnamespace \
         ORDER BY t.relname, c.conname, k.position";
    const PRIMARY_KEYS_QUERY: &'static str = "SELECT t.relname, a.attname \
         FROM pg_constraint c \
         JOIN pg_class t ON t.oid = c.conrelid \
         CROSS JOIN LATERAL unnest(c.conkey) WITH ORDINALITY AS k(child, position) \
         JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.child \
         WHERE c.contype = 'p' AND t.relnamespace = current_schema()::regnamespace \
         ORDER BY t.relname, k.position";
    // A partition is part of a table, not a table. A negative estimate means no statistics yet.
    const SCHEMA_QUERY: &'static str = "SELECT c.relname, a.attname, format_type(a.atttypid, NULL), \
         c.reltuples::bigint \
         FROM pg_class c \
         LEFT JOIN pg_attribute a \
         ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
         WHERE c.relnamespace = current_schema()::regnamespace \
         AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
         ORDER BY c.relname, a.attnum";
    // No two servers start in the same microsecond, and a server restored from another's backup
    // starts at its own. As seconds, so the session's time zone doesn't change how it reads.
    const IDENTITY_QUERY: &'static str = "SELECT extract(epoch FROM pg_postmaster_start_time()), oid \
         FROM pg_database WHERE datname = current_database()";
    const COLUMNS_QUERY: (&'static [u8], &'static [u8]) = (
        b"SELECT table_name, column_name, data_type, character_maximum_length \
          FROM information_schema.columns \
          WHERE table_schema = current_schema() AND table_name IN (",
        b") ORDER BY table_name, ordinal_position",
    );
    // Postgres's CONCAT skips NULLs; `||` turns them into NULL, as MySQL's CONCAT does.
    const CONCAT: (&'static [u8], &'static [u8], &'static [u8]) = (b"CAST(", b" || ", b" AS text)");
    const BEGIN: &'static str = "BEGIN";
    // DROP, CREATE and TRUNCATE are part of the transaction, like any other statement.
    const DDL_COMMITS: bool = false;
    // tapas reads only MySQL's EXPLAIN.
    const EXPLAINS: bool = false;
    // Postgres refuses to truncate a table another one references unless both go in the same
    // statement.
    const TRUNCATES_TOGETHER: bool = true;
    // The footer moves the sequences past the copied rows, so rows the target numbers itself don't
    // clash with them.
    const RUNS_FOOTER: bool = true;
    const DONE_TABLE_KEY: &'static str = "text PRIMARY KEY";

    // Only quotes need escaping: tapas sets standard_conforming_strings, so a backslash is a
    // plain character.
    fn push_text(out: &mut Vec<u8>, bytes: &[u8]) {
        out.reserve(bytes.len() + 2);
        out.push(b'\'');
        for (index, part) in bytes.split(|&byte| byte == b'\'').enumerate() {
            if index > 0 {
                out.extend_from_slice(b"''");
            }
            out.extend_from_slice(part);
        }
        out.push(b'\'');
    }

    fn push_raw_text(out: &mut Vec<u8>, literal: &[u8]) {
        let mut bytes = literal[1..literal.len() - 1].iter();
        while let Some(&byte) = bytes.next() {
            out.push(byte);
            if byte == b'\'' {
                // push_text doubles every quote; skip the second one.
                bytes.next();
            }
        }
    }

    // `ON CONFLICT` ignores only unique violations, so other errors still fail. An update names
    // the primary key, and sets the columns outside it; a table without one, or with nothing
    // outside it, falls back to skipping.
    fn push_on_conflict(out: &mut Vec<u8>, on_conflict: OnConflict<'_>, columns: &[String]) {
        let key = match on_conflict {
            OnConflict::Fail => return,
            OnConflict::Skip => &[][..],
            OnConflict::Update { key } => key,
        };
        let mut updated = columns
            .iter()
            .filter(|column| !key.contains(column))
            .peekable();
        if key.is_empty() || updated.peek().is_none() {
            out.extend_from_slice(b"\nON CONFLICT DO NOTHING");
            return;
        }
        out.extend_from_slice(b"\nON CONFLICT (");
        for (index, column) in key.iter().enumerate() {
            if index > 0 {
                out.extend_from_slice(b", ");
            }
            Self::push_identifier(out, column);
        }
        out.extend_from_slice(b") DO UPDATE SET ");
        for (index, column) in updated.enumerate() {
            if index > 0 {
                out.extend_from_slice(b", ");
            }
            Self::push_identifier(out, column);
            out.extend_from_slice(b" = EXCLUDED.");
            Self::push_identifier(out, column);
        }
    }

    fn file_footer(tables: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        if !tables.is_empty() {
            push_sequence_reset(&mut out, tables);
        }
        out.extend_from_slice(b"\nRESET session_replication_role;\n");
        out
    }

    fn create_triggers(triggers: &[Trigger]) -> Vec<String> {
        let definitions = triggers.iter().map(|trigger| trigger.definition.clone());
        definitions.collect()
    }

    // psql reads a body between dollar quotes as part of its statement.
    fn end_in_file(out: &mut String, statement: &str) {
        out.push_str(statement);
        out.push_str(";\n");
    }

    fn cutoff(amount: u32, unit: &str) -> String {
        format!("CURRENT_DATE - INTERVAL '{amount} {unit}'")
    }

    // Postgres has no session variables; a custom setting lasts as long as the session.
    fn set_secret(secret: &str) -> String {
        format!("SELECT set_config('tapas.secret', {secret}, false)")
    }

    fn fake_hash(name: &str, value: &str) -> String {
        format!(
            "encode(sha256(convert_to(current_setting('tapas.secret') || ':{name}:' || \
             lower(CAST({value} AS text)), 'UTF8')), 'hex')"
        )
    }

    // Postgres reads hex digits as a bit string, which casts to a number.
    fn hash_number(hash: &str, start: usize) -> String {
        format!("CAST(CAST('x' || substr({hash}, {start}, 8) AS bit(32)) AS bigint)")
    }

    fn hash_digit(hash: &str, index: usize) -> String {
        format!("MOD(CAST(CAST('x' || substr({hash}, {index}, 1) AS bit(4)) AS integer), 10)")
    }

    fn pick(choice: &str, list: &str) -> String {
        format!("(ARRAY[{list}])[{choice}]")
    }

    fn substring(text: &str, start: usize, length: usize) -> String {
        format!("substr({text}, {start}, {length})")
    }

    fn as_text(expression: &str) -> String {
        format!("CAST({expression} AS text)")
    }

    // A comparison is a boolean, which arithmetic refuses.
    fn truth_as_number(condition: &str) -> String {
        format!("CAST({condition} AS integer)")
    }

    // Postgres doesn't convert text when it assigns, so a number, date or bytes column needs a
    // cast. A string of bits gets none: its only value is a quoted literal, which Postgres reads
    // as bits, and a cast to `bit`, which is `bit(1)`, would cut it to its first bit.
    fn assigned(value: String, family: TypeFamily, data_type: &str) -> String {
        match family {
            TypeFamily::WholeNumber
            | TypeFamily::Decimal
            | TypeFamily::Float
            | TypeFamily::Bit
            | TypeFamily::Year => format!("CAST({value} AS numeric)"),
            TypeFamily::DateTime => format!("CAST({value} AS {data_type})"),
            TypeFamily::Binary => format!("convert_to({value}, 'UTF8')"),
            TypeFamily::BitString | TypeFamily::Text | TypeFamily::Other => value,
        }
    }

    // The schema query names types with `format_type` and the columns query with
    // information_schema, which agree on these. An array (`integer[]` or `ARRAY`), an enum and
    // a time of day are others.
    fn type_family(name: &str) -> TypeFamily {
        match name {
            "smallint" | "integer" | "bigint" => TypeFamily::WholeNumber,
            "numeric" => TypeFamily::Decimal,
            "real" | "double precision" => TypeFamily::Float,
            "bit" | "bit varying" => TypeFamily::BitString,
            "character" | "character varying" | "text" => TypeFamily::Text,
            "bytea" => TypeFamily::Binary,
            "date" | "timestamp without time zone" | "timestamp with time zone" => {
                TypeFamily::DateTime
            }
            _ => TypeFamily::Other,
        }
    }
}

/// Appends a Postgres block that moves the sequence behind each `serial` or identity column of
/// `tables` to the column's highest value, so rows the database numbers itself don't clash
/// with copied ones. MySQL needs none: its AUTO_INCREMENT follows the rows inserted.
fn push_sequence_reset(out: &mut Vec<u8>, tables: &[&str]) {
    use std::io::Write;

    let mut regclasses = Vec::new();
    for (index, table) in tables.iter().enumerate() {
        if index > 0 {
            regclasses.extend_from_slice(b", ");
        }
        let mut name = Vec::new();
        Postgres::push_identifier(&mut name, table);
        Postgres::push_text(&mut regclasses, &name);
        regclasses.extend_from_slice(b"::regclass");
    }
    // The block is dollar-quoted, with a tag no table name holds, so none can end it early.
    let mut tag = "$tapas$".to_string();
    let mut attempt = 0;
    while regclasses
        .windows(tag.len())
        .any(|window| window == tag.as_bytes())
    {
        attempt += 1;
        tag = format!("$tapas{attempt}$");
    }

    out.extend_from_slice(format!("\nDO {tag}\n").as_bytes());
    out.extend_from_slice(
        b"DECLARE\n  serial record;\nBEGIN\n  FOR serial IN\n    \
          SELECT attrelid::regclass::text AS tbl, attname AS col,\n           \
          pg_get_serial_sequence(attrelid::regclass::text, attname) AS seq\n    \
          FROM pg_attribute\n    WHERE attrelid IN (",
    );
    out.extend_from_slice(&regclasses);
    // Writing to a `Vec` can't fail.
    let _ = write!(
        out,
        ") AND attnum > 0 AND NOT attisdropped\n  LOOP\n    \
         IF serial.seq IS NOT NULL THEN\n      \
         EXECUTE format('SELECT setval(%L, max(%I)) FROM %s HAVING max(%I) IS NOT NULL',\n        \
         serial.seq, serial.col, serial.tbl, serial.col);\n    \
         END IF;\n  END LOOP;\nEND\n{tag};\n"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Dialect;

    #[test]
    fn names_its_types() {
        let families = [
            (
                TypeFamily::WholeNumber,
                &["smallint", "integer", "bigint"][..],
            ),
            (TypeFamily::Decimal, &["numeric"]),
            (TypeFamily::Float, &["real", "double precision"]),
            (TypeFamily::BitString, &["bit", "bit varying"]),
            (
                TypeFamily::Text,
                &["character", "character varying", "text"],
            ),
            (TypeFamily::Binary, &["bytea"]),
            (
                TypeFamily::DateTime,
                &[
                    "date",
                    "timestamp without time zone",
                    "timestamp with time zone",
                ],
            ),
            (
                TypeFamily::Other,
                &[
                    "uuid",
                    "time without time zone",
                    "ARRAY",
                    "integer[]",
                    "bit[]",
                    "timestamp with time zone[]",
                ],
            ),
        ];
        for (family, names) in families {
            for name in names {
                assert_eq!(Dialect::Postgres.type_family(name), family, "{name}");
            }
        }
    }
}
