//! What MySQL's SQL looks like.

use crate::db::dialect::Syntax;
use crate::schema::{Trigger, TypeFamily};
use crate::sql::OnConflict;

/// MySQL's [`Syntax`].
pub(crate) struct MySql;

impl MySql {
    /// Returns the statement that creates the trigger `name` on `table`, from what the catalog
    /// keeps of it: when it fires (`timing` and `event`, both keywords) and its `body`. It
    /// leaves out the `DEFINER` the source has, so the trigger belongs to the user who creates
    /// it: the source's may not exist on another server, and naming another user takes a
    /// privilege that user may lack.
    pub(crate) fn trigger_definition(
        name: &str,
        timing: &str,
        event: &str,
        table: &str,
        body: &str,
    ) -> String {
        let quoted = |name: &str| {
            let mut out = Vec::with_capacity(name.len() + 2);
            Self::push_identifier(&mut out, name);
            String::from_utf8(out).expect("quoting a str adds only ASCII to it")
        };
        let (name, table) = (quoted(name), quoted(table));
        format!("CREATE TRIGGER {name} {timing} {event} ON {table} FOR EACH ROW {body}")
    }
}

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

    // A trigger keeps the `sql_mode` it was created under: MySQL reads its body by it, and runs
    // it under it whatever the session that fires it has. So each is created under its own, and
    // the session gets its mode back.
    fn create_triggers(triggers: &[Trigger]) -> Vec<String> {
        if triggers.is_empty() {
            return Vec::new();
        }
        let mut statements = Vec::with_capacity(2 * triggers.len() + 2);
        statements.push("SET @tapas_sql_mode = @@sql_mode".to_string());
        let mut set: Option<&str> = None;
        for trigger in triggers {
            if set != Some(trigger.modes.as_str()) {
                let mut statement = b"SET sql_mode = ".to_vec();
                Self::push_text(&mut statement, trigger.modes.as_bytes());
                statements.push(
                    String::from_utf8(statement).expect("quoting a str adds only ASCII to it"),
                );
                set = Some(&trigger.modes);
            }
            statements.push(trigger.definition.clone());
        }
        statements.push("SET sql_mode = @tapas_sql_mode".to_string());
        statements
    }

    // The `mysql` client splits a file on `;` wherever it finds one outside quotes and comments,
    // which cuts a body of several statements short. `DELIMITER` gives it another mark to split
    // on, one the statement doesn't hold.
    fn end_in_file(out: &mut String, statement: &str) {
        if !statement.contains(';') {
            out.push_str(statement);
            out.push_str(";\n");
            return;
        }
        let mut delimiter = String::from("$$");
        while statement.contains(&delimiter) {
            delimiter.push('$');
        }
        // On a line of its own, so a comment that ends the statement doesn't hide it.
        out.push_str(&format!(
            "DELIMITER {delimiter}\n{statement}\n{delimiter}\nDELIMITER ;\n"
        ));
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

    fn trigger(definition: &str, modes: &str) -> Trigger {
        Trigger {
            table: "users".to_string(),
            definition: definition.to_string(),
            modes: modes.to_string(),
        }
    }

    #[test]
    fn a_trigger_is_created_without_its_definer() {
        assert_eq!(
            MySql::trigger_definition("users`trim", "BEFORE", "INSERT", "users", "SET @a = 1"),
            "CREATE TRIGGER `users``trim` BEFORE INSERT ON `users` FOR EACH ROW SET @a = 1"
        );
    }

    #[test]
    fn each_trigger_is_created_under_its_own_sql_mode_and_the_session_gets_its_mode_back() {
        let triggers = [
            trigger("CREATE TRIGGER `a`", "ANSI_QUOTES"),
            trigger("CREATE TRIGGER `b`", "ANSI_QUOTES"),
            trigger("CREATE TRIGGER `c`", ""),
        ];
        assert_eq!(
            MySql::create_triggers(&triggers),
            [
                "SET @tapas_sql_mode = @@sql_mode",
                "SET sql_mode = 'ANSI_QUOTES'",
                "CREATE TRIGGER `a`",
                "CREATE TRIGGER `b`",
                "SET sql_mode = ''",
                "CREATE TRIGGER `c`",
                "SET sql_mode = @tapas_sql_mode",
            ]
        );
        assert!(
            MySql::create_triggers(&[]).is_empty(),
            "no trigger, no mode to save"
        );
    }

    #[test]
    fn a_file_puts_a_statement_that_holds_a_semicolon_under_a_delimiter_it_does_not_hold() {
        let ended = |statement| {
            let mut out = String::new();
            MySql::end_in_file(&mut out, statement);
            out
        };
        assert_eq!(ended("SET sql_mode = ''"), "SET sql_mode = '';\n");
        assert_eq!(
            ended("CREATE TRIGGER `a` BEGIN SET @a = 1; END"),
            "DELIMITER $$\nCREATE TRIGGER `a` BEGIN SET @a = 1; END\n$$\nDELIMITER ;\n"
        );
        assert_eq!(
            ended("CREATE TRIGGER `a` BEGIN SET @a = '$$'; END"),
            "DELIMITER $$$\nCREATE TRIGGER `a` BEGIN SET @a = '$$'; END\n$$$\nDELIMITER ;\n"
        );
    }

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
