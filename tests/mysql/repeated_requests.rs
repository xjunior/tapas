//! Samplers that ask a table for the same values don't ask twice.

use anyhow::Result;
use tapas::Options;

use mysql_async::prelude::Queryable;

use super::support::{connect, ids, sample, scalar, url};

const SCHEMA: &str = r#"
CREATE TABLE owners (id BIGINT PRIMARY KEY);
CREATE TABLE cars (id BIGINT PRIMARY KEY, owner_id BIGINT NOT NULL);
CREATE TABLE bikes (id BIGINT PRIMARY KEY, owner_id BIGINT NOT NULL);
"#;

const SEED: &str = r#"
INSERT INTO owners VALUES (1), (2), (3), (4);
INSERT INTO cars VALUES (1, 1), (2, 2), (3, 3);
INSERT INTO bikes VALUES (1, 1), (2, 2), (3, 3);
"#;

const SAMPLERS: &str = r#"
samplers:
  - table: cars
    limit: all
    deps:
      owner_id: owners.id
  - table: bikes
    limit: all
    deps:
      owner_id: owners.id
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_parent_is_asked_once_for_values_two_children_share() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    // The digest counts add up across runs, so start them over.
    let mut counting = connect(&base).await?;
    counting
        .query_drop("TRUNCATE performance_schema.events_statements_summary_by_digest")
        .await?;
    counting.disconnect().await?;
    let mut sample = sample(
        &base,
        "repeats",
        (SCHEMA, SEED),
        SAMPLERS,
        None,
        Options::default(),
    )
    .await?;
    let connection = &mut sample.connection;

    assert_eq!(ids(connection, "owners").await?, [1, 2, 3]);
    let selects = scalar(
        connection,
        &format!(
            "SELECT COALESCE(SUM(COUNT_STAR), 0) FROM performance_schema.events_statements_summary_by_digest \
             WHERE SCHEMA_NAME = '{}' AND DIGEST_TEXT LIKE 'SELECT%FROM `owners`%'",
            sample.source
        ),
    )
    .await?;
    assert_eq!(
        selects, 1,
        "owners 1-3 were asked for once, not once per child"
    );

    sample.finish().await
}
