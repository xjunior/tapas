//! What an encryption's `write` puts in each column.

use serde_yaml_ng::Value;

/// One entry of `write`: a column, and what is written there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenColumn {
    /// The column's name, where `{column}` stands for the rule's column.
    pub(super) pattern: String,
    /// What the column holds.
    pub value: Written,
}

impl WrittenColumn {
    /// Returns the column this entry writes for a rule on `column`.
    #[must_use]
    pub fn name_for(&self, column: &str) -> String {
        self.pattern.replace("{column}", column)
    }
}

/// What an encryption writes in one column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    /// Text, with the encryption's output in it.
    Text(Vec<Part>),
    /// A JSON object with these keys, in this order.
    Object(Vec<(String, Written)>),
}

impl Written {
    /// Returns whether `part` is written anywhere in it.
    pub(super) fn uses(&self, part: &Part) -> bool {
        match self {
            Self::Text(parts) => parts.contains(part),
            Self::Object(entries) => entries.iter().any(|(_, value)| value.uses(part)),
        }
    }

    /// Reads text where `{ciphertext}`, `{iv}`, `{tag}` and `{ciphertext+tag}` are placeholders
    /// and every other brace is plain text, so literal JSON needs no escaping.
    fn parse_text(text: &str) -> Result<Self, String> {
        let mut parts = Vec::new();
        let mut plain = String::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            plain.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            let word = after.find('}').map(|close| &after[..close]);
            let part = match word {
                Some("ciphertext") => Some(Part::Ciphertext),
                Some("iv") => Some(Part::Iv),
                Some("tag") => Some(Part::Tag),
                Some("ciphertext+tag") => Some(Part::CiphertextAndTag),
                Some(word) if is_plain_word(word) => {
                    return Err(format!(
                        "`{{{word}}}` isn't a placeholder: `write` has `{{ciphertext}}`, `{{iv}}`, \
                         `{{tag}}` and `{{ciphertext+tag}}`"
                    ));
                }
                Some(_) | None => None,
            };
            match (part, word) {
                (Some(part), Some(word)) => {
                    if !plain.is_empty() {
                        parts.push(Part::Text(std::mem::take(&mut plain)));
                    }
                    parts.push(part);
                    rest = &after[word.len() + 1..];
                }
                (_, _) => {
                    plain.push('{');
                    rest = after;
                }
            }
        }
        plain.push_str(rest);
        if !plain.is_empty() {
            parts.push(Part::Text(plain));
        }
        Ok(Self::Text(parts))
    }
}

/// Returns whether `word` reads as a misspelt placeholder: letters, `_` and `+` only.
fn is_plain_word(word: &str) -> bool {
    !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'+'))
}

impl TryFrom<Value> for Written {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        const EXPECTED: &str = "a value of `write` is text, or a mapping of text, which is \
                                written as a JSON object";
        match value {
            Value::String(text) => Self::parse_text(&text),
            Value::Mapping(mapping) => {
                let mut entries = Vec::with_capacity(mapping.len());
                for (key, value) in mapping {
                    let Value::String(key) = key else {
                        return Err(EXPECTED.to_string());
                    };
                    entries.push((key, Self::try_from(value)?));
                }
                Ok(Self::Object(entries))
            }
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Sequence(_)
            | Value::Tagged(_) => Err(EXPECTED.to_string()),
        }
    }
}

/// A piece of the text an encryption writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Text written as it is.
    Text(String),
    /// `{ciphertext}`: the encrypted value, encoded.
    Ciphertext,
    /// `{iv}`: the IV, encoded.
    Iv,
    /// `{tag}`: the tag, encoded.
    Tag,
    /// `{ciphertext+tag}`: the encrypted value with the tag after it, encoded as one.
    CiphertextAndTag,
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::*;

    #[test]
    fn only_the_four_placeholders_are_read_out_of_written_text() -> Result<()> {
        let json = r#"{"p":"{ciphertext}","h":{"iv":"{iv}","at":"{tag}"}} {} {0}"#;
        let text = |text: &str| Part::Text(text.to_string());
        assert_eq!(
            Written::parse_text(json),
            Ok(Written::Text(vec![
                text(r#"{"p":""#),
                Part::Ciphertext,
                text(r#"","h":{"iv":""#),
                Part::Iv,
                text(r#"","at":""#),
                Part::Tag,
                text(r#""}} {} {0}"#),
            ]))
        );
        assert_eq!(
            Written::parse_text("v1:{ciphertext+tag}"),
            Ok(Written::Text(vec![text("v1:"), Part::CiphertextAndTag]))
        );
        assert_eq!(
            Written::parse_text("{cyphertext}"),
            Err(
                "`{cyphertext}` isn't a placeholder: `write` has `{ciphertext}`, `{iv}`, `{tag}` \
                 and `{ciphertext+tag}`"
                    .to_string()
            )
        );
        Ok(())
    }
}
