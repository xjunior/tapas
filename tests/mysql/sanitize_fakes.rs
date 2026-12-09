//! The SQL expressions that make fakes in place: what MySQL computes from them.

use anyhow::Result;
use mysql_async::prelude::Queryable;
use tapas::db::Dialect;
use tapas::sanitize::fake::Fake;
use tapas::sql::fake_expression;

use super::support::{connect, url};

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
    let mut connection = connect(&base).await?;
    connection
        .query_drop("SET @tapas_secret = 'one secret'")
        .await?;
    for fake in Fake::ALL {
        let expression = fake_expression(Dialect::MySql, fake, "v");
        let query = format!(
            "SELECT {expression}, {expression}, {expression} \
             FROM (SELECT 'Ana@Corp.com' AS v UNION ALL SELECT 'ana@corp.com') AS t"
        );
        let rows: Vec<(String, String, String)> = connection.query(query).await?;
        assert_eq!(rows[0], rows[1], "{fake} ignores case");
        assert!(!rows[0].0.is_empty(), "{fake} makes something");
    }
    Ok(())
}

#[tokio::test]
async fn fakes_depend_on_the_secret_and_the_value() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let mut connection = connect(&base).await?;
    let expression = fake_expression(Dialect::MySql, Fake::Email, "v");
    let query = format!("SELECT {expression} FROM (SELECT 'a' AS v UNION ALL SELECT 'b') AS t");
    connection.query_drop("SET @tapas_secret = 'one'").await?;
    let first: Vec<String> = connection.query(&query).await?;
    connection.query_drop("SET @tapas_secret = 'two'").await?;
    let second: Vec<String> = connection.query(&query).await?;
    assert_ne!(first[0], first[1], "different values");
    assert_ne!(first[0], second[0], "different secrets");
    Ok(())
}

#[tokio::test]
async fn fakes_have_the_shape_the_docs_promise() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let mut connection = connect(&base).await?;
    connection.query_drop("SET @tapas_secret = 'shape'").await?;
    let mut value = async |fake: Fake, input: &str| -> Result<String> {
        let expression = fake_expression(Dialect::MySql, fake, "v");
        let query = format!("SELECT {expression} FROM (SELECT '{input}' AS v) AS t");
        let rows: Vec<String> = connection.query(query).await?;
        Ok(rows.into_iter().next().unwrap_or_default())
    };
    for input in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        let card = value(Fake::CreditCard, input).await?;
        assert!(
            card.starts_with("400000") && card.len() == 16 && luhn(&card),
            "{card}"
        );
        let email = value(Fake::Email, input).await?;
        assert!(email.contains("@example."), "{email}");
        let phone = value(Fake::Phone, input).await?;
        assert!(
            phone.len() == 12 && phone[3..].starts_with("-555-01"),
            "{phone}"
        );
        let ssn = value(Fake::Ssn, input).await?;
        assert!(ssn.len() == 9 && ssn.starts_with('9'), "{ssn}");
        let zip = value(Fake::Zip, input).await?;
        assert!(
            zip.len() == 5 && zip.chars().all(|c| c.is_ascii_digit()),
            "{zip}"
        );
        let birth = value(Fake::DateOfBirth, input).await?;
        assert!(
            birth.len() == 10 && birth.as_str() >= "1945" && birth.as_str() < "2006",
            "{birth}"
        );
        let ip = value(Fake::Ip, input).await?;
        assert!(
            ip.starts_with("192.0.2.")
                || ip.starts_with("198.51.100.")
                || ip.starts_with("203.0.113."),
            "{ip}"
        );
        let lorem = value(Fake::Lorem, input).await?;
        assert!(
            lorem.ends_with('.') && lorem.split(' ').count() == 8,
            "{lorem}"
        );
    }
    Ok(())
}
