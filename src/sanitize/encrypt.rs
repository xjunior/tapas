//! Encrypts the value of an `encrypted` rule, as its encryption says. Runs once per rule, when
//! the sanitizer is built: the outcome is a literal like any other. Nothing here decrypts.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Debug, Formatter, Write};
use std::num::NonZeroU32;

use aes::Aes256;
use anyhow::{Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeEncrypt, KeyIvInit};
use md5::{Digest, Md5};
use ring::{aead, hmac, pbkdf2};

use super::Seed;
use crate::config::{
    Cipher, Encryption, EvpBytesToKey, EvpDigest, IvSource, KeyAndIv, KeySource, Part, Pbkdf2,
    Pbkdf2Digest, Replacement, Sanitize, TextEncoding, Variable, VariableEncoding, Written,
};

/// The values of the environment variables that encryptions read, and what to do without one.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secrets {
    values: BTreeMap<String, Vec<u8>>,
    missing: Missing,
}

impl Secrets {
    /// Holds `values`, by variable name, and does `missing` about a variable that isn't among
    /// them.
    #[must_use]
    pub fn new(values: BTreeMap<String, Vec<u8>>, missing: Missing) -> Self {
        Self { values, missing }
    }
}

/// Shows which variables are held, never what they hold.
impl Debug for Secrets {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("variables", &self.values.keys())
            .field("missing", &self.missing)
            .finish()
    }
}

/// What an encryption does when a variable it reads isn't set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Missing {
    /// Fails, naming the variable.
    #[default]
    Refuse,
    /// Writes a placeholder that names the variable where the encrypted value would go, for SQL
    /// that is only read.
    Placeholder,
}

/// The key of each encryption that a rule uses, by the encryption's name.
#[derive(Default)]
pub struct Keys<'a> {
    keyed: BTreeMap<&'a str, Keyed<'a>>,
}

impl<'a> Keys<'a> {
    /// Works out the key of each encryption that a rule of `rules` uses, once each, since
    /// deriving one can take thousands of digests. An encryption no rule uses needs no key.
    ///
    /// # Errors
    ///
    /// Fails when a variable isn't set, unless `secrets` say a placeholder will do, or holds a
    /// key or an IV of the wrong length. The error names the variable, never what it holds.
    pub fn try_new(rules: &'a Sanitize, secrets: &Secrets) -> Result<Self> {
        let mut keyed = BTreeMap::new();
        let all = rules.columns.iter().chain(rules.tables.values().flatten());
        for rule in all {
            let Replacement::Encrypted(encrypted) = &rule.replacement else {
                continue;
            };
            let (name, encryption) = rules.encryption_for(encrypted);
            if keyed.contains_key(name) {
                continue;
            }
            let found = Keyed::try_new(name, encryption, secrets).map_err(|error| {
                anyhow!("{} sanitize.encryption.{name}: {error}", encryption.file)
            })?;
            keyed.insert(name, found);
        }
        Ok(Self { keyed })
    }

    /// Returns the variables an encryption needs that aren't set, each once. A placeholder
    /// that names the variable stands for each value they would encrypt, so the SQL can't run
    /// as written.
    #[must_use]
    pub fn unset_variables(&self) -> BTreeSet<&'a str> {
        self.keyed.values().filter_map(Keyed::unset).collect()
    }

    /// Returns whether no rule uses an encryption, so there is no key.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keyed.is_empty()
    }

    /// Returns the key of the encryption named `name`.
    ///
    /// # Panics
    ///
    /// Panics when no rule uses that encryption, so `try_new` worked out no key for it.
    pub(super) fn of(&self, name: &str) -> &Keyed<'a> {
        self.keyed
            .get(name)
            .expect("every encryption a rule uses has its key worked out")
    }
}

/// An encryption with its key, unless a variable it needs isn't set and a placeholder will do.
/// Not `Debug`, so no message can show a key.
pub(super) enum Keyed<'a> {
    /// The key is known.
    Ready(Sealer<'a>),
    /// A variable isn't set, so a placeholder goes in each column the encryption writes.
    Unset {
        /// The variable.
        variable: &'a str,
        /// How many columns the encryption writes.
        columns: usize,
    },
}

/// An encryption and its key, ready to encrypt values.
pub(super) struct Sealer<'a> {
    name: &'a str,
    encryption: &'a Encryption,
    key: [u8; Cipher::KEY_LEN],
    iv: Iv,
}

/// Where the IV of each value comes from.
enum Iv {
    /// The same bytes for every value.
    Fixed(Vec<u8>),
    /// From the run's seed and the plain value, under the key.
    Seeded,
    /// From the key and the plain value.
    Hmac,
}

/// What a cipher makes of one value.
struct Sealed {
    ciphertext: Vec<u8>,
    iv: Vec<u8>,
    /// Empty when the cipher makes none.
    tag: Vec<u8>,
}

impl<'a> Keyed<'a> {
    /// Works out the key of `encryption`, named `name`, from `secrets`. Fails when a variable
    /// isn't set, unless a placeholder will do, or holds a key or an IV of the wrong length. The
    /// error names the variable, never what it holds, and doesn't say where the encryption is.
    pub(super) fn try_new(
        name: &'a str,
        encryption: &'a Encryption,
        secrets: &Secrets,
    ) -> Result<Self, String> {
        for variable in encryption.variables() {
            if !secrets.values.contains_key(variable) {
                return match secrets.missing {
                    Missing::Refuse => Err(format!("{variable} isn't set")),
                    Missing::Placeholder => Ok(Self::Unset {
                        variable,
                        columns: encryption.write.len(),
                    }),
                };
            }
        }
        let value =
            |variable: &str| -> &[u8] { secrets.values.get(variable).map_or(&[], Vec::as_slice) };
        let cipher = encryption.cipher;
        let (key, iv) = match &encryption.key_and_iv {
            KeyAndIv::Separate { key, iv } => {
                let key = match key {
                    KeySource::Env(variable) => {
                        let held = decoded(variable, value(&variable.name))?;
                        held.as_slice().try_into().map_err(|_| {
                            wrong_length(variable, held.len(), cipher, "a key", Cipher::KEY_LEN)
                        })?
                    }
                    KeySource::Pbkdf2(derived) => {
                        derive_key(derived, value(&derived.password), value(&derived.salt))
                    }
                };
                let iv = match iv {
                    IvSource::Random => Iv::Seeded,
                    IvSource::HmacSha256 => Iv::Hmac,
                    IvSource::Env(variable) => {
                        let held = decoded(variable, value(&variable.name))?;
                        if held.len() != cipher.iv_len() {
                            return Err(wrong_length(
                                variable,
                                held.len(),
                                cipher,
                                "an IV",
                                cipher.iv_len(),
                            ));
                        }
                        Iv::Fixed(held)
                    }
                };
                (key, iv)
            }
            KeyAndIv::Derived(derived) => {
                let (key, iv) =
                    evp_bytes_to_key(derived, value(&derived.password), cipher.iv_len());
                (key, Iv::Fixed(iv))
            }
        };
        Ok(Self::Ready(Sealer {
            name,
            encryption,
            key,
            iv,
        }))
    }

    /// Returns what each column of the encryption's `write` holds for `plain`, in that order.
    pub(super) fn written(&self, plain: &str, seed: Seed) -> Vec<String> {
        match self {
            Self::Ready(sealer) => sealer.written(plain, seed),
            Self::Unset { variable, columns } => {
                vec![format!("<encrypted with {variable}>"); *columns]
            }
        }
    }

    /// Returns the variable that isn't set, when a placeholder stands for the value.
    pub(super) fn unset(&self) -> Option<&'a str> {
        match self {
            Self::Ready(_) => None,
            Self::Unset { variable, .. } => Some(variable),
        }
    }
}

impl Sealer<'_> {
    fn written(&self, plain: &str, seed: Seed) -> Vec<String> {
        let cipher = self.encryption.cipher;
        let iv = match &self.iv {
            Iv::Fixed(iv) => iv.clone(),
            // An HMAC under the encryption's key, so the IV, which anyone with the sample reads,
            // says nothing about the seed that fakes start from too. The label keeps it apart
            // from an `hmac-sha256` IV, and the name from another encryption's with the same key.
            Iv::Seeded => {
                let key = hmac::Key::new(hmac::HMAC_SHA256, &self.key);
                let mut context = hmac::Context::with_key(&key);
                context.update(b"tapas random iv\0");
                context.update(&seed.0.to_le_bytes());
                context.update(self.name.as_bytes());
                context.update(b"\0");
                context.update(plain.as_bytes());
                context.sign().as_ref()[..cipher.iv_len()].to_vec()
            }
            Iv::Hmac => {
                let key = hmac::Key::new(hmac::HMAC_SHA256, &self.key);
                hmac::sign(&key, plain.as_bytes()).as_ref()[..cipher.iv_len()].to_vec()
            }
        };
        let sealed = seal(cipher, &self.key, iv, plain.as_bytes());
        let mut written = Vec::with_capacity(self.encryption.write.len());
        for column in &self.encryption.write {
            let mut text = String::new();
            render(&column.value, &sealed, self.encryption.encoding, &mut text);
            written.push(text);
        }
        written
    }
}

/// Returns the bytes that `text`, what `variable` holds, stands for. The error names the
/// variable, never the text.
fn decoded(variable: &Variable, text: &[u8]) -> Result<Vec<u8>, String> {
    let name = &variable.name;
    match variable.encoding {
        VariableEncoding::Raw => Ok(text.to_vec()),
        VariableEncoding::Hex => {
            let text = text.trim_ascii();
            let digit = |byte: u8| char::from(byte).to_digit(16);
            let mut bytes = Vec::with_capacity(text.len() / 2);
            for pair in text.chunks(2) {
                let &[high, low] = pair else {
                    return Err(format!("{name} isn't hex: it has an odd number of digits"));
                };
                let (Some(high), Some(low)) = (digit(high), digit(low)) else {
                    return Err(format!("{name} isn't hex"));
                };
                // Two hex digits fit a byte.
                bytes.push(u8::try_from(high * 16 + low).expect("at most 255"));
            }
            Ok(bytes)
        }
        VariableEncoding::Base64 => STANDARD
            .decode(text.trim_ascii())
            .map_err(|_| format!("{name} isn't base64")),
    }
}

/// Says that `variable` holds `found` bytes where `cipher` needs `needed` for `what`.
fn wrong_length(
    variable: &Variable,
    found: usize,
    cipher: Cipher,
    what: &str,
    needed: usize,
) -> String {
    let name = &variable.name;
    let decoded = match variable.encoding {
        VariableEncoding::Raw => "",
        VariableEncoding::Hex | VariableEncoding::Base64 => " once decoded",
    };
    format!("{name} holds {found} bytes{decoded}, but {cipher} needs {what} of {needed}")
}

/// Derives a key with PBKDF2-HMAC.
fn derive_key(derived: &Pbkdf2, password: &[u8], salt: &[u8]) -> [u8; Cipher::KEY_LEN] {
    let algorithm = match derived.digest {
        Pbkdf2Digest::Sha1 => pbkdf2::PBKDF2_HMAC_SHA1,
        Pbkdf2Digest::Sha256 => pbkdf2::PBKDF2_HMAC_SHA256,
    };
    let mut key = [0; Cipher::KEY_LEN];
    pbkdf2::derive(algorithm, derived.iterations, salt, password, &mut key);
    key
}

/// Derives a key and an IV of `iv_len` bytes from one password, as OpenSSL's `EVP_BytesToKey`
/// does with no salt: each block is the digest of the block before it and the password,
/// digested `iterations` times over.
fn evp_bytes_to_key(
    derived: &EvpBytesToKey,
    password: &[u8],
    iv_len: usize,
) -> ([u8; Cipher::KEY_LEN], Vec<u8>) {
    let iterations: NonZeroU32 = derived.iterations;
    let digest = |parts: [&[u8]; 2]| -> Vec<u8> {
        match derived.digest {
            EvpDigest::Md5 => {
                let mut digest = Md5::new();
                for part in parts {
                    digest.update(part);
                }
                digest.finalize().to_vec()
            }
        }
    };
    let mut made: Vec<u8> = Vec::with_capacity(Cipher::KEY_LEN + iv_len + 16);
    let mut block: Vec<u8> = Vec::new();
    while made.len() < Cipher::KEY_LEN + iv_len {
        block = digest([&block, password]);
        for _ in 1..iterations.get() {
            block = digest([&block, &[]]);
        }
        made.extend_from_slice(&block);
    }
    let mut key = [0; Cipher::KEY_LEN];
    key.copy_from_slice(&made[..Cipher::KEY_LEN]);
    (
        key,
        made[Cipher::KEY_LEN..Cipher::KEY_LEN + iv_len].to_vec(),
    )
}

/// Encrypts `plain` with `cipher`.
///
/// # Panics
///
/// Panics when `iv` isn't as long as the cipher's IV, which `Keyed::try_new` checks.
fn seal(cipher: Cipher, key: &[u8; Cipher::KEY_LEN], iv: Vec<u8>, plain: &[u8]) -> Sealed {
    match cipher {
        Cipher::Aes256Gcm => {
            let key = aead::UnboundKey::new(&aead::AES_256_GCM, key)
                .expect("the key is as long as AES-256 needs");
            let nonce = aead::Nonce::try_assume_unique_for_key(&iv)
                .expect("the IV is as long as GCM needs");
            let mut ciphertext = plain.to_vec();
            let tag = aead::LessSafeKey::new(key)
                .seal_in_place_separate_tag(nonce, aead::Aad::empty(), &mut ciphertext)
                .expect("a value is far shorter than GCM's limit");
            Sealed {
                ciphertext,
                iv,
                tag: tag.as_ref().to_vec(),
            }
        }
        Cipher::Aes256Cbc => {
            let block: &[u8; 16] = iv
                .as_slice()
                .try_into()
                .expect("the IV is as long as an AES block");
            let ciphertext = cbc::Encryptor::<Aes256>::new(key.into(), block.into())
                .encrypt_padded_vec::<Pkcs7>(plain);
            Sealed {
                ciphertext,
                iv,
                tag: Vec::new(),
            }
        }
    }
}

/// Appends what `written` holds for `sealed` to `out`.
fn render(written: &Written, sealed: &Sealed, encoding: TextEncoding, out: &mut String) {
    match written {
        Written::Text(parts) => {
            for part in parts {
                match part {
                    Part::Text(text) => out.push_str(text),
                    Part::Ciphertext => encode(encoding, &sealed.ciphertext, out),
                    Part::Iv => encode(encoding, &sealed.iv, out),
                    Part::Tag => encode(encoding, &sealed.tag, out),
                    Part::CiphertextAndTag => {
                        let mut both = sealed.ciphertext.clone();
                        both.extend_from_slice(&sealed.tag);
                        encode(encoding, &both, out);
                    }
                }
            }
        }
        Written::Object(entries) => {
            out.push('{');
            for (index, (key, value)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                push_json_string(out, key);
                out.push(':');
                match value {
                    Written::Text(_) => {
                        let mut text = String::new();
                        render(value, sealed, encoding, &mut text);
                        push_json_string(out, &text);
                    }
                    Written::Object(_) => render(value, sealed, encoding, out),
                }
            }
            out.push('}');
        }
    }
}

/// Appends `bytes` to `out` as `encoding` writes them.
fn encode(encoding: TextEncoding, bytes: &[u8], out: &mut String) {
    match encoding {
        TextEncoding::Base64 => STANDARD.encode_string(bytes, out),
        TextEncoding::Base64Wrapped => {
            let encoded = STANDARD.encode(bytes);
            // Base64 is ASCII, so any byte offset is between characters.
            let mut rest = encoded.as_str();
            while !rest.is_empty() {
                let (line, after) = rest.split_at(rest.len().min(60));
                out.push_str(line);
                out.push('\n');
                rest = after;
            }
        }
        TextEncoding::Hex => {
            for byte in bytes {
                // Writing to a `String` can't fail.
                let _ = write!(out, "{byte:02x}");
            }
        }
    }
}

/// Appends `text` to `out` as a JSON string.
fn push_json_string(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if u32::from(control) < 0x20 => {
                // Writing to a `String` can't fail.
                let _ = write!(out, "\\u{:04x}", u32::from(control));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    //! Each recipe of `docs/sanitization.md` is pinned to a vector made outside tapas, by the
    //! library the recipe is for, with throwaway keys.

    use anyhow::Result;

    use super::*;
    use crate::config::Config;

    /// The encryption a config with this `recipe` defines.
    fn encryption(recipe: &str) -> Result<Encryption> {
        let recipe = recipe.trim_matches('\n').replace('\n', "\n      ");
        let yaml = format!(
            "samplers:\n  - table: users\n    limit: all\nsanitize:\n  encryption:\n    pii:\n      \
             {recipe}\n"
        );
        let mut config: Config = yaml.parse()?;
        Ok(config
            .sanitize
            .encryption
            .remove("pii")
            .expect("the encryption"))
    }

    /// Variables and what they hold.
    type Values<'a> = [(&'a str, &'a [u8])];

    fn secrets(values: &Values<'_>, missing: Missing) -> Secrets {
        let values = values
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_vec()))
            .collect();
        Secrets::new(values, missing)
    }

    fn seed() -> Seed {
        "test".parse().expect("a seed")
    }

    /// What `recipe` writes for `plain` with the variables `values`.
    fn written(recipe: &str, values: &Values<'_>, plain: &str) -> Result<Vec<String>> {
        let encryption = encryption(recipe)?;
        let keyed = Keyed::try_new("pii", &encryption, &secrets(values, Missing::Refuse))
            .map_err(anyhow::Error::msg)?;
        Ok(keyed.written(plain, seed()))
    }

    const IV_COLUMN: &str = r#"
cipher: aes-256-gcm
key: { env: KEY }
iv: random
encoding: base64_wrapped
write:
  "{column}": "{ciphertext+tag}"
  "{column}_iv": "{iv}"
"#;

    const JSON: &str = r#"
cipher: aes-256-gcm
key:
  pbkdf2:
    password: { env: PASSWORD }
    salt: { env: SALT }
    iterations: 65536
    digest: sha256
iv: random
encoding: base64
write:
  "{column}":
    p: "{ciphertext}"
    h:
      iv: "{iv}"
      at: "{tag}"
"#;

    const ONE_PASSWORD: &str = r#"
cipher: aes-256-cbc
key_and_iv:
  evp_bytes_to_key: { password: { env: PASSWORD }, digest: md5, iterations: 2048 }
encoding: base64_wrapped
write:
  "{column}": "{ciphertext}"
"#;

    const FIXED_IV: &str = r#"
cipher: aes-256-cbc
key: { env: KEY }
iv: { env: IV }
encoding: base64_wrapped
write:
  "{column}": "{ciphertext}"
"#;

    const SALT: (&str, &[u8]) = ("SALT", b"key-derivation-salt-for-tests");

    #[test]
    fn writes_the_ciphertext_with_its_tag_and_the_iv_in_a_column_of_its_own() -> Result<()> {
        // The IV the vector was made with, in place of one from the seed.
        let recipe = IV_COLUMN.replace("iv: random", "iv: { env: IV }");
        let values: [(&str, &[u8]); 2] = [
            ("KEY", b"0123456789abcdef0123456789abcdef"),
            ("IV", b"abcdefghijkl"),
        ];
        let plain = "123-45-6789 is a long enough value to wrap the base64 output past sixty chars";
        assert_eq!(
            written(&recipe, &values, plain)?,
            [
                "WP76kv/QQOVUJMsxY+p4Xnxd1HHeoAo1cctZ9PIqr4YZrYCIQXSF0SsKsNRm\n\
                 9qe//ybZgo9+GY6qjzo5jN3pNrjT+qSChB9tZjFiGlqGND8iUrhQFFMDMBY4\n\
                 x0PV\n",
                "YWJjZGVmZ2hpamts\n",
            ]
        );
        Ok(())
    }

    #[test]
    fn writes_a_json_object_under_a_key_derived_from_a_password() -> Result<()> {
        // The IV the vector was made with, in place of one from the seed.
        let iv = STANDARD.decode("5o2MUY4Z9ZeJedfs")?;
        let recipe = JSON.replace("iv: random", "iv: { env: IV }");
        let values: [(&str, &[u8]); 3] =
            [("PASSWORD", b"primary-key-for-tests"), SALT, ("IV", &iv)];
        assert_eq!(
            written(&recipe, &values, "Plain Value")?,
            [
                r#"{"p":"JL3pUvZLCMPsZHY=","h":{"iv":"5o2MUY4Z9ZeJedfs","at":"bGSARQp/XuYZ2Jfj/n+1yw=="}}"#
            ]
        );

        let iv = STANDARD.decode("Xdp5SUb3BYFlSHkf")?;
        let values: [(&str, &[u8]); 3] =
            [("PASSWORD", b"primary-key-for-tests"), SALT, ("IV", &iv)];
        assert_eq!(
            written(
                &recipe.replace("digest: sha256", "digest: sha1"),
                &values,
                "Plain Value"
            )?,
            [
                r#"{"p":"00pHUtX+GuRCjN8=","h":{"iv":"Xdp5SUb3BYFlSHkf","at":"J3X5SLlISPO/ABj7/8GMCQ=="}}"#
            ]
        );
        Ok(())
    }

    #[test]
    fn an_hmac_iv_encrypts_a_value_to_the_same_bytes_every_time() -> Result<()> {
        let recipe = JSON.replace("iv: random", "iv: hmac-sha256");
        let values: [(&str, &[u8]); 2] = [("PASSWORD", b"deterministic-key-for-tests"), SALT];
        assert_eq!(
            written(&recipe, &values, "Plain Value")?,
            [
                r#"{"p":"QH4fiSyx71poE7c=","h":{"iv":"rEkXMqIbpujzyru6","at":"N65ZVQNkewdnKTYaGypKOQ=="}}"#
            ]
        );
        assert_eq!(
            written(&recipe, &values, "café ☕")?,
            [
                r#"{"p":"SX9c00ka00F2","h":{"iv":"8ylk5jT2o1hAa6Bq","at":"n7TqTqUZiANN5ZTWx3uyKA=="}}"#
            ]
        );
        assert_eq!(
            written(
                &recipe.replace("digest: sha256", "digest: sha1"),
                &values,
                "Plain Value"
            )?,
            [
                r#"{"p":"u8ofUGLaNZA0RYs=","h":{"iv":"ZTpNSH2xjPFvJE87","at":"zqinPn+URU0BsOIBQQMx/w=="}}"#
            ]
        );
        Ok(())
    }

    #[test]
    fn one_password_makes_the_key_and_the_iv_of_a_cbc_value() -> Result<()> {
        let values: [(&str, &[u8]); 1] = [("PASSWORD", b"test-key-not-a-secret")];
        assert_eq!(
            written(ONE_PASSWORD, &values, "111111111")?,
            ["faVrwevJZy+wvqB8MPErhw==\n"]
        );
        Ok(())
    }

    #[test]
    fn a_cbc_value_takes_its_key_and_iv_from_two_variables() -> Result<()> {
        let values: [(&str, &[u8]); 2] = [("KEY", &[b'k'; 32]), ("IV", &[b'i'; 16])];
        assert_eq!(
            written(FIXED_IV, &values, "111111111")?,
            ["h+t84ZqFCg/zCFxeP0r6+w==\n"]
        );
        let hex = FIXED_IV.replace("base64_wrapped", "hex");
        assert_eq!(
            written(&hex, &values, "111111111")?,
            ["87eb7ce19a850a0ff3085c5e3f4afafb"]
        );
        Ok(())
    }

    #[test]
    fn a_key_and_an_iv_can_be_given_as_hex_or_base64() -> Result<()> {
        // The key and IV of the vector above, encoded.
        let encoded = FIXED_IV
            .replace("key: { env: KEY }", "key: { env: KEY, encoding: hex }")
            .replace("iv: { env: IV }", "iv: { env: IV, encoding: base64 }");
        let key = "6B".repeat(32);
        let values: [(&str, &[u8]); 2] = [
            ("KEY", key.as_bytes()),
            ("IV", b"aWlpaWlpaWlpaWlpaWlpaQ==\n"),
        ];
        assert_eq!(
            written(&encoded, &values, "111111111")?,
            ["h+t84ZqFCg/zCFxeP0r6+w==\n"]
        );

        let secret: &[u8] = b"not-hex-and-must-not-be-shown!!!";
        let cases: [(&Values<'_>, &str); 4] = [
            (&[("KEY", secret), ("IV", b"aWlp")], "KEY isn't hex"),
            (
                &[("KEY", b"6b6"), ("IV", b"aWlp")],
                "KEY isn't hex: it has an odd number of digits",
            ),
            (
                &[("KEY", b"6b6b"), ("IV", b"aWlp")],
                "KEY holds 2 bytes once decoded, but aes-256-cbc needs a key of 32",
            ),
            (
                &[("KEY", key.as_bytes()), ("IV", b"***")],
                "IV isn't base64",
            ),
        ];
        let encryption = encryption(&encoded)?;
        for (values, expected) in cases {
            let error = Keyed::try_new("pii", &encryption, &secrets(values, Missing::Refuse))
                .err()
                .expect(expected);
            assert_eq!(error, expected);
        }
        Ok(())
    }

    #[test]
    fn a_random_iv_comes_from_the_key_the_seed_and_the_value() -> Result<()> {
        let encryption = encryption(IV_COLUMN)?;
        let values = secrets(&[("KEY", &[b'k'; 32])], Missing::Refuse);
        let keyed = Keyed::try_new("pii", &encryption, &values).map_err(anyhow::Error::msg)?;
        let other_seed: Seed = "other".parse().map_err(anyhow::Error::msg)?;
        let first = keyed.written("a", seed());
        assert_eq!(first, keyed.written("a", seed()), "the same seed and value");
        assert_ne!(first[1], keyed.written("b", seed())[1], "another value");
        assert_ne!(first[1], keyed.written("a", other_seed)[1], "another seed");
        let other_name = Keyed::try_new("ssn", &encryption, &values).map_err(anyhow::Error::msg)?;
        assert_ne!(first[1], other_name.written("a", seed())[1], "another name");
        let other_key = secrets(&[("KEY", &[b'j'; 32])], Missing::Refuse);
        let other_key =
            Keyed::try_new("pii", &encryption, &other_key).map_err(anyhow::Error::msg)?;
        assert_ne!(first[1], other_key.written("a", seed())[1], "another key");
        let deterministic = self::encryption(&IV_COLUMN.replace("iv: random", "iv: hmac-sha256"))?;
        let deterministic =
            Keyed::try_new("pii", &deterministic, &values).map_err(anyhow::Error::msg)?;
        assert_ne!(
            first[1],
            deterministic.written("a", seed())[1],
            "not the IV `hmac-sha256` makes"
        );
        assert_eq!(STANDARD.decode(first[1].trim_end())?.len(), 12);
        Ok(())
    }

    #[test]
    fn names_the_variable_that_is_unset_or_of_the_wrong_length() -> Result<()> {
        let secret: &[u8] = b"a-secret-that-must-not-be-shown";
        let cases: [(&str, &Values<'_>, &str); 5] = [
            (IV_COLUMN, &[], "KEY isn't set"),
            (
                IV_COLUMN,
                &[("KEY", secret)],
                "KEY holds 31 bytes, but aes-256-gcm needs a key of 32",
            ),
            (FIXED_IV, &[("KEY", &[b'k'; 32])], "IV isn't set"),
            (
                FIXED_IV,
                &[("KEY", &[b'k'; 32]), ("IV", secret)],
                "IV holds 31 bytes, but aes-256-cbc needs an IV of 16",
            ),
            (JSON, &[("PASSWORD", secret)], "SALT isn't set"),
        ];
        for (recipe, values, expected) in cases {
            let encryption = encryption(recipe)?;
            let error = Keyed::try_new("pii", &encryption, &secrets(values, Missing::Refuse))
                .err()
                .expect(expected);
            assert_eq!(error, expected);
        }
        Ok(())
    }

    #[test]
    fn a_placeholder_stands_for_a_value_whose_variable_is_unset() -> Result<()> {
        let encryption = encryption(IV_COLUMN)?;
        let keyed = Keyed::try_new("pii", &encryption, &secrets(&[], Missing::Placeholder))
            .map_err(anyhow::Error::msg)?;
        assert_eq!(keyed.unset(), Some("KEY"));
        assert_eq!(
            keyed.written("a", seed()),
            ["<encrypted with KEY>", "<encrypted with KEY>"]
        );
        let wrong = secrets(&[("KEY", b"short")], Missing::Placeholder);
        assert_eq!(
            Keyed::try_new("pii", &encryption, &wrong).err(),
            Some("KEY holds 5 bytes, but aes-256-gcm needs a key of 32".to_string()),
            "a key that is set is still checked"
        );
        Ok(())
    }

    #[test]
    fn a_json_string_escapes_what_json_cannot_hold() {
        let mut out = String::new();
        push_json_string(&mut out, "a\"b\\c\nd\u{1}é");
        assert_eq!(out, r#""a\"b\\c\nd\u0001é""#);
    }
}
