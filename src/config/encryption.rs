//! The `sanitize.encryption` recipes: how an `encrypted` rule's value is encrypted, and what is
//! written in which column.

use std::fmt::{self, Display, Formatter};
use std::num::NonZeroU32;

use serde::Deserialize;
use serde_yaml_ng::{Mapping, Value};

/// One entry of `sanitize.encryption`: a cipher, where its key and IV come from, and what lands
/// in each column.
#[derive(Debug, Clone, PartialEq)]
pub struct Encryption {
    /// The cipher that encrypts the value.
    pub cipher: Cipher,
    /// Where the key and the IV come from.
    pub secret: Secret,
    /// How bytes are written as text.
    pub encoding: Encoding,
    /// What is written, column by column, in the order the file lists them.
    pub write: Vec<WrittenColumn>,
    /// The file that has the recipe, for messages.
    pub file: String,
}

impl Encryption {
    /// Checks a recipe as `file` wrote it. The error says what is wrong, without where.
    pub(super) fn try_new(recipe: EncryptionFile, file: &str) -> Result<Self, String> {
        let cipher = recipe.cipher;
        let secret = match (recipe.key, recipe.iv, recipe.key_and_iv) {
            (Some(key), Some(iv), None) => Secret::Separate {
                key: key.try_into()?,
                iv: iv.try_into()?,
            },
            (None, None, Some(both)) => Secret::Together(both.evp_bytes_to_key.into()),
            (Some(_), None, None) => return Err("`key` needs an `iv` next to it".to_string()),
            (None, Some(_), None) => return Err("`iv` needs a `key` next to it".to_string()),
            (None, None, None) => {
                return Err("add `key` and `iv`, or `key_and_iv`".to_string());
            }
            (Some(_), _, Some(_)) | (_, Some(_), Some(_)) => {
                return Err("`key_and_iv` makes both, so leave `key` and `iv` out".to_string());
            }
        };
        let mut write = Vec::with_capacity(recipe.write.len());
        for (column, value) in recipe.write {
            let Value::String(pattern) = column else {
                return Err("each key of `write` is a column, such as `\"{column}\"`".to_string());
            };
            if pattern.trim().is_empty() {
                return Err("a column of `write` can't be empty".to_string());
            }
            write.push(WrittenColumn {
                pattern,
                value: Written::try_from(value)?,
            });
        }
        // Without it the rule's own column would keep the value it has.
        if !write.iter().any(|column| column.pattern == "{column}") {
            return Err(
                "`write` must set `\"{column}\"`, the rule's own column, or its value would stay"
                    .to_string(),
            );
        }
        let uses = |part: Part| write.iter().any(|column| column.value.uses(&part));
        if !uses(Part::Ciphertext) && !uses(Part::CiphertextAndTag) {
            return Err(
                "`write` never writes the ciphertext: use `{ciphertext}` or `{ciphertext+tag}`"
                    .to_string(),
            );
        }
        let tagged = uses(Part::Tag) || uses(Part::CiphertextAndTag);
        match cipher {
            Cipher::Aes256Gcm if !tagged => {
                return Err(format!(
                    "{cipher} makes a tag, which no reader can do without: write `{{tag}}` or \
                     `{{ciphertext+tag}}`"
                ));
            }
            Cipher::Aes256Cbc if tagged => {
                return Err(format!(
                    "{cipher} makes no tag: take `{{tag}}` out of `write`"
                ));
            }
            Cipher::Aes256Gcm | Cipher::Aes256Cbc => {}
        }
        Ok(Self {
            cipher,
            secret,
            encoding: recipe.encoding,
            write,
            file: file.to_string(),
        })
    }

    /// Returns the environment variables the recipe reads.
    #[must_use]
    pub fn variables(&self) -> Vec<&str> {
        match &self.secret {
            Secret::Separate { key, iv } => {
                let mut names = match key {
                    KeySource::Env(name) => vec![name.as_str()],
                    KeySource::Pbkdf2(derived) => {
                        vec![derived.password.as_str(), derived.salt.as_str()]
                    }
                };
                match iv {
                    IvSource::Env(name) => names.push(name),
                    IvSource::Random | IvSource::HmacSha256 => {}
                }
                names
            }
            Secret::Together(derived) => vec![derived.password.as_str()],
        }
    }
}

/// The cipher of an encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Cipher {
    /// AES-256 in Galois/Counter mode, which also makes a 16-byte tag.
    #[serde(rename = "aes-256-gcm")]
    Aes256Gcm,
    /// AES-256 in cipher block chaining mode, padded as PKCS#7.
    #[serde(rename = "aes-256-cbc")]
    Aes256Cbc,
}

impl Cipher {
    /// The bytes of a key, for either cipher.
    pub const KEY_LEN: usize = 32;

    /// Returns the bytes of the cipher's IV.
    #[must_use]
    pub fn iv_len(self) -> usize {
        match self {
            Self::Aes256Gcm => 12,
            Self::Aes256Cbc => 16,
        }
    }
}

impl Display for Cipher {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Aes256Gcm => "aes-256-gcm",
            Self::Aes256Cbc => "aes-256-cbc",
        })
    }
}

/// Where an encryption's key and IV come from. Keys and passwords are only ever named by the
/// environment variable that holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Secret {
    /// `key` and `iv`: each from its own source.
    Separate {
        /// Where the key comes from.
        key: KeySource,
        /// Where the IV comes from.
        iv: IvSource,
    },
    /// `key_and_iv`: both derived from one password.
    Together(EvpBytesToKey),
}

/// Where a key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// `{ env: NAME }`: the variable's bytes, as they are.
    Env(String),
    /// `{ pbkdf2: … }`: derived from a password and a salt.
    Pbkdf2(Pbkdf2),
}

/// A key derived with PBKDF2-HMAC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pbkdf2 {
    /// The variable that holds the password.
    pub password: String,
    /// The variable that holds the salt.
    pub salt: String,
    /// How many times the digest runs.
    pub iterations: NonZeroU32,
    /// The digest of the HMAC.
    pub digest: Pbkdf2Digest,
}

/// The digest PBKDF2 runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pbkdf2Digest {
    /// SHA-1.
    Sha1,
    /// SHA-256.
    Sha256,
}

/// Where an IV comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IvSource {
    /// `random`: differs from value to value. The same seed and value make the same one.
    Random,
    /// `hmac-sha256`: the HMAC of the plain value under the key, cut to the cipher's IV length,
    /// so the same value always encrypts to the same bytes.
    HmacSha256,
    /// `{ env: NAME }`: the variable's bytes, the same for every value.
    Env(String),
}

/// A key and an IV derived together from one password, as OpenSSL's `EVP_BytesToKey` does with
/// MD5 and no salt: the key is the first bytes it makes, the IV the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvpBytesToKey {
    /// The variable that holds the password.
    pub password: String,
    /// How many times the digest runs for each block.
    pub iterations: NonZeroU32,
}

/// How an encryption writes bytes as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    /// Base64 on one line, with padding.
    Base64,
    /// Base64 with a newline after every 60 characters and at the end.
    Base64Wrapped,
    /// Lowercase hexadecimal.
    Hex,
}

/// One entry of `write`: a column, and what is written there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenColumn {
    /// The column's name, where `{column}` stands for the rule's column.
    pattern: String,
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
    fn uses(&self, part: &Part) -> bool {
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

/// A `sanitize.encryption` entry as a file writes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EncryptionFile {
    cipher: Cipher,
    key: Option<KeyFile>,
    iv: Option<Value>,
    key_and_iv: Option<KeyAndIvFile>,
    encoding: Encoding,
    write: Mapping,
}

/// `{ env: NAME }`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvFile {
    env: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile {
    env: Option<String>,
    pbkdf2: Option<Pbkdf2File>,
}

impl TryFrom<KeyFile> for KeySource {
    type Error = String;

    fn try_from(key: KeyFile) -> Result<Self, Self::Error> {
        match (key.env, key.pbkdf2) {
            (Some(name), None) => Ok(Self::Env(name)),
            (None, Some(derived)) => Ok(Self::Pbkdf2(Pbkdf2 {
                password: derived.password.env,
                salt: derived.salt.env,
                iterations: derived.iterations,
                digest: derived.digest,
            })),
            (Some(_), Some(_)) | (None, None) => {
                Err("`key` is `{ env: NAME }` or `{ pbkdf2: … }`".to_string())
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pbkdf2File {
    password: EnvFile,
    salt: EnvFile,
    iterations: NonZeroU32,
    digest: Pbkdf2Digest,
}

impl TryFrom<Value> for IvSource {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        const EXPECTED: &str = "`iv` is `random`, `hmac-sha256` or `{ env: NAME }`";
        match value {
            Value::String(word) if word == "random" => Ok(Self::Random),
            Value::String(word) if word == "hmac-sha256" => Ok(Self::HmacSha256),
            Value::Mapping(mapping) if mapping.len() == 1 => match mapping.into_iter().next() {
                Some((Value::String(key), Value::String(name))) if key == "env" => {
                    Ok(Self::Env(name))
                }
                Some(_) | None => Err(EXPECTED.to_string()),
            },
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Sequence(_)
            | Value::Mapping(_)
            | Value::Tagged(_) => Err(EXPECTED.to_string()),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyAndIvFile {
    evp_bytes_to_key: EvpBytesToKeyFile,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvpBytesToKeyFile {
    password: EnvFile,
    // Read so a file says which digest it means, and so another one can be added later.
    #[serde(rename = "digest")]
    _digest: EvpDigest,
    iterations: NonZeroU32,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum EvpDigest {
    Md5,
}

impl From<EvpBytesToKeyFile> for EvpBytesToKey {
    fn from(derived: EvpBytesToKeyFile) -> Self {
        Self {
            password: derived.password.env,
            iterations: derived.iterations,
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::*;
    use crate::config::{Config, Encrypted, Replacement};

    const SAMPLERS: &str = "samplers:\n  - table: users\n    limit: all\n";

    /// A config with one encryption, `ssn`, made of `recipe`'s lines.
    fn with_recipe(recipe: &str) -> String {
        let recipe = recipe.trim_matches('\n').replace('\n', "\n      ");
        format!("{SAMPLERS}sanitize:\n  encryption:\n    ssn:\n      {recipe}\n")
    }

    fn iterations(count: u32) -> NonZeroU32 {
        NonZeroU32::new(count).expect("not zero")
    }

    const PER_VALUE_IV: &str = r#"
cipher: aes-256-gcm
key: { env: TAPAS_KEY }
iv: random
encoding: base64_wrapped
write:
  "{column}": "{ciphertext+tag}"
  "{column}_iv": "{iv}"
"#;

    #[test]
    fn reads_a_recipe_that_writes_two_columns() -> Result<()> {
        let config: Config = with_recipe(PER_VALUE_IV).parse()?;
        let ssn = &config.sanitize.encryption["ssn"];
        assert_eq!(ssn.cipher, Cipher::Aes256Gcm);
        assert_eq!(
            ssn.secret,
            Secret::Separate {
                key: KeySource::Env("TAPAS_KEY".to_string()),
                iv: IvSource::Random,
            }
        );
        assert_eq!(ssn.encoding, Encoding::Base64Wrapped);
        assert_eq!(ssn.file, "config");
        assert_eq!(ssn.variables(), ["TAPAS_KEY"]);
        let written: Vec<(String, &Written)> = ssn
            .write
            .iter()
            .map(|column| (column.name_for("number"), &column.value))
            .collect();
        assert_eq!(
            written,
            [
                (
                    "number".to_string(),
                    &Written::Text(vec![Part::CiphertextAndTag])
                ),
                ("number_iv".to_string(), &Written::Text(vec![Part::Iv])),
            ]
        );
        Ok(())
    }

    #[test]
    fn reads_a_derived_key_and_a_json_object_in_the_order_written() -> Result<()> {
        let recipe = r#"
cipher: aes-256-gcm
key:
  pbkdf2:
    password: { env: PRIMARY }
    salt: { env: SALT }
    iterations: 65536
    digest: sha256
iv: hmac-sha256
encoding: base64
write:
  "{column}":
    p: "{ciphertext}"
    h:
      iv: "{iv}"
      at: "{tag}"
"#;
        let config: Config = with_recipe(recipe).parse()?;
        let ssn = &config.sanitize.encryption["ssn"];
        assert_eq!(
            ssn.secret,
            Secret::Separate {
                key: KeySource::Pbkdf2(Pbkdf2 {
                    password: "PRIMARY".to_string(),
                    salt: "SALT".to_string(),
                    iterations: iterations(65536),
                    digest: Pbkdf2Digest::Sha256,
                }),
                iv: IvSource::HmacSha256,
            }
        );
        assert_eq!(ssn.variables(), ["PRIMARY", "SALT"]);
        let text = |part: Part| Written::Text(vec![part]);
        assert_eq!(
            ssn.write[0].value,
            Written::Object(vec![
                ("p".to_string(), text(Part::Ciphertext)),
                (
                    "h".to_string(),
                    Written::Object(vec![
                        ("iv".to_string(), text(Part::Iv)),
                        ("at".to_string(), text(Part::Tag)),
                    ])
                ),
            ])
        );
        Ok(())
    }

    #[test]
    fn reads_a_key_and_iv_made_from_one_password_and_an_iv_from_a_variable() -> Result<()> {
        let together = r#"
cipher: aes-256-cbc
key_and_iv:
  evp_bytes_to_key: { password: { env: PASSWORD }, digest: md5, iterations: 2048 }
encoding: hex
write:
  "{column}": "{ciphertext}"
"#;
        let config: Config = with_recipe(together).parse()?;
        let ssn = &config.sanitize.encryption["ssn"];
        assert_eq!(ssn.cipher, Cipher::Aes256Cbc);
        assert_eq!(ssn.encoding, Encoding::Hex);
        assert_eq!(
            ssn.secret,
            Secret::Together(EvpBytesToKey {
                password: "PASSWORD".to_string(),
                iterations: iterations(2048),
            })
        );
        assert_eq!(ssn.variables(), ["PASSWORD"]);

        let fixed = together.replace(
            "key_and_iv:\n  evp_bytes_to_key: { password: { env: PASSWORD }, digest: md5, \
             iterations: 2048 }",
            "key: { env: KEY }\niv: { env: IV }",
        );
        let config: Config = with_recipe(&fixed).parse()?;
        let ssn = &config.sanitize.encryption["ssn"];
        assert_eq!(
            ssn.secret,
            Secret::Separate {
                key: KeySource::Env("KEY".to_string()),
                iv: IvSource::Env("IV".to_string()),
            }
        );
        assert_eq!(ssn.variables(), ["KEY", "IV"]);
        Ok(())
    }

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

    #[test]
    fn rejects_a_recipe_that_cannot_work() {
        let cases: [(&str, &str, &str); 13] = [
            (
                "key: { env: TAPAS_KEY }\n",
                "",
                "`iv` needs a `key` next to it",
            ),
            ("iv: random\n", "", "`key` needs an `iv` next to it"),
            (
                "key: { env: TAPAS_KEY }\niv: random\n",
                "",
                "add `key` and `iv`, or `key_and_iv`",
            ),
            (
                "iv: random\n",
                "iv: random\nkey_and_iv:\n  evp_bytes_to_key: { password: { env: P }, digest: md5, \
                 iterations: 1 }\n",
                "`key_and_iv` makes both, so leave `key` and `iv` out",
            ),
            (
                "key: { env: TAPAS_KEY }",
                "key: { env: A, pbkdf2: { password: { env: P }, salt: { env: S }, iterations: 1, \
                 digest: sha1 } }",
                "`key` is `{ env: NAME }` or `{ pbkdf2: … }`",
            ),
            (
                "iv: random",
                "iv: sometimes",
                "`iv` is `random`, `hmac-sha256` or `{ env: NAME }`",
            ),
            (
                "\"{ciphertext+tag}\"",
                "\"{iv}{tag}\"",
                "`write` never writes the ciphertext: use `{ciphertext}` or `{ciphertext+tag}`",
            ),
            (
                "\"{ciphertext+tag}\"",
                "\"{ciphertext}\"",
                "aes-256-gcm makes a tag, which no reader can do without: write `{tag}` or \
                 `{ciphertext+tag}`",
            ),
            (
                "cipher: aes-256-gcm",
                "cipher: aes-256-cbc",
                "aes-256-cbc makes no tag: take `{tag}` out of `write`",
            ),
            (
                "\"{ciphertext+tag}\"",
                "[\"{ciphertext+tag}\"]",
                "a value of `write` is text, or a mapping of text, which is written as a JSON \
                 object",
            ),
            (
                "\"{ciphertext+tag}\"",
                "{ p: \"{ciphertext+tag}\", n: 1 }",
                "a value of `write` is text, or a mapping of text, which is written as a JSON \
                 object",
            ),
            (
                "\"{column}\": \"{ciphertext+tag}\"",
                "\"{column}_data\": \"{ciphertext+tag}\"",
                "`write` must set `\"{column}\"`, the rule's own column, or its value would stay",
            ),
            (
                "\"{column}_iv\": \"{iv}\"",
                "\"{column}_iv\": \"{vi}\"",
                "`{vi}` isn't a placeholder: `write` has `{ciphertext}`, `{iv}`, `{tag}` and \
                 `{ciphertext+tag}`",
            ),
        ];
        for (from, to, expected) in cases {
            assert!(PER_VALUE_IV.contains(from), "{from} is in the recipe");
            let error = with_recipe(&PER_VALUE_IV.replace(from, to))
                .parse::<Config>()
                .expect_err(expected);
            assert_eq!(
                error.to_string(),
                format!("config sanitize.encryption.ssn: {expected}")
            );
        }
    }

    #[test]
    fn rejects_words_a_recipe_does_not_have() {
        for (from, to, expected) in [
            (
                "aes-256-gcm",
                "aes-128-gcm",
                "unknown variant `aes-128-gcm`, expected `aes-256-gcm` or `aes-256-cbc`",
            ),
            (
                "base64_wrapped",
                "base32",
                "unknown variant `base32`, expected one of `base64`, `base64_wrapped`, `hex`",
            ),
            (
                "key: { env: TAPAS_KEY }",
                "key: { value: secret }",
                "unknown field `value`, expected `env` or `pbkdf2`",
            ),
            (
                "iv: random",
                "iv: random\nsalt: random",
                "unknown field `salt`",
            ),
        ] {
            let error = with_recipe(&PER_VALUE_IV.replace(from, to))
                .parse::<Config>()
                .expect_err(expected);
            assert!(
                error.to_string().contains(expected),
                "{error} should say: {expected}"
            );
        }
    }

    /// A config whose `users.ssn` is `rule`, with the encryptions `names`.
    fn with_rule(rule: &str, names: &[&str]) -> String {
        let mut yaml = format!("{SAMPLERS}sanitize:\n");
        if !names.is_empty() {
            yaml.push_str("  encryption:\n");
        }
        for name in names {
            let recipe = PER_VALUE_IV.trim_matches('\n').replace('\n', "\n      ");
            yaml.push_str(&format!("    {name}:\n      {recipe}\n"));
        }
        yaml.push_str(&format!("  tables:\n    users:\n      ssn: {rule}\n"));
        yaml
    }

    #[test]
    fn an_encrypted_rule_uses_the_only_encryption_or_the_one_it_names() -> Result<()> {
        let config: Config = with_rule("{ encrypted: \"Plain Value\" }", &["ssn"]).parse()?;
        let rule = &config.sanitize.tables["users"][0];
        let Replacement::Encrypted(encrypted) = &rule.replacement else {
            panic!("an encrypted rule, not {:?}", rule.replacement);
        };
        assert_eq!(
            encrypted,
            &Encrypted {
                plain: "Plain Value".to_string(),
                using: None,
            }
        );
        assert_eq!(rule.replacement.to_string(), "encrypted");
        let (name, _) = config
            .sanitize
            .encryption_for(encrypted)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(name, "ssn");

        let config: Config = with_rule("{ encrypted: 42, using: pii }", &["ssn", "pii"]).parse()?;
        let Replacement::Encrypted(encrypted) = &config.sanitize.tables["users"][0].replacement
        else {
            panic!("an encrypted rule");
        };
        assert_eq!(encrypted.plain, "42");
        let (name, _) = config
            .sanitize
            .encryption_for(encrypted)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(name, "pii");
        Ok(())
    }

    #[test]
    fn rejects_an_encrypted_rule_whose_encryption_cannot_be_told() {
        for (rule, names, expected) in [
            (
                "{ encrypted: x }",
                &[][..],
                "config sanitize.tables.users.ssn: an `encrypted` value needs an encryption: add \
                 one under sanitize.encryption",
            ),
            (
                "{ encrypted: x }",
                &["ssn", "pii"][..],
                "config sanitize.tables.users.ssn: say which encryption with `using:`: \
                 sanitize.encryption has `pii`, `ssn`",
            ),
            (
                "{ encrypted: x, using: pi }",
                &["ssn", "pii"][..],
                "config sanitize.tables.users.ssn: `using: pi` names no encryption: \
                 sanitize.encryption has `pii`, `ssn`",
            ),
            (
                "{ encrypted: x, using: pii }",
                &[][..],
                "config sanitize.tables.users.ssn: `using: pii` names an encryption, but \
                 sanitize.encryption has none",
            ),
        ] {
            let error = with_rule(rule, names)
                .parse::<Config>()
                .expect_err(expected);
            assert_eq!(error.to_string(), expected);
        }
        for (rule, expected) in [
            (
                "{ encrypted: { fake: email } }",
                "an encrypted value is `{ encrypted: \"text\" }`, with `using: <encryption>` when \
                 sanitize.encryption has several",
            ),
            (
                "{ encrypted: \"\" }",
                "an encrypted value can't be empty: use `{ value: \"\" }`",
            ),
            (
                "{ encryptd: x }",
                "a replacement is `keep`, `null`, `{ value: … }`, `{ fake: … }`, \
                 `{ template: … }` or `{ encrypted: … }`",
            ),
        ] {
            let error = with_rule(rule, &["ssn"])
                .parse::<Config>()
                .expect_err(expected);
            assert!(
                error.to_string().contains(expected),
                "{error} should say: {expected}"
            );
        }
    }
}
