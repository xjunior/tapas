//! A table that keeps every row pulls in only the parents its rows point at.

use anyhow::Result;
use tapas::Options;

use super::support::{ids, sample, url};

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
async fn full_children_pull_in_only_the_parents_they_point_at() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let mut sample = sample(
        &base,
        "full_children",
        (SCHEMA, SEED),
        SAMPLERS,
        None,
        Options::default(),
    )
    .await?;
    let connection = &mut sample.connection;

    // Owner 4 owns nothing, so no full child points at them.
    assert_eq!(ids(connection, "owners").await?, [1, 2, 3]);

    sample.finish().await
}
