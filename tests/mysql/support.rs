//! What the MySQL tests share: the server's URL, and sampling a seeded database into an empty one.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::ops::RangeInclusive;
use std::process::{Command, Stdio};
use std::{env, fs, process};

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, Row, Value};
use tapas::db::{Dialect, Side};
use tapas::output::Conflict;
use tapas::{Config, Options, Output, Plan, Since};

use super::scenarios::{Database, Gate, Rows, SessionSetting};

const URL: &str = "TAPAS_TEST_DATABASE_URL";

/// The URL of the test server, or nothing when the tests should skip. A missing URL fails under
/// CI, where skipping would hide a broken setup.
pub fn url() -> Option<String> {
    let url = env::var(URL).ok();
    if url.is_none() {
        assert!(env::var_os("CI").is_none(), "{URL} must be set in CI");
        eprintln!("{URL} not set, skipping");
    }
    url
}

pub async fn connect(base: &str) -> Result<Conn> {
    Ok(Conn::new(Opts::from_url(base)?).await?)
}

/// Drops the database `name` if it exists, and creates it empty.
pub async fn recreate(connection: &mut Conn, name: &str) -> Result<()> {
    connection
        .query_drop(format!(
            "DROP DATABASE IF EXISTS {name}; CREATE DATABASE {name}"
        ))
        .await?;
    Ok(())
}

/// Loads `sql` into `database` with the `mysql` client, as a user loads a SQL file. Returns
/// whether it did: with no client to run, a test skips itself, unless CI is set.
pub fn load_with_the_client(base: &str, database: &str, sql: &str) -> Result<bool> {
    use std::io::Write;

    let opts = Opts::from_url(base)?;
    let mut command = Command::new("mysql");
    command
        .arg("--protocol=tcp")
        .args(["--host", opts.ip_or_hostname()])
        .args(["--port", &opts.tcp_port().to_string()])
        .args(["--user", opts.user().unwrap_or("root")])
        .env("MYSQL_PWD", opts.pass().unwrap_or(""))
        .arg(database)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut client = match command.spawn() {
        Ok(client) => client,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            assert!(
                env::var_os("CI").is_none(),
                "CI needs the mysql client on its PATH"
            );
            eprintln!("no mysql client on the PATH, skipping");
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    client
        .stdin
        .take()
        .context("the client reads the file from its input")?
        .write_all(sql.as_bytes())?;
    let output = client.wait_with_output()?;
    anyhow::ensure!(
        output.status.success(),
        "the mysql client refused the file: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(true)
}

/// The ids of `table`, in order.
pub async fn ids(connection: &mut Conn, table: &str) -> Result<Vec<u64>> {
    let ids: Vec<u64> = connection
        .query(format!("SELECT id FROM {table} ORDER BY id"))
        .await?;
    Ok(ids)
}

/// The one number `query` returns.
pub async fn scalar(connection: &mut Conn, query: &str) -> Result<u64> {
    let value: Option<u64> = connection.query_first(query).await?;
    value.with_context(|| format!("`{query}` returned no rows"))
}

/// A sample loaded into a target database.
pub struct Sample {
    /// A connection to the server, for looking at the source and the target.
    pub connection: Conn,
    /// The rows tapas wrote, per table.
    pub rows: BTreeMap<String, u64>,
    pub source: String,
    pub target: String,
}

/// Extracts a sample of a database seeded with `schema` and `seed` through `samplers`, and loads
/// it into an empty copy that has `schema`. The databases are called `tapas_{name}_source` and
/// `tapas_{name}_target`.
pub async fn sample(
    base: &str,
    name: &str,
    (schema, seed): (&str, &str),
    samplers: &str,
    since: Option<&str>,
    options: Options,
) -> Result<Sample> {
    let (source, target) = (
        format!("tapas_{name}_source"),
        format!("tapas_{name}_target"),
    );
    let mut connection = connect(base).await?;
    for database in [&source, &target] {
        recreate(&mut connection, database).await?;
    }
    connection
        .query_drop(format!("USE {source}; {schema} {seed}"))
        .await?;
    connection
        .query_drop(format!("USE {target}; {schema}"))
        .await?;

    let config: Config = samplers.parse()?;
    let since = since
        .map(str::parse::<Since>)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let output = env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id()));
    let rows = tapas::command::run(
        Plan::try_new(config, since)?,
        &format!("{base}/{source}"),
        4,
        &Output::File(output.clone()),
        options,
    )
    .await?;
    let sql = fs::read_to_string(&output)?;
    fs::remove_file(&output)?;
    connection
        .query_drop(format!("USE {target}; {sql}"))
        .await?;
    Ok(Sample {
        connection,
        rows,
        source,
        target,
    })
}

impl Sample {
    /// Drops both databases. Tests call it last, so a failing one leaves them to look at.
    pub async fn finish(mut self) -> Result<()> {
        self.connection
            .query_drop(format!(
                "DROP DATABASE {}; DROP DATABASE {}",
                self.source, self.target
            ))
            .await?;
        self.connection.disconnect().await?;
        Ok(())
    }
}

/// A connection to a database of the MySQL test server, for the scenarios both databases share.
pub struct MySql(Conn);

impl Database for MySql {
    const SCHEME: &'static str = "mysql";
    const DIALECT: Dialect = Dialect::MySql;
    const QUOTE: char = '`';
    const UNSIGNED_INT: &'static str = "INT UNSIGNED";
    const BINARY: &'static str = "VARBINARY(64)";
    const UUID: &'static str = "CHAR(36)";
    const AUTO_ID: &'static str = "BIGINT AUTO_INCREMENT";
    const DATETIME: &'static str = "DATETIME";
    const DATETIME_WITH_ZONE: &'static str = "TIMESTAMP";
    const ANALYZE: &'static str = "ANALYZE TABLE";
    const VARCHAR: &'static str = "varchar";
    const PERMISSION_DENIED: &'static str = "SELECT command denied";
    const CURRENT_SCHEMA: &'static str = "DATABASE()";
    const BEGIN: &'static str = "START TRANSACTION";
    const DUPLICATE_KEY: &'static str = "ERROR 1062 (23000): Duplicate entry";
    const NO_TABLES_HINT: &'static str = "";
    const VALUES: &'static str = "VALUES";
    const ON_CONFLICT: &'static str = "ON DUPLICATE KEY";
    const ADMIN_DATABASE: &'static str = "mysql";
    // The driver reads no session variable from a URL.
    const LONG_RUN_SETTING: SessionSetting = SessionSetting {
        side: Side::Source,
        query: "SELECT @@SESSION.net_write_timeout",
        tapas: "3600",
        own_value: None,
        from_url: None,
    };
    const WRONG_PASSWORD: &'static str = "ERROR 1045 (28000)";
    // A `BIT` holds a number here, and none of these is one it can store.
    const REFUSED_BIT_VALUES: &'static [(&'static str, &'static str)] = &[
        (
            "inf",
            "holds a number kept as bits, but `inf` isn't a finite number",
        ),
        (
            "nan",
            "holds a number kept as bits, but `nan` isn't a finite number",
        ),
        (
            "infinity",
            "holds a number kept as bits, but `infinity` isn't a finite number",
        ),
        (
            "+inf",
            "holds a number kept as bits, but `+inf` isn't a finite number",
        ),
        (
            "bits",
            "holds a number kept as bits, but `bits` isn't a finite number",
        ),
    ];
    // The driver looks `[::1]` up as a name, brackets and all, and finds no such host.
    const IPV6_HOSTS: bool = false;

    fn url() -> Option<String> {
        url()
    }

    fn other_spellings(base: &str, name: &str) -> Vec<String> {
        // An option of the connection says nothing about where the database is.
        vec![format!("{base}/{name}?tcp_keepalive=30000")]
    }

    fn reordered_hosts(_first: &str, _second: &str, _name: &str) -> Option<(String, String)> {
        None
    }

    async fn connect(url: &str) -> Result<Self> {
        Ok(Self(connect(url).await?))
    }

    async fn create(base: &str, name: &str, sql: &str) -> Result<Self> {
        let mut connection = connect(base).await?;
        recreate(&mut connection, name).await?;
        // Deep enough for every `series` a seed counts through.
        connection
            .query_drop(format!(
                "USE {name}; SET SESSION cte_max_recursion_depth = 10000000; {sql}"
            ))
            .await?;
        Ok(Self(connection))
    }

    async fn drop_database(base: &str, name: &str) -> Result<()> {
        let mut connection = connect(base).await?;
        connection
            .query_drop(format!("DROP DATABASE {name}"))
            .await?;
        connection.disconnect().await?;
        Ok(())
    }

    async fn execute(&mut self, sql: &str) -> Result<()> {
        self.0.query_drop(sql).await?;
        Ok(())
    }

    async fn rows(&mut self, query: &str) -> Result<Rows> {
        let rows: Vec<Row> = self.0.query(query).await?;
        let mut texts = Vec::with_capacity(rows.len());
        for row in rows {
            let values: Vec<Option<String>> = row
                .unwrap()
                .into_iter()
                .map(|value| match value {
                    Value::NULL => None,
                    Value::Bytes(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                    other => Some(other.as_sql(true)),
                })
                .collect();
            texts.push(values);
        }
        Ok(texts)
    }

    async fn create_user_who_cannot_read(base: &str, name: &str, user: &str) -> Result<String> {
        let mut connection = connect(base).await?;
        connection
            .query_drop(format!(
                "DROP USER IF EXISTS '{user}'@'%'; CREATE USER '{user}'@'%' IDENTIFIED BY 'pw'; \
                 GRANT INSERT ON {name}.* TO '{user}'@'%'"
            ))
            .await?;
        connection.disconnect().await?;
        let (_, host) = base.split_once('@').context("the test URL has a user")?;
        Ok(format!("mysql://{user}:pw@{host}/{name}"))
    }

    async fn create_user_the_server_wont_name_itself_to(
        _base: &str,
        _name: &str,
        _user: &str,
    ) -> Result<Option<String>> {
        // Every user reads the server's variables.
        Ok(None)
    }

    async fn drop_user(base: &str, user: &str) -> Result<()> {
        let mut connection = connect(base).await?;
        connection
            .query_drop(format!("DROP USER '{user}'@'%'"))
            .await?;
        connection.disconnect().await?;
        Ok(())
    }

    fn estimates(rows: u64) -> RangeInclusive<u64> {
        // InnoDB counts the rows of a sample of pages, so its estimate strays by a few percent.
        rows * 9 / 10..=rows * 11 / 10
    }

    fn bytes(text: &str) -> String {
        format!("CAST({text} AS BINARY)")
    }

    fn bit_value(bits: &str) -> String {
        let number = u64::from_str_radix(bits, 2).expect("a string of up to 64 zeros and ones");
        number.to_string()
    }

    fn set_secret(secret: &str) -> String {
        format!("SET @tapas_secret = {secret}")
    }

    fn creates_if_missing(table: &str) -> String {
        format!("CREATE TABLE IF NOT EXISTS `{table}`")
    }

    fn truncate(tables: &[&str]) -> String {
        // MySQL empties one table per statement.
        let statements: Vec<String> = tables
            .iter()
            .map(|table| format!("TRUNCATE TABLE `{table}`;\n"))
            .collect();
        statements.concat()
    }

    fn series(count: u32) -> String {
        format!(
            "(WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {count}) \
             SELECT i FROM n) AS n"
        )
    }

    fn sleep(seconds: f64) -> String {
        // SLEEP returns 0 once it has waited.
        format!("SLEEP({seconds}) = 0")
    }

    fn gate(name: &str) -> Gate {
        // A lock's name is the whole server's, so it is the database's. A session keeps a lock
        // until it releases it, and GET_LOCK runs first, as RELEASE_LOCK's argument.
        Gate {
            close: format!("SELECT GET_LOCK('{name}', 0)"),
            wait: format!("RELEASE_LOCK(IF(GET_LOCK('{name}', 60) = 1, '{name}', NULL)) = 1"),
            waiting: Self::sessions(name, Some("%GET_LOCK%")),
            open: format!("SELECT RELEASE_LOCK('{name}')"),
        }
    }

    fn literal(number: i64) -> String {
        number.to_string()
    }

    fn conflict_clause(on_conflict: Conflict, columns: &[&str]) -> String {
        match on_conflict {
            Conflict::Fail => ";".to_string(),
            Conflict::Skip => format!("\nON DUPLICATE KEY UPDATE `{0}` = `{0}`;", columns[0]),
            Conflict::Update => {
                let sets: Vec<String> = columns
                    .iter()
                    .map(|column| format!("`{column}` = new.`{column}`"))
                    .collect();
                format!("\nAS new\nON DUPLICATE KEY UPDATE {};", sets.join(", "))
            }
        }
    }

    fn too_long(column: &str, _length: u32) -> String {
        format!("Data too long for column '{column}'")
    }

    fn check_violated(name: &str) -> String {
        format!("Check constraint '{name}' is violated")
    }

    fn unknown_target_column(_table: &str, column: &str) -> String {
        Self::unknown_column(column)
    }

    fn lock_waits(name: &str) -> String {
        format!(
            "SELECT COUNT(*) FROM performance_schema.data_lock_waits w \
             JOIN performance_schema.data_locks l ON l.ENGINE_LOCK_ID = w.REQUESTING_ENGINE_LOCK_ID \
             WHERE l.OBJECT_SCHEMA = '{name}'"
        )
    }

    fn unknown_column(column: &str) -> String {
        format!("Unknown column '{column}'")
    }

    fn sessions(name: &str, running: Option<&str>) -> String {
        format!("SELECT COUNT(*) {}", sessions(name, running))
    }

    async fn end_sessions(&mut self, name: &str, running: Option<&str>) -> Result<u64> {
        let ids: Vec<u64> = self
            .0
            .query(format!("SELECT id {}", sessions(name, running)))
            .await?;
        for id in &ids {
            self.0.query_drop(format!("KILL {id}")).await?;
        }
        Ok(ids.len() as u64)
    }
}

/// The `FROM` and `WHERE` of a query of the other sessions connected to the database `name`, only
/// those running a statement `LIKE` `running` when it is given.
fn sessions(name: &str, running: Option<&str>) -> String {
    // A session that runs nothing has no `info`.
    let running = running
        .map(|pattern| format!(" AND info LIKE '{pattern}'"))
        .unwrap_or_default();
    format!(
        "FROM information_schema.processlist WHERE db = '{name}' AND id <> CONNECTION_ID(){running}"
    )
}
