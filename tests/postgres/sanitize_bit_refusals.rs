//! The rules a `BIT` column can't hold on Postgres, from the scenario in
//! `tests/scenarios/sanitize_bit_refusals.rs`.

use anyhow::Result;

use super::scenarios::sanitize_bit_refusals;
use super::support::Postgres;

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_rule_a_bit_column_cannot_hold_before_it_writes_anything() -> Result<()> {
    sanitize_bit_refusals::refuses_a_rule_a_bit_column_cannot_hold_before_it_writes_anything::<
        Postgres,
    >()
    .await
}
