//! Tells whether a column's name suggests it holds sensitive data. It reads names only, so
//! it's pure, and anything that needs the answer, such as the `tapas validate` lint, can ask.

use std::mem;

/// What a sensitive column probably holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sensitive {
    /// An email address.
    Email,
    /// A phone number.
    Phone,
    /// A password, token, key or other secret.
    Secret,
    /// A person's name.
    Name,
    /// A date of birth.
    Birth,
    /// A government ID, such as a social security or passport number.
    GovernmentId,
    /// A card or bank account number.
    Payment,
}

impl Sensitive {
    /// Returns what the column holds, to finish "looks like ...".
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Sensitive::Email => "an email address",
            Sensitive::Phone => "a phone number",
            Sensitive::Secret => "a secret",
            Sensitive::Name => "a person's name",
            Sensitive::Birth => "a date of birth",
            Sensitive::GovernmentId => "a government ID",
            Sensitive::Payment => "payment details",
        }
    }
}

/// Returns what `column` probably holds if its name suggests sensitive data, ignoring case and
/// separators: `Email`, `e_mail` and `userEmail` are alike. A name that says it only points at
/// or describes such data, such as `email_id`, `phone_verified` or `has_password`, is not.
#[must_use]
pub fn classify(column: &str) -> Option<Sensitive> {
    let words = words(column);
    let (Some(first), Some(last)) = (words.first(), words.last()) else {
        return None;
    };
    if words.len() > 1
        && (LEADING_DESCRIPTIONS.contains(&first.as_str())
            || TRAILING_DESCRIPTIONS.contains(&last.as_str()))
    {
        return None;
    }
    // Without separators, so `credit_card` and `creditcard` are alike.
    let joined = words.concat();
    for (part, what) in PARTS {
        if joined.contains(part) {
            return Some(*what);
        }
    }
    for (word, what) in WORDS {
        if words.iter().any(|found| found == word) {
            return Some(*what);
        }
    }
    None
}

/// Text that marks a name as sensitive wherever it sits in it, in the order they're tried: a
/// `email_confirmation_token` holds a secret before it holds an email. Written without
/// separators.
const PARTS: &[(&str, Sensitive)] = &[
    ("password", Sensitive::Secret),
    ("passwd", Sensitive::Secret),
    ("token", Sensitive::Secret),
    ("secret", Sensitive::Secret),
    ("apikey", Sensitive::Secret),
    ("accesskey", Sensitive::Secret),
    ("privatekey", Sensitive::Secret),
    ("email", Sensitive::Email),
    ("phone", Sensitive::Phone),
    ("socialsecurity", Sensitive::GovernmentId),
    ("passport", Sensitive::GovernmentId),
    ("firstname", Sensitive::Name),
    ("lastname", Sensitive::Name),
    ("fullname", Sensitive::Name),
    ("surname", Sensitive::Name),
    ("birth", Sensitive::Birth),
    ("creditcard", Sensitive::Payment),
];

/// Short names that mark a name as sensitive only as a whole word, since inside a longer one
/// they are just letters: `ssn` is in `classname`.
const WORDS: &[(&str, Sensitive)] = &[
    ("ssn", Sensitive::GovernmentId),
    ("pwd", Sensitive::Secret),
    ("dob", Sensitive::Birth),
    ("iban", Sensitive::Payment),
];

/// Last words that say a column describes or points at sensitive data, not holds it.
const TRAILING_DESCRIPTIONS: &[&str] = &[
    "id",
    "ids",
    "at",
    "on",
    "count",
    "type",
    "kind",
    "status",
    "verified",
    "confirmed",
    "sent",
    "enabled",
];

/// First words that say the same, as in the flag `has_password`.
const LEADING_DESCRIPTIONS: &[&str] = &["is", "has"];

/// Splits a column name into lowercase words at separators and at camelCase boundaries, keeping
/// an acronym together: `userSSNLast4` is `user`, `ssn` and `last4`.
fn words(column: &str) -> Vec<String> {
    let characters: Vec<char> = column.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    for (index, &character) in characters.iter().enumerate() {
        if !character.is_alphanumeric() {
            if !word.is_empty() {
                words.push(mem::take(&mut word));
            }
            continue;
        }
        let starts_word = index > 0 && {
            let previous = characters[index - 1];
            let ends_acronym = characters
                .get(index + 1)
                .is_some_and(|next| next.is_lowercase());
            character.is_uppercase()
                && (previous.is_lowercase()
                    || previous.is_numeric()
                    || (previous.is_uppercase() && ends_acronym))
        };
        if starts_word && !word.is_empty() {
            words.push(mem::take(&mut word));
        }
        word.extend(character.to_lowercase());
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_say_what_they_hold_are_sensitive() {
        let expected = [
            ("email", Sensitive::Email),
            ("Email", Sensitive::Email),
            ("contact_email", Sensitive::Email),
            ("e_mail", Sensitive::Email),
            ("useremail", Sensitive::Email),
            ("billingEmailAddress", Sensitive::Email),
            ("phone", Sensitive::Phone),
            ("phone_number", Sensitive::Phone),
            ("mobilePhone", Sensitive::Phone),
            ("password", Sensitive::Secret),
            ("encrypted_password", Sensitive::Secret),
            ("passwd", Sensitive::Secret),
            ("password_hash", Sensitive::Secret),
            ("auth_token", Sensitive::Secret),
            ("api_key", Sensitive::Secret),
            ("apiKey", Sensitive::Secret),
            ("client_secret", Sensitive::Secret),
            ("ssn", Sensitive::GovernmentId),
            ("user_ssn", Sensitive::GovernmentId),
            ("userSSN", Sensitive::GovernmentId),
            ("SSN_last4", Sensitive::GovernmentId),
            ("social_security_number", Sensitive::GovernmentId),
            ("passport_number", Sensitive::GovernmentId),
            ("first_name", Sensitive::Name),
            ("lastName", Sensitive::Name),
            ("full_name", Sensitive::Name),
            ("birthdate", Sensitive::Birth),
            ("date_of_birth", Sensitive::Birth),
            ("dob", Sensitive::Birth),
            ("credit_card_number", Sensitive::Payment),
            ("iban", Sensitive::Payment),
        ];
        for (column, what) in expected {
            assert_eq!(classify(column), Some(what), "{column}");
        }
    }

    #[test]
    fn ordinary_names_are_not_sensitive() {
        for column in [
            "id",
            "name",
            "title",
            "created_at",
            "status",
            "total",
            "address_id",
            "classname",
            "assn",
            "pwdx_count",
            "keyboard",
        ] {
            assert_eq!(classify(column), None, "{column}");
        }
    }

    #[test]
    fn a_name_that_points_at_or_describes_sensitive_data_is_not_sensitive() {
        for column in [
            "email_id",
            "phone_ids",
            "token_count",
            "password_changed_at",
            "email_confirmed_on",
            "phone_type",
            "email_status",
            "has_password",
            "is_email_verified",
            "phone_verified",
            "email_sent",
        ] {
            assert_eq!(classify(column), None, "{column}");
        }
    }

    #[test]
    fn a_secret_wins_over_what_it_unlocks() {
        assert_eq!(
            classify("email_confirmation_token"),
            Some(Sensitive::Secret)
        );
    }

    #[test]
    fn a_name_is_split_into_words_at_separators_and_humps() {
        assert_eq!(words("userSSNLast4"), ["user", "ssn", "last4"]);
        assert_eq!(words("SSN_last4"), ["ssn", "last4"]);
        assert_eq!(
            words("billing-Email address"),
            ["billing", "email", "address"]
        );
        assert!(words("__").is_empty());
    }

    #[test]
    fn says_what_a_column_holds() {
        assert_eq!(Sensitive::Email.describe(), "an email address");
        assert_eq!(Sensitive::Payment.describe(), "payment details");
    }
}
