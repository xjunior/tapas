//! Makes a target database's tables ready for the sample: creates, replaces or empties them.

use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::mpsc;
use tokio::time;

use crate::db::Dialect;
use crate::db::Source;
use crate::output::{Checkpoint, Create, Message, Output, OutputStopped, Statement};
use crate::progress::activity::Phase;
use crate::progress::run_report::RunReport;
use crate::schema::TableDefinition;
use crate::sql;

/// How often a long step logs how far it got.
const PROGRESS_EVERY: Duration = Duration::from_secs(10);

/// Says when a long step is due another line of progress.
#[derive(Debug)]
struct Pace {
    last: Instant,
}

impl Pace {
    /// Starts at `now`, so the first line is due [`PROGRESS_EVERY`] later.
    fn new(now: Instant) -> Self {
        Self { last: now }
    }

    /// Returns whether a line is due at `now`, and counts from `now` when it is.
    fn due(&mut self, now: Instant) -> bool {
        let due = now.saturating_duration_since(self.last) >= PROGRESS_EVERY;
        if due {
            self.last = now;
        }
        due
    }
}

/// How often a run that waits for the target looks at how far it got.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// Returns the log line for a source that read `read` of `all` table definitions.
fn read_so_far(read: usize, all: usize) -> String {
    format!("read {read} of {all} table definitions")
}

/// Returns the log line for a target that ran `ran` of the `all` statements on its tables.
fn ran_so_far(ran: usize, all: usize) -> String {
    format!("ran {ran} of {all} statements on the target")
}

/// Returns the log line for a `warning` the target gave as it ran the statements on its tables.
fn warned(warning: &str) -> String {
    format!("the target warns: {warning}")
}

/// The statements a target runs on its tables, counted as the writer finishes them.
struct TargetStep<'run> {
    report: &'run RunReport,
    /// The statements the writer had finished when the step started.
    before: u64,
    all: usize,
    pace: Pace,
}

impl<'run> TargetStep<'run> {
    /// Starts the step of `all` statements, and tells `report` so.
    fn start(report: &'run RunReport, all: usize) -> Self {
        report.steps(Phase::PreparingTables, 0, all);
        Self {
            report,
            before: report.statements_written(),
            all,
            pace: Pace::new(Instant::now()),
        }
    }

    /// Tells the report how many statements the target ran so far, and logs it when a line is
    /// due.
    fn look(&mut self) {
        let ran = (self.report.statements_written() - self.before) as usize;
        self.report.steps(Phase::PreparingTables, ran, self.all);
        if ran < self.all && self.pace.due(Instant::now()) {
            self.report.log(&ran_so_far(ran, self.all));
        }
    }
}

/// Counts `tables`, as in `1 table` or `2 tables`.
fn counted(tables: usize) -> String {
    let noun = if tables == 1 { "table" } else { "tables" };
    format!("{tables} {noun}")
}

/// Returns the log line for what a target does to its `tables` tables before the rows go in, or
/// nothing when it leaves them alone.
fn preparing(create: Create, truncate: bool, tables: usize) -> Option<String> {
    let tables = counted(tables);
    match (create, truncate) {
        (Create::Never, false) => None,
        (Create::Never, true) => Some(format!("emptying {tables} in the target")),
        (Create::Missing, false) => Some(format!(
            "creating {tables} in the target, unless they exist"
        )),
        (Create::Missing, true) => Some(format!(
            "creating {tables} in the target, unless they exist, and emptying them"
        )),
        (Create::Replace, _) => Some(format!("dropping and creating {tables} in the target")),
    }
}

/// Reads the definition of each of `tables` from `source`, telling `report` that it does and,
/// while a source that answers a table at a time takes long, how far it got.
async fn read_definitions(
    source: &Source,
    tables: &[&str],
    report: &RunReport,
) -> Result<Vec<TableDefinition>> {
    let all = tables.len();
    report.steps(Phase::ReadingDefinitions, 0, all);
    report.log(&format!(
        "reading the definitions of {} from the source",
        counted(all)
    ));
    let mut pace = Pace::new(Instant::now());
    source
        .definitions(tables, |read| {
            report.steps(Phase::ReadingDefinitions, read, all);
            if read < all && pace.due(Instant::now()) {
                report.log(&read_so_far(read, all));
            }
        })
        .await
}

/// The line that opens the statements in a SQL file, since loading the file runs them.
const FILE_NOTE: &str =
    "-- tapas: these statements drop, create or empty tables when this file is loaded.\n";

/// Returns the statements that make `tables` ready, in the order to run them. `definitions` holds
/// each table's definition, in the order of `tables`, and is only read when `create` asks for
/// tables to be made.
#[must_use]
pub fn statements(
    dialect: Dialect,
    tables: &[&str],
    create: Create,
    truncate: bool,
    definitions: &[TableDefinition],
) -> Vec<String> {
    let mut statements = ready(dialect, tables, create, truncate, definitions);
    // A database that commits as it runs any of these ends the transaction the run's rows belong
    // in, so a new one starts.
    if dialect.ddl_commits() && !statements.is_empty() {
        statements.push(sql::begin(dialect).to_string());
    }
    statements
}

/// Returns the statements of [`statements`] as the text of a SQL file: each ends in `;`, and a
/// note says that loading the file runs them. A file has no transaction to restart. Empty when
/// there is nothing to do.
#[must_use]
pub fn file_statements(
    dialect: Dialect,
    tables: &[&str],
    create: Create,
    truncate: bool,
    definitions: &[TableDefinition],
) -> Vec<u8> {
    let statements = ready(dialect, tables, create, truncate, definitions);
    if statements.is_empty() {
        return Vec::new();
    }
    let mut text = String::from(FILE_NOTE);
    for statement in &statements {
        text.push_str(statement);
        text.push_str(";\n");
    }
    text.push('\n');
    text.into_bytes()
}

fn ready(
    dialect: Dialect,
    tables: &[&str],
    create: Create,
    truncate: bool,
    definitions: &[TableDefinition],
) -> Vec<String> {
    let mut statements = Vec::new();
    match create {
        Create::Never => {}
        Create::Missing => statements.extend(dialect.create_missing_tables(definitions)),
        Create::Replace => {
            statements.push(sql::drop_tables(dialect, tables));
            statements.extend(dialect.create_tables(definitions));
        }
    }
    // A table made just now is empty.
    if truncate && create != Create::Replace {
        statements.extend(sql::truncate_tables(dialect, tables));
    }
    statements
}

/// Sends the output the statements that make `tables` ready. A database also gets a checkpoint,
/// so a target that commits per table keeps them. Reads each table's definition from `source`
/// when `create` asks for tables to be made. Sends nothing when there is nothing to do.
///
/// A source with many tables takes minutes to read, and a target as long to run the statements,
/// so `report` hears what goes on: a log line as each step starts, how far it got every
/// [`PROGRESS_EVERY`] after that, and the phase and its count for a display.
pub(crate) async fn make_ready(
    source: &Source,
    tables: &[&str],
    create: Create,
    truncate: bool,
    output: &Output,
    sender: &mpsc::Sender<Message>,
    report: &RunReport,
) -> Result<()> {
    let definitions = match create {
        Create::Never => Vec::new(),
        Create::Missing | Create::Replace => read_definitions(source, tables, report).await?,
    };
    match output {
        // A SQL file gets them as text between its header and the first INSERT.
        Output::File(_) => {
            let text = file_statements(source.dialect(), tables, create, truncate, &definitions);
            if text.is_empty() {
                return Ok(());
            }
            sender
                .send(Message::Statement(Statement::without_rows(text)))
                .await
                .map_err(|_| OutputStopped.into())
        }
        // A target database runs them, then commits.
        Output::Database(_) => {
            let statements = statements(source.dialect(), tables, create, truncate, &definitions);
            if statements.is_empty() {
                return Ok(());
            }
            let mut step = TargetStep::start(report, statements.len());
            if let Some(line) = preparing(create, truncate, tables.len()) {
                report.log(&line);
            }
            for statement in statements {
                sender
                    .send(Message::Statement(Statement::without_rows(
                        statement.into_bytes(),
                    )))
                    .await
                    .map_err(|_| OutputStopped)?;
                step.look();
            }
            sender
                .send(Message::Checkpoint(Checkpoint::Prepared))
                .await
                .map_err(|_| OutputStopped)?;
            // The queue holds more statements than a small plan has, so they are sent long
            // before the target ran them. The first row waits until it did.
            let warnings = loop {
                tokio::select! {
                    warnings = report.tables_prepared() => break warnings,
                    () = time::sleep(LOOK_EVERY) => step.look(),
                }
            };
            // What the target skipped, such as a trigger whose function it lacks.
            for warning in &warnings {
                report.log(&warned(warning));
            }
            report.log("the target's tables are ready");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definitions() -> Vec<TableDefinition> {
        let definition = |table: &str| TableDefinition {
            table: table.to_string(),
            create: format!("CREATE TABLE `{table}` (id int)"),
            additions: Vec::new(),
            triggers: Vec::new(),
            foreign_keys: Vec::new(),
        };
        vec![definition("users"), definition("orders")]
    }

    #[test]
    fn the_log_says_what_happens_to_the_tables() {
        let line = |create, truncate, tables| preparing(create, truncate, tables);
        assert_eq!(line(Create::Never, false, 2), None, "they are left alone");
        assert_eq!(
            line(Create::Never, true, 1743).as_deref(),
            Some("emptying 1743 tables in the target")
        );
        assert_eq!(
            line(Create::Missing, false, 2).as_deref(),
            Some("creating 2 tables in the target, unless they exist")
        );
        assert_eq!(
            line(Create::Missing, true, 2).as_deref(),
            Some("creating 2 tables in the target, unless they exist, and emptying them")
        );
        assert_eq!(
            line(Create::Replace, false, 1).as_deref(),
            Some("dropping and creating 1 table in the target"),
            "one table isn't `1 tables`"
        );
    }

    #[test]
    fn the_log_says_how_far_a_long_step_got() {
        assert_eq!(read_so_far(71, 1743), "read 71 of 1743 table definitions");
        assert_eq!(
            ran_so_far(1162, 1745),
            "ran 1162 of 1745 statements on the target"
        );
        assert_eq!(
            warned("tapas skipped the trigger audit of the table users: no function"),
            "the target warns: tapas skipped the trigger audit of the table users: no function"
        );
    }

    #[test]
    fn a_long_step_is_due_a_line_of_progress_every_ten_seconds() {
        let start = Instant::now();
        let mut pace = Pace::new(start);
        let after = |seconds| start + Duration::from_secs(seconds);
        assert!(!pace.due(after(9)), "too soon");
        assert!(pace.due(after(10)));
        assert!(!pace.due(after(19)), "it counts from the last line");
        assert!(pace.due(after(20)));
    }

    #[test]
    fn does_nothing_by_default() {
        assert!(
            statements(
                Dialect::MySql,
                &["users", "orders"],
                Create::Never,
                false,
                &[]
            )
            .is_empty()
        );
    }

    #[test]
    fn truncates_every_table_and_goes_back_to_a_transaction_on_mysql() {
        assert_eq!(
            statements(
                Dialect::MySql,
                &["users", "orders"],
                Create::Never,
                true,
                &[]
            ),
            [
                "TRUNCATE TABLE `users`",
                "TRUNCATE TABLE `orders`",
                "START TRANSACTION"
            ]
        );
    }

    #[test]
    fn postgres_truncates_in_one_statement_and_needs_no_new_transaction() {
        assert_eq!(
            statements(
                Dialect::Postgres,
                &["users", "orders"],
                Create::Never,
                true,
                &[]
            ),
            [r#"TRUNCATE TABLE "users", "orders""#]
        );
    }

    #[test]
    fn a_file_gets_every_statement_ended_and_no_new_transaction() {
        let script = file_statements(
            Dialect::MySql,
            &["users", "orders"],
            Create::Replace,
            false,
            &definitions(),
        );
        assert_eq!(
            String::from_utf8(script).expect("the statements are UTF-8"),
            format!(
                "{FILE_NOTE}\
                 DROP TABLE IF EXISTS `users`, `orders`;\n\
                 CREATE TABLE `users` (id int);\n\
                 CREATE TABLE `orders` (id int);\n\n"
            )
        );
    }

    #[test]
    fn a_file_truncates_each_table_on_mysql_and_all_in_one_on_postgres() {
        let mysql = file_statements(Dialect::MySql, &["users"], Create::Never, true, &[]);
        assert_eq!(
            String::from_utf8(mysql).expect("the statements are UTF-8"),
            format!("{FILE_NOTE}TRUNCATE TABLE `users`;\n\n")
        );
        let postgres = file_statements(
            Dialect::Postgres,
            &["users", "orders"],
            Create::Never,
            true,
            &[],
        );
        assert_eq!(
            String::from_utf8(postgres).expect("the statements are UTF-8"),
            format!("{FILE_NOTE}TRUNCATE TABLE \"users\", \"orders\";\n\n")
        );
    }

    #[test]
    fn a_file_with_nothing_to_prepare_gets_nothing() {
        assert!(file_statements(Dialect::MySql, &["users"], Create::Never, false, &[]).is_empty());
    }

    #[test]
    fn creates_only_the_missing_tables() {
        assert_eq!(
            statements(
                Dialect::MySql,
                &["users", "orders"],
                Create::Missing,
                false,
                &definitions()
            ),
            [
                "CREATE TABLE IF NOT EXISTS `users` (id int)",
                "CREATE TABLE IF NOT EXISTS `orders` (id int)",
                "START TRANSACTION"
            ]
        );
    }

    #[test]
    fn creates_the_missing_tables_and_then_empties_all_of_them() {
        // Each database's `ddl.rs` pins how it creates a missing table.
        let mut expected = Dialect::Postgres.create_missing_tables(&definitions());
        assert!(!expected.is_empty());
        expected.push(r#"TRUNCATE TABLE "users", "orders""#.to_string());
        assert_eq!(
            statements(
                Dialect::Postgres,
                &["users", "orders"],
                Create::Missing,
                true,
                &definitions()
            ),
            expected
        );
    }

    #[test]
    fn replaces_every_table_and_does_not_truncate_what_it_just_made() {
        assert_eq!(
            statements(
                Dialect::Postgres,
                &["users", "orders"],
                Create::Replace,
                true,
                &definitions()
            ),
            [
                r#"DROP TABLE IF EXISTS "users", "orders""#,
                "CREATE TABLE `users` (id int)",
                "CREATE TABLE `orders` (id int)"
            ]
        );
    }
}
