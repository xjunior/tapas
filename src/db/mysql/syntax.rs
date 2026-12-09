//! What MySQL's SQL looks like.

use crate::db::dialect::Syntax;
use crate::schema::TypeFamily;
use crate::sql::OnConflict;

/// MySQL's [`Syntax`].
pub(crate) struct MySql;

impl Syntax for MySql {
    const NAME: &'static str = "MySQL";
    const QUOTE: u8 = b'`';
    const BINARY_PREFIX: &'static [u8] = b"X'";
    const EMPTY_BINARY: &'static [u8] = b"X''";
    const BACKSLASH_ESCAPES: bool = true;
    const VALUES_CLAUSE: &'static [u8] = b") VALUES\n";
    const FILE_HEADER: &'static [u8] = b"SET NAMES utf8mb4;\nSET FOREIGN_KEY_CHECKS=0;\n\n";
    const FOREIGN_KEYS_QUERY: &'static str = "SELECT CONSTRAINT_NAME, TABLE_NAME, COLUMN_NAME, \
         REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME \
         FROM information_schema.KEY_COLUMN_USAGE \
         WHERE TABLE_SCHEMA = DATABASE() AND REFERENCED_TABLE_SCHEMA = DATABASE() \
         ORDER BY TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION";
    const PRIMARY_KEYS_QUERY: &'static str = "SELECT TABLE_NAME, COLUMN_NAME \
         FROM information_schema.KEY_COLUMN_USAGE \
         WHERE TABLE_SCHEMA = DATABASE() AND CONSTRAINT_NAME = 'PRIMARY' \
         ORDER BY TABLE_NAME, ORDINAL_POSITION";
    const SCHEMA_QUERY: &'static str = "SELECT t.TABLE_NAME, c.COLUMN_NAME, c.DATA_TYPE, t.TABLE_ROWS \
         FROM information_schema.TABLES t \
         LEFT JOIN information_schema.COLUMNS c \
         ON c.TABLE_SCHEMA = t.TABLE_SCHEMA AND c.TABLE_NAME = t.TABLE_NAME \
         WHERE t.TABLE_SCHEMA = DATABASE() AND t.TABLE_TYPE = 'BASE TABLE' \
         ORDER BY t.TABLE_NAME, c.ORDINAL_POSITION";
    // The server's own id, which a copy of its data directory would share, so also the machine
    // and the port it listens on.
    const IDENTITY_QUERY: &'static str = "SELECT @@server_uuid, @@hostname, @@port, DATABASE()";
    const COLUMNS_QUERY: (&'static [u8], &'static [u8]) = (
        b"SELECT TABLE_NAME, COLUMN_NAME, DATA_TYPE, CHARACTER_MAXIMUM_LENGTH \
          FROM information_schema.COLUMNS \
          WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME IN (",
        b") ORDER BY TABLE_NAME, ORDINAL_POSITION",
    );
    const CONCAT: (&'static [u8], &'static [u8], &'static [u8]) = (b"CONCAT(", b", ", b")");
    const BEGIN: &'static str = "START TRANSACTION";
    // DROP, CREATE and TRUNCATE commit at once, ending the transaction the run's rows belong in.
    const DDL_COMMITS: bool = true;
    // EXPLAIN plans a query without running it, and says how many rows it would read.
    const EXPLAINS: bool = true;
    const TRUNCATES_TOGETHER: bool = false;
    // The footer only puts the foreign key checks back.
    const RUNS_FOOTER: bool = false;
    // MySQL can't make a TEXT column the key without a prefix length.
    const DONE_TABLE_KEY: &'static str = "VARCHAR(255) NOT NULL PRIMARY KEY";

    fn push_text(out: &mut Vec<u8>, bytes: &[u8]) {
        out.reserve(bytes.len() + 2);
        out.push(b'\'');
        for &byte in bytes {
            match byte {
                b'\'' => out.extend_from_slice(b"\\'"),
                b'\\' => out.extend_from_slice(b"\\\\"),
                0 => out.extend_from_slice(b"\\0"),
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                0x1a => out.extend_from_slice(b"\\Z"),
                _ => out.push(byte),
            }
        }
        out.push(b'\'');
    }

    fn push_raw_text(out: &mut Vec<u8>, literal: &[u8]) {
        let mut bytes = literal[1..literal.len() - 1].iter();
        while let Some(&byte) = bytes.next() {
            if byte != b'\\' {
                out.push(byte);
                continue;
            }
            let escaped = bytes
                .next()
                .expect("push_text follows every backslash with the escaped byte");
            out.push(match escaped {
                b'0' => 0,
                b'n' => b'\n',
                b'r' => b'\r',
                b'Z' => 0x1a,
                other => *other,
            });
        }
    }

    // Not INSERT IGNORE, which also hides truncated values and NOT NULL violations. Setting a
    // column to itself changes nothing, so only a duplicate key is ignored. The row alias form of
    // an update needs MySQL 8.0.19; `VALUES(column)` is deprecated.
    fn push_on_conflict(out: &mut Vec<u8>, on_conflict: OnConflict<'_>, columns: &[String]) {
        // An INSERT has at least one column.
        match on_conflict {
            OnConflict::Fail => {}
            OnConflict::Skip => {
                out.extend_from_slice(b"\nON DUPLICATE KEY UPDATE ");
                Self::push_identifier(out, &columns[0]);
                out.extend_from_slice(b" = ");
                Self::push_identifier(out, &columns[0]);
            }
            OnConflict::Update { .. } => {
                out.extend_from_slice(b"\nAS new\nON DUPLICATE KEY UPDATE ");
                for (index, column) in columns.iter().enumerate() {
                    if index > 0 {
                        out.extend_from_slice(b", ");
                    }
                    Self::push_identifier(out, column);
                    out.extend_from_slice(b" = new.");
                    Self::push_identifier(out, column);
                }
            }
        }
    }

    fn file_footer(_tables: &[&str]) -> Vec<u8> {
        b"\nSET FOREIGN_KEY_CHECKS=1;\n".to_vec()
    }

    fn cutoff(amount: u32, unit: &str) -> String {
        format!("CURDATE() - INTERVAL {amount} {unit}")
    }

    // A user variable lasts as long as the session.
    fn set_secret(secret: &str) -> String {
        format!("SET @tapas_secret = {secret}")
    }

    fn fake_hash(name: &str, value: &str) -> String {
        format!("SHA2(CONCAT(@tapas_secret, ':{name}:', LOWER(CAST({value} AS CHAR))), 256)")
    }

    // CONV reads hex digits as a number.
    fn hash_number(hash: &str, start: usize) -> String {
        format!("CAST(CONV(SUBSTRING({hash}, {start}, 8), 16, 10) AS UNSIGNED)")
    }

    fn hash_digit(hash: &str, index: usize) -> String {
        format!("MOD(CONV(SUBSTRING({hash}, {index}, 1), 16, 10), 10)")
    }

    fn pick(choice: &str, list: &str) -> String {
        format!("ELT({choice}, {list})")
    }

    fn substring(text: &str, start: usize, length: usize) -> String {
        format!("SUBSTRING({text}, {start}, {length})")
    }

    fn as_text(expression: &str) -> String {
        format!("CAST({expression} AS CHAR)")
    }

    // A comparison is already 1 or 0.
    fn truth_as_number(condition: &str) -> String {
        format!("({condition})")
    }

    // MySQL converts text to the column's type when it assigns.
    fn assigned(value: String, _family: TypeFamily, _data_type: &str) -> String {
        value
    }

    // `DATA_TYPE` in information_schema.COLUMNS: `int`, never `integer`; `double` for REAL.
    fn type_family(name: &str) -> TypeFamily {
        match name {
            "tinyint" | "smallint" | "mediumint" | "int" | "bigint" => TypeFamily::WholeNumber,
            "decimal" => TypeFamily::Decimal,
            "float" | "double" => TypeFamily::Float,
            "bit" => TypeFamily::Bit,
            "year" => TypeFamily::Year,
            "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" => {
                TypeFamily::Text
            }
            "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" => {
                TypeFamily::Binary
            }
            "date" | "datetime" | "timestamp" => TypeFamily::DateTime,
            _ => TypeFamily::Other,
        }
    }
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
                &["tinyint", "smallint", "mediumint", "int", "bigint"][..],
            ),
            (TypeFamily::Decimal, &["decimal"]),
            (TypeFamily::Float, &["float", "double"]),
            (TypeFamily::Bit, &["bit"]),
            (TypeFamily::Year, &["YEAR"]),
            (TypeFamily::Text, &["varchar", "text", "longtext"]),
            (TypeFamily::Binary, &["varbinary", "blob"]),
            (TypeFamily::DateTime, &["date", "datetime", "timestamp"]),
            (TypeFamily::Other, &["time", "json", "enum", "integer"]),
        ];
        for (family, names) in families {
            for name in names {
                assert_eq!(Dialect::MySql.type_family(name), family, "{name}");
            }
        }
        assert_eq!(
            Dialect::MySql.type_family("int(11)"),
            TypeFamily::WholeNumber,
            "a size doesn't change the type"
        );
    }
}
