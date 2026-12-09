//! The SQL expressions that make fakes in place: what the database computes from them.

use anyhow::Result;
use tapas::sanitize::fake::Fake;
use tapas::sql::fake_expression;

use super::Database;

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

/// Creates the database `name` with a table `inputs` that holds `values` in a column `v`, in
/// order, and sets the secret to `secret`.
async fn inputs<D: Database>(base: &str, name: &str, values: &[&str], secret: &str) -> Result<D> {
    let rows: Vec<String> = values
        .iter()
        .enumerate()
        .map(|(id, value)| format!("({id}, '{value}')"))
        .collect();
    let mut db = D::create(
        base,
        name,
        &format!(
            "CREATE TABLE inputs (id INT PRIMARY KEY, v VARCHAR(40)); INSERT INTO inputs VALUES {};",
            rows.join(", ")
        ),
    )
    .await?;
    db.execute(&D::set_secret(&format!("'{secret}'"))).await?;
    Ok(db)
}

pub async fn every_fake_is_the_same_for_the_same_value_in_any_case<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let name = "tapas_fakes_case";
    let mut db = inputs::<D>(&base, name, &["Ana@Corp.com", "ana@corp.com"], "one secret").await?;
    for fake in Fake::ALL {
        let expression = fake_expression(D::DIALECT, fake, "v");
        let query =
            format!("SELECT {expression}, {expression}, {expression} FROM inputs ORDER BY id");
        let rows = db.rows(&query).await?;
        assert_eq!(rows[0], rows[1], "{fake} ignores case");
        assert!(
            rows[0][0].as_deref().is_some_and(|text| !text.is_empty()),
            "{fake} makes something"
        );
    }
    D::drop_database(&base, name).await
}

pub async fn fakes_depend_on_the_secret_and_the_value<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let name = "tapas_fakes_secret";
    let mut db = inputs::<D>(&base, name, &["a", "b"], "one").await?;
    let expression = fake_expression(D::DIALECT, Fake::Email, "v");
    let query = format!("SELECT {expression} FROM inputs ORDER BY id");
    let first = db.rows(&query).await?;
    db.execute(&D::set_secret("'two'")).await?;
    let second = db.rows(&query).await?;
    assert_ne!(first[0], first[1], "different values");
    assert_ne!(first[0], second[0], "different secrets");
    D::drop_database(&base, name).await
}

/// The fake `fake` makes of `input`, one of the values of `inputs`, or nothing for NULL.
async fn value<D: Database>(db: &mut D, fake: Fake, input: &str) -> Result<String> {
    let expression = fake_expression(D::DIALECT, fake, "v");
    let query = format!("SELECT {expression} FROM inputs WHERE v = '{input}'");
    let rows = db.rows(&query).await?;
    let value = rows
        .into_iter()
        .next()
        .and_then(|row| row.into_iter().next().flatten());
    Ok(value.unwrap_or_default())
}

pub async fn fakes_have_the_shape_the_docs_promise<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let name = "tapas_fakes_shape";
    let letters = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let mut db = inputs::<D>(&base, name, &letters, "shape").await?;
    for input in letters {
        let card = value(&mut db, Fake::CreditCard, input).await?;
        assert!(
            card.starts_with("400000") && card.len() == 16 && luhn(&card),
            "{card}"
        );
        let email = value(&mut db, Fake::Email, input).await?;
        assert!(email.contains("@example."), "{email}");
        let phone = value(&mut db, Fake::Phone, input).await?;
        assert!(
            phone.len() == 12 && phone[3..].starts_with("-555-01"),
            "{phone}"
        );
        let ssn = value(&mut db, Fake::Ssn, input).await?;
        assert!(ssn.len() == 9 && ssn.starts_with('9'), "{ssn}");
        let zip = value(&mut db, Fake::Zip, input).await?;
        assert!(
            zip.len() == 5 && zip.chars().all(|c| c.is_ascii_digit()),
            "{zip}"
        );
        let birth = value(&mut db, Fake::DateOfBirth, input).await?;
        assert!(
            birth.len() == 10 && birth.as_str() >= "1945" && birth.as_str() < "2006",
            "{birth}"
        );
        let ip = value(&mut db, Fake::Ip, input).await?;
        assert!(
            ip.starts_with("192.0.2.")
                || ip.starts_with("198.51.100.")
                || ip.starts_with("203.0.113."),
            "{ip}"
        );
        let lorem = value(&mut db, Fake::Lorem, input).await?;
        assert!(
            lorem.ends_with('.') && lorem.split(' ').count() == 8,
            "{lorem}"
        );
    }
    D::drop_database(&base, name).await
}
