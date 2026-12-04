//! The deprecated `--plan` and `--validate`, which became `tapas plan` and `tapas validate`.
//!
//! They stay for one release so a script that runs `tapas tapas.yml --validate --strict` keeps
//! working. Everything about them is here, bar `RunArgs`' `legacy` field and the `plan` and
//! `validate` names in the `mut_arg`, `output` and `tui` attributes next to it.

use anyhow::{Result, bail};
use clap::Args as ClapArgs;

use crate::cli::{Command, PlanArgs, RunArgs, ValidateArgs};

/// The old mode flags, hidden from `--help`. Old modes accepted every option of a run and ignored
/// the ones they didn't use, so they are parsed as a run's options and then become the subcommand.
#[derive(Debug, ClapArgs)]
pub struct Modes {
    #[arg(long, hide = true, conflicts_with = "validate")]
    plan: bool,

    #[arg(long, hide = true)]
    validate: bool,

    #[arg(long, hide = true)]
    explain: bool,

    #[arg(long, hide = true)]
    strict: bool,
}

/// The warning `--plan` prints on stderr.
const PLAN_WARNING: &str = "warning: --plan is deprecated and will be removed in the next release; use `tapas plan` \
     instead";

/// The warning `--validate` prints on stderr.
const VALIDATE_WARNING: &str = "warning: --validate is deprecated and will be removed in the next release; use `tapas \
     validate` instead";

/// What a parsed `run` turns into.
#[derive(Debug)]
pub struct Redirected {
    /// The subcommand to execute: the `run` itself, or the `plan` or `validate` it stood for.
    pub command: Command,
    /// The warning to print before anything else, when an old flag chose the subcommand.
    pub warning: Option<&'static str>,
}

/// Turns a `run` that carries `--plan` or `--validate` into that subcommand, with the warning to
/// print. Any other `run` is returned as it is.
///
/// # Errors
///
/// Fails when `--explain` comes without `--plan`, or `--strict` without `--validate`: the options
/// of a mode that wasn't asked for.
pub fn redirect(run: RunArgs) -> Result<Redirected> {
    if run.legacy.strict && !run.legacy.validate {
        bail!("--strict needs --validate; it has nothing to fail otherwise");
    }
    if run.legacy.explain && !run.legacy.plan {
        bail!("--explain needs --plan; it adds to the plan's output, and a run doesn't use it");
    }
    Ok(match (run.legacy.plan, run.legacy.validate) {
        (true, _) => Redirected {
            warning: Some(PLAN_WARNING),
            command: Command::Plan(PlanArgs {
                explain: run.legacy.explain,
                shared: run.shared,
                pool: run.pool,
            }),
        },
        (false, true) => Redirected {
            warning: Some(VALIDATE_WARNING),
            command: Command::Validate(ValidateArgs {
                strict: run.legacy.strict,
                shared: run.shared,
            }),
        },
        (false, false) => Redirected {
            warning: None,
            command: Command::Run(run),
        },
    })
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::*;
    use crate::cli::Cli;

    fn redirected(args: &[&str]) -> Result<Redirected> {
        let Command::Run(run) =
            Cli::try_from_args(["tapas"].into_iter().chain(args.iter().copied()))?.command
        else {
            panic!("{args:?} is a run");
        };
        redirect(run)
    }

    #[test]
    fn the_warnings_name_the_replacement() {
        assert_eq!(
            PLAN_WARNING,
            "warning: --plan is deprecated and will be removed in the next release; use `tapas \
             plan` instead"
        );
        assert_eq!(
            VALIDATE_WARNING,
            "warning: --validate is deprecated and will be removed in the next release; use \
             `tapas validate` instead"
        );
    }

    #[test]
    fn plan_becomes_the_plan_subcommand_with_its_options() -> Result<()> {
        let plan = redirected(&["t.yml", "--plan", "--explain", "--connections", "3"])?;
        assert_eq!(plan.warning, Some(PLAN_WARNING));
        let Command::Plan(plan) = plan.command else {
            panic!("--plan is a plan");
        };
        assert!(plan.explain);
        assert_eq!(plan.pool.connections, 3);
        assert_eq!(plan.shared.configs, ["t.yml"]);
        Ok(())
    }

    #[test]
    fn validate_becomes_the_validate_subcommand_with_its_options() -> Result<()> {
        let validate = redirected(&["t.yml", "--validate", "--strict", "--since", "ever"])?;
        assert_eq!(validate.warning, Some(VALIDATE_WARNING));
        let Command::Validate(validate) = validate.command else {
            panic!("--validate is a validate");
        };
        assert!(validate.strict);
        assert!(validate.shared.since.is_some());
        Ok(())
    }

    #[test]
    fn a_run_stays_a_run_without_a_warning() -> Result<()> {
        let run = redirected(&["t.yml", "--source", "x", "-o", "x.sql"])?;
        assert_eq!(run.warning, None);
        assert!(matches!(run.command, Command::Run(_)));
        Ok(())
    }

    #[test]
    fn the_old_modes_take_the_options_of_a_run_and_ignore_them() -> Result<()> {
        for mode in ["--plan", "--validate"] {
            let args = [
                "t.yml",
                mode,
                "-o",
                "x.sql",
                "--max-rows",
                "5",
                "--chunk-size",
                "9",
            ];
            assert!(redirected(&args)?.warning.is_some(), "{mode}");
        }
        Ok(())
    }

    #[test]
    fn the_old_modes_exclude_each_other_and_the_screen() {
        for args in [
            &["t.yml", "--plan", "--validate"][..],
            &["t.yml", "--plan", "--tui"][..],
            &["t.yml", "--validate", "--tui"][..],
        ] {
            assert!(redirected(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn explain_and_strict_need_their_old_mode() {
        let refused = |args: &[&str]| redirected(args).expect_err("refused").to_string();
        let (explain, strict) = (
            "--explain needs --plan; it adds to the plan's output, and a run doesn't use it",
            "--strict needs --validate; it has nothing to fail otherwise",
        );
        let run = ["--source", "x", "-o", "x.sql"];
        assert_eq!(
            refused(&[&["t.yml", "--explain"][..], &run].concat()),
            explain
        );
        assert_eq!(refused(&["t.yml", "--validate", "--explain"]), explain);
        assert_eq!(
            refused(&[&["t.yml", "--strict"][..], &run].concat()),
            strict
        );
        assert_eq!(refused(&["t.yml", "--plan", "--strict"]), strict);
        assert!(redirected(&["t.yml", "--plan", "--explain"]).is_ok());
        assert!(redirected(&["t.yml", "--validate", "--strict"]).is_ok());
    }
}
