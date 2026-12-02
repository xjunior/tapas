//! A table with several samplers writes each row once, whether it has a primary key or not.

use anyhow::Result;
use tapas::Options;

use super::support::{sample, scalar, url};

const SCHEMA: &str = r#"
CREATE TABLE users (id BIGINT PRIMARY KEY, admin TINYINT NOT NULL);
CREATE TABLE memberships (
  tenant_id BIGINT NOT NULL,
  user_id BIGINT NOT NULL,
  PRIMARY KEY (tenant_id, user_id)
);
CREATE TABLE logs (kind VARCHAR(10) NOT NULL, note VARCHAR(10) NOT NULL);
"#;

const SEED: &str = r#"
INSERT INTO users VALUES (1, 1), (2, 0), (3, 1);
INSERT INTO memberships VALUES (1, 1), (1, 2), (2, 1);
INSERT INTO logs VALUES ('a', 'x'), ('a', 'y'), ('b', 'x');
"#;

// Every table is picked twice, by overlapping samplers.
const SAMPLERS: &str = r#"
samplers:
  - table: users
    limit: all
  - table: users
    where: admin = 1
    limit: all
  - table: memberships
    limit: all
  - table: memberships
    where: tenant_id = 1
    limit: all
  - table: logs
    limit: all
  - table: logs
    where: kind = 'a'
    limit: all
"#;

#[tokio::test(flavor = "multi_thread")]
async fn rows_picked_by_two_samplers_are_written_once() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let mut sample = sample(
        &base,
        "dedupe",
        (SCHEMA, SEED),
        SAMPLERS,
        None,
        Options::default(),
    )
    .await?;

    assert_eq!(sample.rows["users"], 3, "a single-column key");
    assert_eq!(sample.rows["memberships"], 3, "a composite key");
    assert_eq!(
        sample.rows["logs"], 3,
        "no key, so whole rows tell them apart"
    );
    let target = sample.target.clone();
    for (table, rows) in [("users", 3), ("memberships", 3), ("logs", 3)] {
        let found = scalar(
            &mut sample.connection,
            &format!("SELECT COUNT(*) FROM {target}.{table}"),
        )
        .await?;
        assert_eq!(found, rows, "{table} in the target");
    }

    sample.finish().await
}
