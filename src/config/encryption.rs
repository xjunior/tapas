//! The `sanitize.encryption` recipes: how an `encrypted` rule's value is encrypted, and what is
//! written in which column.

use std::fmt::{self, Display, Formatter};
use std::num::NonZeroU32;

use serde::Deserialize;
use serde_yaml_ng::Value;

use super::file::{self, EncryptionFile};
use super::written::{Part, Written, WrittenColumn};

/// One entry of `sanitize.encryption`: a cipher, where its key and IV come from, and what lands
/// in each column.
#[derive(Debug, Clone, PartialEq)]
pub struct Encryption {
    /// The cipher that encrypts the value.
    pub cipher: Cipher,
    /// Where the key and the IV come from.
    pub key_and_iv: KeyAndIv,
    /// How bytes are written as text.
    pub encoding: TextEncoding,
    /// What is written, column by column, in the order the file lists them.
    pub write: Vec<WrittenColumn>,
    /// The file that has the recipe, for messages.
    pub file: String,
}

impl Encryption {
    /// Checks a recipe as `file` wrote it. The error says what is wrong, without where.
    pub(super) fn try_new(recipe: EncryptionFile, file: &str) -> Result<Self, String> {
        let cipher = recipe.cipher;
        let key_and_iv = match (recipe.key, recipe.iv, recipe.key_and_iv) {
            (Some(key), Some(iv), None) => KeyAndIv::Separate {
                key: key.try_into()?,
                iv: iv.try_into()?,
            },
            (None, None, Some(both)) => KeyAndIv::Derived(both.evp_bytes_to_key),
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
        // An IV that differs from value to value is in no config: a reader needs it written.
        let iv_per_value = match &key_and_iv {
            KeyAndIv::Separate { iv, .. } => match iv {
                IvSource::Random | IvSource::HmacSha256 => true,
                IvSource::Env(_) => false,
            },
            KeyAndIv::Derived(_) => false,
        };
        if iv_per_value && !uses(Part::Iv) {
            return Err(
                "each value gets an IV of its own, which no reader can do without: write `{iv}`"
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
            key_and_iv,
            encoding: recipe.encoding,
            write,
            file: file.to_string(),
        })
    }

    /// Returns the environment variables the recipe reads.
    #[must_use]
    pub fn variables(&self) -> Vec<&str> {
        match &self.key_and_iv {
            KeyAndIv::Separate { key, iv } => {
                let mut names = match key {
                    KeySource::Env(variable) => vec![variable.name.as_str()],
                    KeySource::Pbkdf2(derived) => {
                        vec![derived.password.as_str(), derived.salt.as_str()]
                    }
                };
                match iv {
                    IvSource::Env(variable) => names.push(&variable.name),
                    IvSource::Random | IvSource::HmacSha256 => {}
                }
                names
            }
            KeyAndIv::Derived(derived) => vec![derived.password.as_str()],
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
pub enum KeyAndIv {
    /// `key` and `iv`: each from its own source.
    Separate {
        /// Where the key comes from.
        key: KeySource,
        /// Where the IV comes from.
        iv: IvSource,
    },
    /// `key_and_iv`: both derived from one password.
    Derived(EvpBytesToKey),
}

/// Where a key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// `{ env: NAME }`: the variable's bytes.
    Env(Variable),
    /// `{ pbkdf2: … }`: derived from a password and a salt.
    Pbkdf2(Pbkdf2),
}

/// An environment variable that holds a key or an IV.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    /// The variable's name.
    pub name: String,
    /// How its text stands for the bytes.
    pub encoding: VariableEncoding,
}

/// How a variable's text stands for a key's or an IV's bytes. A variable can't hold every byte,
/// so a key of any bytes needs one of the encodings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VariableEncoding {
    /// The text's own bytes.
    #[default]
    Raw,
    /// Hexadecimal, in either case.
    Hex,
    /// Base64, with padding.
    Base64,
}

/// A key derived with PBKDF2-HMAC, as a file writes it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pbkdf2 {
    /// The variable that holds the password.
    #[serde(deserialize_with = "file::env")]
    pub password: String,
    /// The variable that holds the salt.
    #[serde(deserialize_with = "file::env")]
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
    /// `random`: differs from value to value. It is an HMAC of the seed and the value under the
    /// key, so the same seed, key and value make the same one, and it gives the seed away to
    /// nobody.
    Random,
    /// `hmac-sha256`: the HMAC of the plain value under the key, cut to the cipher's IV length,
    /// so the same value always encrypts to the same bytes.
    HmacSha256,
    /// `{ env: NAME }`: the variable's bytes, the same for every value.
    Env(Variable),
}

/// A key and an IV derived together from one password, as OpenSSL's `EVP_BytesToKey` does with
/// no salt: the key is the first bytes it makes, the IV the next. As a file writes it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvpBytesToKey {
    /// The variable that holds the password.
    #[serde(deserialize_with = "file::env")]
    pub password: String,
    /// The digest that makes each block.
    pub digest: EvpDigest,
    /// How many times the digest runs for each block.
    pub iterations: NonZeroU32,
}

/// The digest `EVP_BytesToKey` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvpDigest {
    /// MD5.
    Md5,
}

/// How an encryption writes bytes as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextEncoding {
    /// Base64 on one line, with padding.
    Base64,
    /// Base64 with a newline after every 60 characters and at the end.
    Base64Wrapped,
    /// Lowercase hexadecimal.
    Hex,
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::*;
    use crate::config::Config;

    const SAMPLERS: &str = "samplers:\n  - table: users\n    limit: all\n";

    /// A config with one encryption, `ssn`, made of `recipe`'s lines.
    fn with_recipe(recipe: &str) -> String {
        let recipe = recipe.trim_matches('\n').replace('\n', "\n      ");
        format!("{SAMPLERS}sanitize:\n  encryption:\n    ssn:\n      {recipe}\n")
    }

    /// A variable read as it is.
    fn raw(name: &str) -> Variable {
        Variable {
            name: name.to_string(),
            encoding: VariableEncoding::Raw,
        }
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
            ssn.key_and_iv,
            KeyAndIv::Separate {
                key: KeySource::Env(raw("TAPAS_KEY")),
                iv: IvSource::Random,
            }
        );
        assert_eq!(ssn.encoding, TextEncoding::Base64Wrapped);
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
            ssn.key_and_iv,
            KeyAndIv::Separate {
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
        assert_eq!(ssn.encoding, TextEncoding::Hex);
        assert_eq!(
            ssn.key_and_iv,
            KeyAndIv::Derived(EvpBytesToKey {
                password: "PASSWORD".to_string(),
                digest: EvpDigest::Md5,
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
            ssn.key_and_iv,
            KeyAndIv::Separate {
                key: KeySource::Env(raw("KEY")),
                iv: IvSource::Env(raw("IV")),
            }
        );
        assert_eq!(ssn.variables(), ["KEY", "IV"]);
        Ok(())
    }

    #[test]
    fn a_key_and_an_iv_can_be_encoded_in_their_variables() -> Result<()> {
        let recipe = PER_VALUE_IV
            .replace(
                "key: { env: TAPAS_KEY }",
                "key: { env: KEY, encoding: hex }",
            )
            .replace("iv: random", "iv: { env: IV, encoding: base64 }");
        let config: Config = with_recipe(&recipe).parse()?;
        assert_eq!(
            config.sanitize.encryption["ssn"].key_and_iv,
            KeyAndIv::Separate {
                key: KeySource::Env(Variable {
                    name: "KEY".to_string(),
                    encoding: VariableEncoding::Hex,
                }),
                iv: IvSource::Env(Variable {
                    name: "IV".to_string(),
                    encoding: VariableEncoding::Base64,
                }),
            }
        );
        Ok(())
    }

    #[test]
    fn rejects_a_recipe_that_cannot_work() {
        let cases: [(&str, &str, &str); 19] = [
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
                "key: { env: TAPAS_KEY }",
                "key: { encoding: hex, pbkdf2: { password: { env: P }, salt: { env: S }, \
                 iterations: 1, digest: sha1 } }",
                "`encoding` goes with `env`: a derived key has none",
            ),
            (
                "iv: random",
                "iv: { env: IV, encoding: base32 }",
                "`iv`: unknown variant `base32`, expected one of `raw`, `hex`, `base64`",
            ),
            (
                "iv: random",
                "iv: { env: IV, encodng: hex }",
                "`iv`: unknown field `encodng`, expected `env` or `encoding`",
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
                "\"{column}_iv\": \"{iv}\"",
                "\"{column}_iv\": \"v1\"",
                "each value gets an IV of its own, which no reader can do without: write `{iv}`",
            ),
            (
                "key: { env: TAPAS_KEY }",
                "key: { env: \"\" }",
                "`env` needs the name of a variable",
            ),
            (
                "iv: random",
                "iv: { env: \" \" }",
                "`env` needs the name of a variable",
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
                "unknown field `value`, expected one of `env`, `encoding`, `pbkdf2`",
            ),
            (
                "iv: random",
                "iv: random\nsalt: random",
                "unknown field `salt`",
            ),
            (
                "key: { env: TAPAS_KEY }",
                "key: { env: TAPAS_KEY, encoding: base32 }",
                "unknown variant `base32`, expected one of `raw`, `hex`, `base64`",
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
}
