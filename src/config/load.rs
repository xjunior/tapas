//! Loading the config files: finding them, reading each, and merging what they hold.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail};

use super::encryption::Encryption;
use super::file::File;
use super::rules::Sanitize;
use super::sampler::Sampler;

/// Every sampler and sanitize rule of one or more config files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    /// The samplers, in the order the files list them.
    pub samplers: Vec<Sampler>,
    /// What to write in place of sensitive values.
    pub sanitize: Sanitize,
    /// Whether to follow the source's foreign keys, when a file says. Without one, tapas does.
    pub foreign_keys: Option<bool>,
}

impl Config {
    /// Loads and merges every file the paths or glob patterns name. A pattern must match at least
    /// one file; a file named twice is loaded once. Fails when no file has a sampler.
    pub fn load(patterns: &[String]) -> Result<Self> {
        let (merged, files) = Self::load_files(patterns)?;
        if merged.samplers.is_empty() {
            let files = files.join(", ");
            if merged.sanitize.is_empty() {
                bail!("no samplers defined in {files}: add a `samplers:` list");
            }
            bail!(
                "no samplers defined in {files}: add a `samplers:` list; a file with only \
                 `sanitize:` rules is for `tapas sanitize`"
            );
        }
        Ok(merged)
    }

    /// Like [`Config::load`], for sanitizing in place: a config with no sampler is fine, since
    /// that reads only the rules, but one with no sanitize rule fails.
    pub fn load_rules(patterns: &[String]) -> Result<Self> {
        let (merged, files) = Self::load_files(patterns)?;
        if merged.sanitize.is_empty() {
            bail!(
                "no sanitize rules in {}: add a `sanitize:` section",
                files.join(", ")
            );
        }
        Ok(merged)
    }

    /// Loads and merges the files `patterns` name, and returns them with their paths.
    fn load_files(patterns: &[String]) -> Result<(Self, Vec<String>)> {
        let mut merged = Self::default();
        let mut files = Vec::new();
        // The file that set `foreign_keys` first, so a file that disagrees can name it.
        let mut foreign_keys_file: Option<String> = None;
        for path in expand(patterns)? {
            let text =
                fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            if is_blank(&text) {
                bail!(
                    "{} is empty: add `samplers:` or `sanitize:`, or leave it out",
                    path.display()
                );
            }
            files.push(path.display().to_string());
            let config = Self::parse_named(&text, &path.display().to_string())
                .with_context(|| format!("parsing {}", path.display()))?;
            merged.samplers.extend(config.samplers);
            merged.sanitize.merge(config.sanitize)?;
            if let Some(follow) = config.foreign_keys {
                match (merged.foreign_keys, &foreign_keys_file) {
                    (Some(seen), Some(file)) if seen != follow => bail!(
                        "foreign_keys is {seen} in {file} and {follow} in {}",
                        path.display()
                    ),
                    (Some(_), Some(_)) => {}
                    (_, _) => {
                        merged.foreign_keys = Some(follow);
                        foreign_keys_file = Some(path.display().to_string());
                    }
                }
            }
        }
        merged.sanitize.check_encryptions()?;
        Ok((merged, files))
    }

    fn parse_named(text: &str, name: &str) -> Result<Self> {
        let file: File = serde_yaml_ng::from_str(text).map_err(|error| {
            if error.to_string().contains("unknown field `time_column`") {
                anyhow!("time_column moved into limit; write `limit: {{ since: created_at }}`")
            } else {
                error.into()
            }
        })?;
        let mut samplers = file.samplers;
        for (index, sampler) in samplers.iter_mut().enumerate() {
            sampler.origin = format!("{name} sampler #{} ({})", index + 1, sampler.table);
            sampler.check_reach()?;
            sampler.check_batch_rows()?;
        }
        let mut encryption = BTreeMap::new();
        for (key, recipe) in file.sanitize.encryption {
            let recipe = Encryption::try_new(recipe, name)
                .map_err(|error| anyhow!("{name} sanitize.encryption.{key}: {error}"))?;
            encryption.insert(key, recipe);
        }
        let sanitize = Sanitize {
            encryption,
            columns: file.sanitize.columns.into_rules(name),
            tables: file
                .sanitize
                .tables
                .into_iter()
                .map(|(table, rules)| (table, rules.into_rules(name)))
                .collect(),
        };
        Ok(Self {
            samplers,
            sanitize,
            foreign_keys: file.foreign_keys,
        })
    }
}

// Parses one config on its own; its samplers' origins say `config`.
impl FromStr for Config {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let config = Self::parse_named(text, "config")?;
        config.sanitize.check_encryptions()?;
        if config.samplers.is_empty() {
            bail!("no samplers defined");
        }
        Ok(config)
    }
}

/// Returns whether a config file's `text` holds nothing but blank lines and comments.
fn is_blank(text: &str) -> bool {
    text.lines().all(|line| {
        let line = line.trim();
        line.is_empty() || line.starts_with('#')
    })
}

fn expand(patterns: &[String]) -> Result<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for pattern in patterns {
        if !pattern.contains(['*', '?', '[']) {
            paths.push(PathBuf::from(pattern));
            continue;
        }
        let matches = glob::glob(pattern)
            .with_context(|| format!("bad glob pattern {pattern}"))?
            .collect::<Result<Vec<PathBuf>, _>>()?;
        if matches.is_empty() {
            bail!("{pattern} matches no files");
        }
        paths.extend(matches);
    }
    let mut seen = HashSet::new();
    paths.retain(|path| seen.insert(path.canonicalize().unwrap_or_else(|_| path.clone())));
    Ok(paths)
}
