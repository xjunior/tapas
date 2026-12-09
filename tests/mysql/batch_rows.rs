//! A table's own `batch_rows` sets how many rows go into one INSERT, whatever `--batch-rows` says.

use std::{env, fs, process};

use anyhow::Result;
use mysql_async::prelude::Queryable;
use tapas::{Config, Options, Output, Plan};

use super::support::{connect, url};

const SCHEMA: &str = "
CREATE TABLE wide (id BIGINT PRIMARY KEY, body TEXT);
CREATE TABLE narrow (id BIGINT PRIMARY KEY, body TEXT);
";

const SEED: &str = "
INSERT INTO wide VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd'), (5, 'e'), (6, 'f'), (7, 'g');
INSERT INTO narrow VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd'), (5, 'e'), (6, 'f'), (7, 'g');
";

const SAMPLERS: &str = "
samplers:
  - table: wide
    limit: all
    batch_rows: 2
  - table: narrow
    limit: all
";

#[tokio::test(flavor = "multi_thread")]
async fn a_table_batches_by_its_own_size_and_the_rest_by_the_option() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "batch_rows";
    let mut connection = connect(&base).await?;
    connection
        .query_drop(format!(
            "DROP DATABASE IF EXISTS tapas_{name}_source; CREATE DATABASE tapas_{name}_source; \
             USE tapas_{name}_source; {SCHEMA} {SEED}"
        ))
        .await?;
    let file = env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id()));

    let rows = tapas::command::run(
        Plan::try_new(SAMPLERS.parse::<Config>()?, None)?,
        &format!("{base}/tapas_{name}_source"),
        2,
        &Output::File(file.clone()),
        Options {
            batch_rows: 5,
            ..Options::default()
        },
    )
    .await?;
    assert_eq!((rows["wide"], rows["narrow"]), (7, 7));

    let sql = fs::read_to_string(&file)?;
    fs::remove_file(&file)?;
    let inserts = |table: &str| sql.matches(&format!("INSERT INTO `{table}` ")).count();
    assert_eq!(inserts("wide"), 4, "seven rows, two at a time: {sql}");
    assert_eq!(inserts("narrow"), 2, "seven rows, five at a time: {sql}");

    connection
        .query_drop(format!("DROP DATABASE tapas_{name}_source"))
        .await?;
    Ok(())
}
