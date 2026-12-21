//! What the Postgres tests share: the server's URL, the seeded database most of them sample, and
//! checks of what a sample holds.

use std::collections::BTreeMap;
use std::env;
use std::ops::RangeInclusive;

use anyhow::{Context, Result};
use tapas::db::{Dialect, Side};
use tapas::output::Conflict;
use tokio_postgres::{Client, NoTls, SimpleQueryMessage};

use super::scenarios::{Database, Gate, Rows, SessionSetting};

const SCHEMA: &str = r#"
CREATE TYPE mood AS ENUM ('happy', 'sad');
CREATE TABLE countries (id integer PRIMARY KEY, code char(2) NOT NULL);
CREATE TABLE users (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  country_id integer REFERENCES countries (id),
  manager_id bigint REFERENCES users (id),
  "displayName" varchar(60),
  admin boolean NOT NULL,
  token bytea,
  settings jsonb,
  tags text[],
  balance numeric(10, 2),
  ratio double precision,
  mood mood,
  external_id uuid,
  created_at timestamptz
);
CREATE TABLE orders (
  id serial PRIMARY KEY,
  user_id bigint NOT NULL REFERENCES users (id),
  total numeric,
  placed_at timestamp NOT NULL
);
"#;

// Users above 100 report to the user 100 below them. Orders are placed `user_id % 30` days ago.
const SEED: &str = r#"
INSERT INTO countries SELECT i, 'C' || i FROM generate_series(1, 5) i;
INSERT INTO users (id, country_id, manager_id, "displayName", admin, token, settings, tags,
                   balance, ratio, mood, external_id, created_at)
  OVERRIDING SYSTEM VALUE
  SELECT i, NULLIF(i % 6, 0), CASE WHEN i > 100 THEN i - 100 END,
         E'it''s \\ user ' || i || E'\n\t''', i % 50 = 0, decode(md5(i::text), 'hex'),
         jsonb_build_object('i', i, 'q', 'a"b'), ARRAY['x', 'y z', NULL, E'q\'"'],
         i * 1.25, CASE i % 3 WHEN 0 THEN 'NaN'::float8 WHEN 1 THEN 1.0 / 3 ELSE -1e300 END,
         CASE WHEN i % 2 = 0 THEN 'happy'::mood ELSE 'sad'::mood END, md5(i::text)::uuid,
         timestamptz '2024-01-01 00:00:00.123456+00' + i * interval '1 minute'
  FROM generate_series(1, 300) i;
INSERT INTO orders (user_id, total, placed_at)
  SELECT u, k * 9.5, now() - (u % 30) * interval '1 day'
  FROM generate_series(1, 300) u, generate_series(1, 3) k;
"#;

// Users 291-300 bring their managers 191-200, who bring 91-100.
pub const SAMPLERS: &str = r#"
samplers:
  - table: countries
    limit: all

  - table: users
    limit: all
    where: id > 290
    deps:
      manager_id: users.id

  - table: orders
    limit: { since: placed_at }
    of:
      user_id: users.id
"#;

const URL: &str = "TAPAS_TEST_POSTGRES_URL";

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

pub async fn connect(url: &str) -> Result<Client> {
    let (client, connection) = tokio_postgres::connect(url, NoTls)
        .await
        .with_context(|| format!("connecting to {url}"))?;
    tokio::spawn(connection);
    Ok(client)
}

/// Returns the rows `query` returns, as text.
pub async fn rows(client: &Client, query: &str) -> Result<Vec<Vec<Option<String>>>> {
    let mut rows = Vec::new();
    for message in client.simple_query(query).await? {
        if let SimpleQueryMessage::Row(row) = message {
            let values: Vec<Option<String>> = (0..row.len())
                .map(|index| row.get(index).map(String::from))
                .collect();
            rows.push(values);
        }
    }
    Ok(rows)
}

pub async fn scalar(client: &Client, query: &str) -> Result<String> {
    rows(client, query)
        .await?
        .first()
        .and_then(|row| row.first().cloned().flatten())
        .with_context(|| format!("`{query}` returned no value"))
}

/// Drops and creates `databases`, each with the schema, and seeds the first one.
pub async fn create_databases(base: &str, databases: [&str; 2]) -> Result<Client> {
    let admin = connect(&format!("{base}/postgres")).await?;
    for database in databases {
        // One statement per call: Postgres won't drop or create a database inside the implicit
        // transaction of several.
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"))
            .await?;
        admin
            .batch_execute(&format!("CREATE DATABASE {database}"))
            .await?;
        let client = connect(&format!("{base}/{database}")).await?;
        client.batch_execute(SCHEMA).await?;
        if database == databases[0] {
            client.batch_execute(SEED).await?;
        }
    }
    Ok(admin)
}

pub async fn drop_databases(admin: &Client, databases: [&str; 2]) -> Result<()> {
    for database in databases {
        admin
            .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
            .await?;
    }
    Ok(())
}

/// Checks that every row of `table` in `target` is the row with the same id in `source`, every
/// value the same.
pub async fn assert_copied(source: &Client, target: &Client, table: &str) -> Result<()> {
    let query = format!("SELECT id::text, t::text FROM {table} t");
    let originals: BTreeMap<Option<String>, Option<String>> = rows(source, &query)
        .await?
        .into_iter()
        .map(|row| (row[0].clone(), row[1].clone()))
        .collect();
    for row in rows(target, &query).await? {
        assert_eq!(
            Some(&row[1]),
            originals.get(&row[0]),
            "{table} row {:?} changed on the way",
            row[0]
        );
    }
    Ok(())
}

/// Checks that no row of the sample points at a row the sample lacks.
pub async fn assert_references_hold(target: &Client) -> Result<()> {
    for (child, column, parent) in [
        ("users", "country_id", "countries"),
        ("users", "manager_id", "users"),
        ("orders", "user_id", "users"),
    ] {
        let dangling = scalar(
            target,
            &format!(
                "SELECT count(*) FROM {child} c WHERE {column} IS NOT NULL \
                 AND NOT EXISTS (SELECT 1 FROM {parent} p WHERE p.id = c.{column})"
            ),
        )
        .await?;
        assert_eq!(dangling, "0", "{child}.{column} points at missing {parent}");
    }
    Ok(())
}

/// A connection to a database of the Postgres test server, for the scenarios both databases share.
pub struct Postgres(Client);

impl Database for Postgres {
    const SCHEME: &'static str = "postgres";
    const DIALECT: Dialect = Dialect::Postgres;
    const QUOTE: char = '"';
    const UNSIGNED_INT: &'static str = "integer";
    const BINARY: &'static str = "bytea";
    const UUID: &'static str = "uuid";
    const AUTO_ID: &'static str = "bigserial";
    const DATETIME: &'static str = "timestamp";
    const DATETIME_WITH_ZONE: &'static str = "timestamptz";
    const ANALYZE: &'static str = "ANALYZE";
    const VARCHAR: &'static str = "character varying";
    const PERMISSION_DENIED: &'static str = "permission denied";
    const CURRENT_SCHEMA: &'static str = "current_schema()";
    const BEGIN: &'static str = "BEGIN";
    const DUPLICATE_KEY: &'static str = "ERROR: duplicate key";
    const NO_TABLES_HINT: &'static str = "\n\nhint: tapas reads the tables of current_schema(); for \
                                          another schema, add ?options=-c%20search_path%3Dapp to \
                                          the URL";
    // tapas writes every id as the source has it, identity columns included.
    const VALUES: &'static str = "OVERRIDING SYSTEM VALUE VALUES";
    const ON_CONFLICT: &'static str = "ON CONFLICT";
    const ADMIN_DATABASE: &'static str = "postgres";
    const LONG_RUN_SETTING: SessionSetting = SessionSetting {
        side: Side::Target,
        query: "SHOW idle_in_transaction_session_timeout",
        tapas: "0",
        own_value: Some(|name| {
            format!("ALTER DATABASE {name} SET idle_in_transaction_session_timeout = '1min'")
        }),
        from_url: Some((
            "options=-c%20idle_in_transaction_session_timeout%3D5min",
            "5min",
        )),
    };
    const WRONG_PASSWORD: &'static str = "password authentication failed";
    // A `BIT` holds a string of bits here.
    const REFUSED_BIT_VALUES: &'static [(&'static str, &'static str)] = &[
        ("12", "holds bits, but `12` isn't made of 0s and 1s"),
        ("inf", "holds bits, but `inf` isn't made of 0s and 1s"),
    ];
    const IPV6_HOSTS: bool = true;

    fn url() -> Option<String> {
        url()
    }

    fn other_spellings(base: &str, name: &str) -> Vec<String> {
        let (scheme, rest) = base.split_once("://").expect("the URL has a scheme");
        let other_scheme = match scheme {
            "postgres" => "postgresql",
            _ => "postgres",
        };
        let server = base.rsplit('@').next().expect("the URL has a host");
        vec![
            format!("{other_scheme}://{rest}/{name}"),
            // An option of the connection says nothing about where the database is.
            format!("{base}/{name}?connect_timeout=5"),
            format!("{base}?dbname={name}"),
            // Without a database, Postgres connects to the one named after the user.
            format!("{scheme}://{name}@{server}"),
        ]
    }

    fn reordered_hosts(first: &str, second: &str, name: &str) -> Option<(String, String)> {
        let (credentials, first) = first.rsplit_once('@').expect("the URL names a user");
        Some((
            format!("{credentials}@{first},{second}/{name}"),
            format!("{credentials}@{second},{first}/{name}"),
        ))
    }

    async fn connect(url: &str) -> Result<Self> {
        Ok(Self(connect(url).await?))
    }

    async fn create(base: &str, name: &str, sql: &str) -> Result<Self> {
        let admin = connect(&format!("{base}/postgres")).await?;
        // One statement per call: Postgres won't drop or create a database inside the implicit
        // transaction of several.
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
            .await?;
        admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await?;
        let client = connect(&format!("{base}/{name}")).await?;
        client.batch_execute(sql).await?;
        Ok(Self(client))
    }

    async fn drop_database(base: &str, name: &str) -> Result<()> {
        connect(&format!("{base}/postgres"))
            .await?
            .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .await?;
        Ok(())
    }

    async fn execute(&mut self, sql: &str) -> Result<()> {
        self.0.batch_execute(sql).await?;
        Ok(())
    }

    async fn rows(&mut self, query: &str) -> Result<Rows> {
        rows(&self.0, query).await
    }

    async fn create_user_who_cannot_read(base: &str, name: &str, user: &str) -> Result<String> {
        // A role sees the catalogs of every database, and reads no table it wasn't granted.
        connect(&format!("{base}/postgres"))
            .await?
            .batch_execute(&format!(
                "DROP ROLE IF EXISTS {user}; CREATE ROLE {user} LOGIN PASSWORD 'pw'"
            ))
            .await?;
        let (_, host) = base.split_once('@').context("the test URL has a user")?;
        Ok(format!("postgres://{user}:pw@{host}/{name}"))
    }

    async fn create_user_the_server_wont_name_itself_to(
        base: &str,
        name: &str,
        user: &str,
    ) -> Result<Option<String>> {
        let url = Self::create_user_who_cannot_read(base, name, user).await?;
        // A function belongs to its database, so this ends with it.
        connect(&format!("{base}/{name}"))
            .await?
            .batch_execute(&format!(
                "GRANT SELECT ON ALL TABLES IN SCHEMA public TO {user}; \
                 REVOKE EXECUTE ON FUNCTION pg_postmaster_start_time() FROM PUBLIC"
            ))
            .await?;
        Ok(Some(url))
    }

    async fn drop_user(base: &str, user: &str) -> Result<()> {
        connect(&format!("{base}/postgres"))
            .await?
            .batch_execute(&format!("DROP ROLE {user}"))
            .await?;
        Ok(())
    }

    fn estimates(rows: u64) -> RangeInclusive<u64> {
        // ANALYZE reads every row of a table this small.
        rows..=rows
    }

    fn bytes(text: &str) -> String {
        format!("convert_to({text}, 'UTF8')")
    }

    fn bit_value(bits: &str) -> String {
        // Quoted, so YAML doesn't read the bits as a number.
        format!("\"{bits}\"")
    }

    fn set_secret(secret: &str) -> String {
        format!("SELECT set_config('tapas.secret', {secret}, false)")
    }

    fn creates_if_missing(table: &str) -> String {
        format!("IF NOT EXISTS (SELECT FROM pg_class WHERE relname = '{table}'")
    }

    fn truncate(tables: &[&str]) -> String {
        // Postgres empties every table in one statement, so their foreign keys hold throughout.
        let quoted: Vec<String> = tables.iter().map(|table| format!("\"{table}\"")).collect();
        format!("TRUNCATE TABLE {};\n", quoted.join(", "))
    }

    fn series(count: u32) -> String {
        format!("generate_series(1, {count}) AS n (i)")
    }

    fn sleep(seconds: f64) -> String {
        // pg_sleep returns void, which is not NULL.
        format!("pg_sleep({seconds}) IS NOT NULL")
    }

    fn gate(name: &str) -> Gate {
        // An advisory lock belongs to the database its session is in. A shared one waits for
        // the exclusive one, ends with its statement, and returns void, which is not NULL.
        Gate {
            close: "SELECT pg_advisory_lock(1)".to_string(),
            wait: "pg_advisory_xact_lock_shared(1) IS NOT NULL".to_string(),
            waiting: Self::sessions(name, Some("%pg_advisory_xact_lock_shared%")),
            open: "SELECT pg_advisory_unlock(1)".to_string(),
        }
    }

    fn literal(number: i64) -> String {
        // tapas sends every value as text, which Postgres casts to the column's type.
        format!("'{number}'")
    }

    fn conflict_clause(on_conflict: Conflict, columns: &[&str]) -> String {
        match on_conflict {
            Conflict::Fail => ";".to_string(),
            Conflict::Skip => "\nON CONFLICT DO NOTHING;".to_string(),
            Conflict::Update => {
                // The key stays as it is; every other column takes the sampled value.
                let sets: Vec<String> = columns[1..]
                    .iter()
                    .map(|column| format!("\"{column}\" = EXCLUDED.\"{column}\""))
                    .collect();
                format!(
                    "\nON CONFLICT (\"{}\") DO UPDATE SET {};",
                    columns[0],
                    sets.join(", ")
                )
            }
        }
    }

    fn too_long(_column: &str, length: u32) -> String {
        format!("value too long for type character varying({length})")
    }

    fn check_violated(name: &str) -> String {
        format!("violates check constraint \"{name}\"")
    }

    fn unknown_target_column(table: &str, column: &str) -> String {
        format!("column \"{column}\" of relation \"{table}\" does not exist")
    }

    fn lock_waits(name: &str) -> String {
        format!(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = '{name}' \
             AND wait_event_type = 'Lock'"
        )
    }

    fn unknown_column(column: &str) -> String {
        format!("column \"{column}\" does not exist")
    }

    fn sessions(name: &str, running: Option<&str>) -> String {
        format!("SELECT count(*) {}", sessions(name, running))
    }

    async fn end_sessions(&mut self, name: &str, running: Option<&str>) -> Result<u64> {
        let ended = self
            .scalar(&format!(
                "SELECT count(pg_terminate_backend(pid)) {}",
                sessions(name, running)
            ))
            .await?;
        Ok(ended.parse()?)
    }
}

/// The `FROM` and `WHERE` of a query of the other sessions connected to the database `name`, only
/// those running a statement `LIKE` `running` when it is given.
fn sessions(name: &str, running: Option<&str>) -> String {
    // `query` keeps an idle session's last statement, so `state` says whether it still runs.
    let running = running
        .map(|pattern| format!(" AND state = 'active' AND query LIKE '{pattern}'"))
        .unwrap_or_default();
    // An autovacuum worker is in a database for a moment too, and is nobody's session.
    format!(
        "FROM pg_stat_activity WHERE datname = '{name}' AND backend_type = 'client backend' \
         AND pid <> pg_backend_pid(){running}"
    )
}
