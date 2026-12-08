//! Writes a fake as a SQL expression, so the database can make it from a value in place.
//!
//! The expression hashes the session's secret, the fake's name and the lowercased value, then
//! picks from the same lists [`crate::fake`] uses. The same value and secret give the same fake
//! in every row, column and table, with no `RAND()`.

use crate::fake::{
    CITIES, COMPANY_SUFFIXES, FIRST_NAMES, Fake, LAST_NAMES, LOREM, STATES, STREET_SUFFIXES,
    STREETS,
};

use super::Dialect;

/// Returns the expression that makes `fake` from `value`, a quoted column name or any other
/// expression. NULL makes NULL.
#[must_use]
pub fn fake_expression(dialect: Dialect, fake: Fake, value: &str) -> String {
    let maker = Maker {
        dialect,
        hash: hash(dialect, fake, value),
    };
    match fake {
        Fake::FirstName => maker.pick(0, FIRST_NAMES),
        Fake::LastName => maker.pick(0, LAST_NAMES),
        Fake::Name => maker.concat(&[
            maker.pick(0, FIRST_NAMES),
            quote(" "),
            maker.pick(1, LAST_NAMES),
        ]),
        Fake::Email => maker.concat(&[
            maker.pick_lowercase(0, FIRST_NAMES),
            quote("."),
            maker.pick_lowercase(1, LAST_NAMES),
            quote("."),
            maker.unique(),
            quote("@example."),
            maker.pick(2, &["com", "net", "org"]),
        ]),
        Fake::Username => maker.concat(&[
            maker.pick_lowercase(0, FIRST_NAMES),
            quote("_"),
            maker.unique(),
        ]),
        Fake::Phone => maker.concat(&[
            maker.text(&maker.range(0, 201, 989)),
            quote("-555-01"),
            maker.padded(&maker.range(1, 0, 99), 2),
        ]),
        Fake::Ssn => maker.concat(&[
            maker.text(&maker.range(0, 900, 999)),
            maker.padded(&maker.range(1, 1, 99), 2),
            maker.padded(&maker.range(2, 1, 9999), 4),
        ]),
        Fake::CreditCard => maker.credit_card(),
        Fake::StreetAddress => maker.concat(&[
            maker.text(&maker.range(0, 1, 9999)),
            quote(" "),
            maker.pick(1, STREETS),
            quote(" "),
            maker.pick(2, STREET_SUFFIXES),
        ]),
        Fake::SecondaryAddress => maker.concat(&[
            maker.pick(0, &["Apt.", "Suite", "Unit"]),
            quote(" "),
            maker.text(&maker.range(1, 1, 999)),
        ]),
        Fake::City => maker.pick(0, CITIES),
        Fake::State => maker.pick(0, STATES),
        Fake::Zip => maker.padded(&maker.range(0, 501, 99_950), 5),
        Fake::Company => maker.concat(&[
            maker.pick(0, LAST_NAMES),
            quote(" "),
            maker.pick(1, COMPANY_SUFFIXES),
        ]),
        Fake::DateOfBirth => maker.concat(&[
            maker.text(&maker.range(0, 1945, 2005)),
            quote("-"),
            maker.padded(&maker.range(1, 1, 12), 2),
            quote("-"),
            maker.padded(&maker.range(2, 1, 28), 2),
        ]),
        Fake::Ip => maker.concat(&[
            maker.pick(0, &["192.0.2", "198.51.100", "203.0.113"]),
            quote("."),
            maker.text(&maker.range(1, 1, 254)),
        ]),
        Fake::Lorem => maker.lorem(),
    }
}

/// Returns the hex SHA-256 of the session's secret, the fake's name and the lowercased value.
/// MySQL's usual collations ignore case, so `Ana@x.com` and `ana@x.com` get the same fake.
fn hash(dialect: Dialect, fake: Fake, value: &str) -> String {
    let name = fake.as_str();
    match dialect {
        Dialect::MySql => {
            format!("SHA2(CONCAT(@tapas_secret, ':{name}:', LOWER(CAST({value} AS CHAR))), 256)")
        }
        Dialect::Postgres => format!(
            "encode(sha256(convert_to(current_setting('tapas.secret') || ':{name}:' || \
             lower(CAST({value} AS text)), 'UTF8')), 'hex')"
        ),
    }
}

/// Returns `text` as a SQL string literal. Fake text is plain ASCII, without quotes.
fn quote(text: &str) -> String {
    format!("'{text}'")
}

/// Builds the pieces of one fake from one hash.
struct Maker {
    dialect: Dialect,
    hash: String,
}

impl Maker {
    /// The number the hash's `slot`th group of eight hex digits makes, up to 2^32 - 1.
    fn number(&self, slot: usize) -> String {
        let start = slot * 8 + 1;
        let hash = &self.hash;
        match self.dialect {
            Dialect::MySql => {
                format!("CAST(CONV(SUBSTRING({hash}, {start}, 8), 16, 10) AS UNSIGNED)")
            }
            Dialect::Postgres => {
                format!("CAST(CAST('x' || substr({hash}, {start}, 8) AS bit(32)) AS bigint)")
            }
        }
    }

    /// The `index`th hex digit of the hash, as a number from 0 to 9.
    fn digit(&self, index: usize) -> String {
        let hash = &self.hash;
        match self.dialect {
            Dialect::MySql => {
                format!("MOD(CONV(SUBSTRING({hash}, {index}, 1), 16, 10), 10)")
            }
            Dialect::Postgres => format!(
                "MOD(CAST(CAST('x' || substr({hash}, {index}, 1) AS bit(4)) AS integer), 10)"
            ),
        }
    }

    /// A number from `low` to `high`, both included.
    fn range(&self, slot: usize, low: u32, high: u32) -> String {
        format!("({low} + MOD({}, {}))", self.number(slot), high - low + 1)
    }

    /// One of `items`, chosen by the `slot`th number.
    fn pick(&self, slot: usize, items: &[&str]) -> String {
        let choice = format!("1 + MOD({}, {})", self.number(slot), items.len());
        let literals: Vec<String> = items.iter().map(|item| quote(item)).collect();
        let list = literals.join(", ");
        match self.dialect {
            Dialect::MySql => format!("ELT({choice}, {list})"),
            Dialect::Postgres => format!("(ARRAY[{list}])[{choice}]"),
        }
    }

    /// Like [`Maker::pick`], among `items` in lowercase.
    fn pick_lowercase(&self, slot: usize, items: &[&str]) -> String {
        let lowercase: Vec<String> = items.iter().map(|item| item.to_ascii_lowercase()).collect();
        let items: Vec<&str> = lowercase.iter().map(String::as_str).collect();
        self.pick(slot, &items)
    }

    /// Twelve hex digits no pick or number reads, so two values rarely share one, even when they
    /// share a name.
    fn unique(&self) -> String {
        let hash = &self.hash;
        match self.dialect {
            Dialect::MySql => format!("SUBSTRING({hash}, 33, 12)"),
            Dialect::Postgres => format!("substr({hash}, 33, 12)"),
        }
    }

    /// `expression` as text.
    fn text(&self, expression: &str) -> String {
        match self.dialect {
            Dialect::MySql => format!("CAST({expression} AS CHAR)"),
            Dialect::Postgres => format!("CAST({expression} AS text)"),
        }
    }

    /// `expression`, as text of at least `width` characters, with zeros at the front.
    fn padded(&self, expression: &str, width: usize) -> String {
        format!("LPAD({}, {width}, '0')", self.text(expression))
    }

    /// The pieces, one after another.
    fn concat(&self, pieces: &[String]) -> String {
        let (open, separator, close) = self.dialect.concat();
        let mut out = String::from_utf8_lossy(open).into_owned();
        out.push_str(&pieces.join(&String::from_utf8_lossy(separator)));
        out.push_str(&String::from_utf8_lossy(close));
        out
    }

    /// Sixteen digits that pass the Luhn check, in the `400000` test range.
    fn credit_card(&self) -> String {
        // The check digit comes from the payload `4000 00` and nine digits of the hash. Counting
        // from the left, the odd places double; the 4 in the first place adds 8, and each zero adds
        // nothing, so the sum starts at 8.
        let mut sum = vec!["8".to_string()];
        let mut pieces = vec![quote("400000")];
        for place in 1..=9 {
            let digit = self.digit(place);
            sum.push(if place % 2 == 1 {
                let big = match self.dialect {
                    Dialect::MySql => format!("({digit} > 4)"),
                    Dialect::Postgres => format!("CAST({digit} > 4 AS integer)"),
                };
                format!("(2 * {digit} - 9 * {big})")
            } else {
                digit.clone()
            });
            pieces.push(self.text(&digit));
        }
        let total = sum.join(" + ");
        pieces.push(self.text(&format!("MOD(10 - MOD({total}, 10), 10)")));
        self.concat(&pieces)
    }

    /// A sentence of eight words.
    fn lorem(&self) -> String {
        let capitalized: Vec<String> = LOREM
            .iter()
            .map(|word| {
                let mut letters = word.chars();
                let first = letters.next().map(|c| c.to_ascii_uppercase());
                first.into_iter().chain(letters).collect()
            })
            .collect();
        let capitalized: Vec<&str> = capitalized.iter().map(String::as_str).collect();
        let mut pieces = vec![self.pick(0, &capitalized)];
        for slot in 1..8 {
            pieces.push(quote(" "));
            pieces.push(self.pick(slot, LOREM));
        }
        pieces.push(quote("."));
        self.concat(&pieces)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_the_secret_the_fake_and_the_lowercased_value() {
        let sql = fake_expression(Dialect::MySql, Fake::FirstName, "`first_name`");
        assert!(
            sql.contains(
                "SHA2(CONCAT(@tapas_secret, ':first_name:', LOWER(CAST(`first_name` AS CHAR))), 256)"
            ),
            "{sql}"
        );
        assert!(sql.starts_with("ELT(1 + MOD("), "{sql}");
        assert!(sql.contains("'Ada'") && sql.contains("'Zoe'"), "{sql}");
    }

    #[test]
    fn postgres_reads_the_secret_from_a_setting() {
        let sql = fake_expression(Dialect::Postgres, Fake::FirstName, "\"first_name\"");
        assert!(
            sql.contains(
                "encode(sha256(convert_to(current_setting('tapas.secret') || ':first_name:' || \
                 lower(CAST(\"first_name\" AS text)), 'UTF8')), 'hex')"
            ),
            "{sql}"
        );
        assert!(sql.starts_with("(ARRAY['Ada'"), "{sql}");
    }

    #[test]
    fn every_fake_is_balanced_on_both_dialects() {
        for dialect in [Dialect::MySql, Dialect::Postgres] {
            for fake in Fake::ALL {
                let sql = fake_expression(dialect, fake, "`v`");
                assert_eq!(
                    sql.matches('(').count(),
                    sql.matches(')').count(),
                    "{fake} on {dialect}: {sql}"
                );
            }
        }
    }
}
