//! Encrypted columns: a rule's plain value lands encrypted, readable with the keys the
//! environment holds, whichever way the rules are applied.

use std::process::Output;
use std::{env, fs, process};

use anyhow::{Context, Result, anyhow, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::aead;

use super::{Database, finish, tapas_command};

/// `encrypted_blob` holds bytes, where the other columns hold text.
fn schema<D: Database>() -> String {
    format!(
        "CREATE TABLE identifications (id INT PRIMARY KEY, encrypted_number VARCHAR(255), \
         encrypted_number_iv VARCHAR(40), encrypted_legacy VARCHAR(255), encrypted_blob {});",
        D::BINARY
    )
}

// Row 1 is full, row 2 holds no values and row 3 empty ones.
fn seed<D: Database>() -> String {
    format!(
        "INSERT INTO identifications VALUES (1, 'original', 'original', 'original', {}), \
         (2, NULL, NULL, NULL, NULL), (3, '', '', '', {});",
        D::bytes("'original'"),
        D::bytes("''")
    )
}

const PASSWORD: &str = "TAPAS_TEST_ENCRYPTION_PASSWORD";
const KEY: &str = "TAPAS_TEST_ENCRYPTION_KEY";
const KEY_BYTES: &[u8; 32] = b"0123456789abcdef0123456789abcdef";

/// What the `legacy` encryption makes of `111111111` under the password `test-key-not-a-secret`,
/// as made outside tapas.
const LEGACY: &str = "faVrwevJZy+wvqB8MPErhw==\n";

/// The same bytes in hexadecimal, as `legacy_hex` writes them.
const LEGACY_HEX: &str = "7da56bc1ebc9672fb0bea07c30f12b87";

// The glob covers the IV column too, which belongs to the rule on `encrypted_number`.
const CONFIG: &str = r#"
samplers:
  - table: identifications
    limit: all
sanitize:
  encryption:
    legacy:
      cipher: aes-256-cbc
      key_and_iv:
        evp_bytes_to_key: { password: { env: TAPAS_TEST_ENCRYPTION_PASSWORD }, digest: md5, iterations: 2048 }
      encoding: base64_wrapped
      write:
        "{column}": "{ciphertext}"
    legacy_hex:
      cipher: aes-256-cbc
      key_and_iv:
        evp_bytes_to_key: { password: { env: TAPAS_TEST_ENCRYPTION_PASSWORD }, digest: md5, iterations: 2048 }
      encoding: hex
      write:
        "{column}": "{ciphertext}"
    with_iv:
      cipher: aes-256-gcm
      key: { env: TAPAS_TEST_ENCRYPTION_KEY }
      iv: random
      encoding: base64_wrapped
      write:
        "{column}": "{ciphertext+tag}"
        "{column}_iv": "{iv}"
  columns:
    "*encrypted*": null
  tables:
    identifications:
      encrypted_number: { encrypted: "Plain Value", using: with_iv }
      encrypted_legacy: { encrypted: "111111111", using: legacy }
      encrypted_blob: { encrypted: "111111111", using: legacy_hex }
"#;

/// Writes the config where a command can read it, and returns its path.
fn config(name: &str) -> Result<String> {
    let path = env::temp_dir().join(format!("tapas-{name}-{}.yml", process::id()));
    fs::write(&path, CONFIG)?;
    Ok(path.display().to_string())
}

/// Runs `tapas` with `args`, and with the keys in its environment when `keys` says so.
fn tapas(args: &[&str], keys: bool) -> Result<Output> {
    let mut command = tapas_command();
    command.args(args).env_remove(PASSWORD).env_remove(KEY);
    if keys {
        command
            .env(PASSWORD, "test-key-not-a-secret")
            .env(KEY, String::from_utf8_lossy(KEY_BYTES).as_ref());
    }
    command.output().context("running tapas")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Decrypts what the `with_iv` encryption wrote in the two columns.
fn decrypt(value: &str, iv: &str) -> Result<String> {
    let unwrap = |text: &str| STANDARD.decode(text.replace('\n', ""));
    let mut sealed = unwrap(value)?;
    let nonce = aead::Nonce::try_assume_unique_for_key(&unwrap(iv)?)
        .map_err(|_| anyhow!("the IV isn't 12 bytes: {iv:?}"))?;
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, KEY_BYTES)
        .map_err(|_| anyhow!("the key isn't 32 bytes"))?;
    let plain = aead::LessSafeKey::new(key)
        .open_in_place(nonce, aead::Aad::empty(), &mut sealed)
        .map_err(|_| anyhow!("{value:?} doesn't decrypt with the key and {iv:?}"))?;
    Ok(String::from_utf8(plain.to_vec())?)
}

/// Checks the rows of `database` once sanitized: row 1 holds the encrypted values, and the NULL
/// and empty ones of rows 2 and 3 stay.
async fn check_sanitized<D: Database>(database: &mut D) -> Result<()> {
    let rows = database
        .rows(
            "SELECT encrypted_number, encrypted_number_iv, encrypted_legacy \
             FROM identifications ORDER BY id",
        )
        .await?;
    let full: Vec<&str> = rows[0]
        .iter()
        .map(|value| value.as_deref().unwrap_or("NULL"))
        .collect();
    assert_eq!(full[2], LEGACY, "what the password's key and IV make");
    assert_eq!(decrypt(full[0], full[1])?, "Plain Value", "{full:?}");
    assert_eq!(rows[1], [None, None, None], "NULL stays");
    let empty = Some(String::new());
    assert_eq!(
        rows[2],
        [empty.clone(), empty.clone(), empty],
        "empty stays"
    );

    // A binary column takes the text's bytes, and keeps its gaps too.
    let blobs = database
        .rows(&format!(
            "SELECT CASE WHEN encrypted_blob IS NULL THEN 'null' \
             WHEN encrypted_blob = {} THEN 'empty' \
             WHEN encrypted_blob = {} THEN 'encrypted' ELSE 'other' END \
             FROM identifications ORDER BY id",
            D::bytes("''"),
            D::bytes(&format!("'{LEGACY_HEX}'"))
        ))
        .await?;
    let blobs: Vec<&str> = blobs
        .iter()
        .map(|row| row[0].as_deref().unwrap_or_default())
        .collect();
    assert_eq!(blobs, ["encrypted", "null", "empty"]);
    Ok(())
}

pub async fn a_run_writes_values_the_keys_decrypt<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let name = "encrypted_run";
    let mut source = D::create(&base, &format!("tapas_{name}_source"), &schema::<D>()).await?;
    source.execute(&seed::<D>()).await?;
    let mut target = D::create(&base, &format!("tapas_{name}_target"), &schema::<D>()).await?;
    let config = config(name)?;
    let source_url = format!("{base}/tapas_{name}_source");
    let target_url = format!("{base}/tapas_{name}_target");
    let args = [
        config.as_str(),
        "--source",
        &source_url,
        "--target",
        &target_url,
    ];

    let refused = tapas(&args, false)?;
    ensure!(
        !refused.status.success(),
        "a run without the keys must fail"
    );
    let said = stderr(&refused);
    assert!(
        said.contains(&format!("sanitize.encryption.with_iv: {KEY} isn't set")),
        "{said}"
    );
    assert_eq!(
        target.count("identifications").await?,
        0,
        "nothing is written"
    );

    let ran = tapas(&args, true)?;
    ensure!(ran.status.success(), "{}", stderr(&ran));
    fs::remove_file(&config)?;
    check_sanitized(&mut target).await?;
    finish::<D>(&base, name).await
}

pub async fn sanitize_in_place_writes_values_the_keys_decrypt<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let name = "tapas_encrypted_place";
    let mut database = D::create(&base, name, &schema::<D>()).await?;
    database.execute(&seed::<D>()).await?;
    let config = config(name)?;
    let url = format!("{base}/{name}");

    // The SQL can be read where the keys aren't: a placeholder stands for each value.
    let printed = tapas(&["sanitize", &config, "--target", &url, "--dry-run"], false)?;
    ensure!(printed.status.success(), "{}", stderr(&printed));
    let script = String::from_utf8_lossy(&printed.stdout);
    assert!(
        script.contains(&format!("'<encrypted with {PASSWORD}>'")),
        "{script}"
    );
    let said = stderr(&printed);
    assert!(
        said.contains(&format!(
            "warning: {KEY} isn't set: `<encrypted with {KEY}>` stands for each value it \
             encrypts, so this SQL can't run as written"
        )),
        "{said}"
    );

    let apply = [
        "sanitize", &config, "--target", &url, "--yes", "--secret", "s3cret",
    ];
    let refused = tapas(&apply, false)?;
    ensure!(
        !refused.status.success(),
        "a sanitize without the keys must fail"
    );
    let said = stderr(&refused);
    assert!(
        said.contains(&format!("sanitize.encryption.with_iv: {KEY} isn't set")),
        "{said}"
    );

    let done = tapas(&apply, true)?;
    ensure!(done.status.success(), "{}", stderr(&done));
    fs::remove_file(&config)?;
    check_sanitized(&mut database).await?;
    D::drop_database(&base, name).await
}
