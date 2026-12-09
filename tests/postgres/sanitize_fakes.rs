//! The SQL expressions that make fakes in place: what Postgres computes from them.

use anyhow::Result;
use tapas::db::Dialect;
use tapas::sanitize::fake::Fake;
use tapas::sql::fake_expression;

use super::support::{connect, rows, url};

/// Returns whether `digits` pass the Luhn check.
fn luhn(digits: &str) -> bool {
    let total: u32 = digits
        .chars()
        .rev()
        .enumerate()
        .map(|(index, character)| {
            let digit = character.to_digit(10).expect("only digits");
            if index % 2 == 1 {
                let doubled = digit * 2;
                if doubled > 9 { doubled - 9 } else { doubled }
            } else {
                digit
            }
        })
        .sum();
    total.is_multiple_of(10)
}

#[tokio::test]
async fn every_fake_is_the_same_for_the_same_value_in_any_case() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let client = connect(&format!("{base}/postgres")).await?;
    client
        .batch_execute("SET tapas.secret = 'one secret'")
        .await?;
    for fake in Fake::ALL {
        let expression = fake_expression(Dialect::Postgres, fake, "v");
        let query = format!(
            "SELECT {expression} FROM (SELECT 'Ana@Corp.com' AS v UNION ALL SELECT 'ana@corp.com') AS t"
        );
        let found = rows(&client, &query).await?;
        assert_eq!(found[0], found[1], "{fake} ignores case");
        assert!(
            found[0][0].as_deref().is_some_and(|text| !text.is_empty()),
            "{fake}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn fakes_have_the_shape_the_docs_promise() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let client = connect(&format!("{base}/postgres")).await?;
    client.batch_execute("SET tapas.secret = 'shape'").await?;
    for input in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        let value = async |fake: Fake| -> Result<String> {
            let expression = fake_expression(Dialect::Postgres, fake, "v");
            let query = format!("SELECT {expression} FROM (SELECT '{input}'::text AS v) AS t");
            let found = rows(&client, &query).await?;
            Ok(found[0][0].clone().unwrap_or_default())
        };
        let card = value(Fake::CreditCard).await?;
        assert!(
            card.starts_with("400000") && card.len() == 16 && luhn(&card),
            "{card}"
        );
        let email = value(Fake::Email).await?;
        assert!(email.contains("@example."), "{email}");
        let ssn = value(Fake::Ssn).await?;
        assert!(ssn.len() == 9 && ssn.starts_with('9'), "{ssn}");
        let birth = value(Fake::DateOfBirth).await?;
        assert!(
            birth.len() == 10 && birth.as_str() >= "1945" && birth.as_str() < "2006",
            "{birth}"
        );
        let lorem = value(Fake::Lorem).await?;
        assert!(
            lorem.ends_with('.') && lorem.split(' ').count() == 8,
            "{lorem}"
        );
    }
    Ok(())
}
