//! `tapas plan`: prints the plan, and with a source what the source says about it.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use futures_util::{StreamExt, TryStreamExt, stream};

use super::prepared::{Prepared, print_warnings};
use crate::advice::explain::{Scan, report};
use crate::advice::lint::schema_warnings;
use crate::db::endpoint::dialect_of;
use crate::db::{Dialect, Side, Source};
use crate::plan::Plan;
use crate::schema::Schema;

/// Asks the source how it would run each query of `plan` that needs no values from a parent, and
/// returns a report of the ones that scan a whole table, largest estimate first. It plans the
/// queries and never runs them, so it reads no rows. Explains up to `connections` queries at once.
///
/// # Panics
///
/// Never.
pub async fn explain(plan: &Plan, source_url: &str, connections: usize) -> Result<String> {
    let source = Source::open(Side::Source, source_url, connections)?;
    let explained = explain_on(plan, &source, connections).await;
    source.disconnect().await;
    explained
}

/// Like [`explain`], on `source`.
async fn explain_on(plan: &Plan, source: &Source, connections: usize) -> Result<String> {
    let explainable = plan.explain_queries(source.dialect());
    let explained: Vec<Option<u64>> = stream::iter(&explainable.queries)
        .map(|query| async {
            source
                .explain(&query.sql)
                .await
                .with_context(|| format!("explaining {}", query.origin))
        })
        .buffered(connections.max(1))
        .try_collect()
        .await?;

    let mut scans = Vec::new();
    for (query, rows) in explainable.queries.iter().zip(explained) {
        if let Some(rows) = rows {
            scans.push(Scan {
                origin: query.origin.clone(),
                rows,
                sql: String::from_utf8_lossy(&query.sql).into_owned(),
            });
        }
    }
    Ok(report(
        explainable.queries.len(),
        scans,
        explainable.needing_values,
    ))
}

/// Estimates how many rows each table adds to the sample `plan` describes, from the source's
/// catalog statistics and, for a `since` limit on MySQL, the optimizer's estimate. Reads no rows.
/// Returns what `tapas plan --source` prints. Explains up to `connections` queries at once.
pub async fn forecast(plan: &Plan, source_url: &str, connections: usize) -> Result<String> {
    let source = Source::open(Side::Source, source_url, connections)?;
    let forecast = match source.schema().await {
        Ok(schema) => forecast_on(plan, &source, &schema, connections).await,
        Err(error) => Err(error),
    };
    source.disconnect().await;
    forecast
}

/// Like [`forecast`], on `source`, whose `schema` the caller read.
async fn forecast_on(
    plan: &Plan,
    source: &Source,
    schema: &Schema,
    connections: usize,
) -> Result<String> {
    // A database that can't estimate a `since` query's rows gets a forecast that's an upper bound.
    let optimizer = if source.dialect().explains() {
        since_estimates(plan, source, connections).await?
    } else {
        BTreeMap::new()
    };
    let estimated = crate::advice::forecast::estimate(plan, schema, &optimizer);
    Ok(crate::advice::forecast::report(&estimated))
}

/// Asks `source`, which explains queries, how many rows each `since` query of `plan` that needs no values from
/// a parent would return, by the sampler's origin. A query it has no estimate for is left out.
async fn since_estimates(
    plan: &Plan,
    source: &Source,
    connections: usize,
) -> Result<BTreeMap<String, u64>> {
    let windowed = |origin: &str| {
        plan.samplers.iter().any(|sampler| {
            sampler.origin == origin
                && plan
                    .since
                    .is_some_and(|since| since.narrows(sampler.since_columns()))
        })
    };
    let queries = plan.explain_queries(source.dialect()).queries;
    let estimates: Vec<(String, Option<u64>)> = stream::iter(queries.iter())
        .filter(|query| std::future::ready(windowed(&query.origin)))
        .map(|query| async {
            let rows = source
                .estimated_rows(&query.sql)
                .await
                .with_context(|| format!("estimating {}", query.origin))?;
            Ok::<_, anyhow::Error>((query.origin.clone(), rows))
        })
        .buffered(connections.max(1))
        .try_collect()
        .await?;
    Ok(estimates
        .into_iter()
        .filter_map(|(origin, rows)| Some((origin, rows?)))
        .collect())
}

/// Prints the plan, written for the dialect of `source`, or MySQL without one. With a source it
/// also prints the forecast, with `explain_queries` the ones that scan a whole table, and the schema
/// warnings to stderr. It opens the source once and reads its schema once.
///
/// # Errors
///
/// Fails when the source's URL has no known scheme or the source can't be asked.
///
/// # Panics
///
/// Panics if `explain_queries` is set without a `source`.
pub async fn plan_command(
    mut prepared: Prepared,
    source: Option<&str>,
    explain_queries: bool,
    connections: usize,
) -> Result<()> {
    let dialect = match source {
        Some(url) => dialect_of(url, "source")?,
        None => Dialect::default(),
    };
    if prepared.foreign_keys_unread {
        println!("foreign keys: not read, since --source wasn't given");
    }
    print!("{}", prepared.plan.describe(dialect));
    assert!(
        source.is_some() || !explain_queries,
        "--explain needs --source"
    );
    let Some(url) = source else {
        return Ok(());
    };
    println!();
    // After the plan is printed, so a URL that doesn't parse fails with the plan shown.
    let source = prepared.open_source(url, connections)?;
    let advised = advise(&prepared, &source, explain_queries, connections).await;
    source.disconnect().await;
    advised
}

/// Prints what `source` says about the plan of `prepared`: with `explain_queries` the queries
/// that scan a whole table, then the forecast, and the schema warnings to stderr. The caller
/// printed the blank line before the first.
async fn advise(
    prepared: &Prepared,
    source: &Source,
    explain_queries: bool,
    connections: usize,
) -> Result<()> {
    let plan = &prepared.plan;
    if explain_queries {
        print!("{}", explain_on(plan, source, connections).await?);
        println!();
    }
    let schema = prepared.schema(source).await?;
    print!("{}", forecast_on(plan, source, &schema, connections).await?);
    print_warnings(&schema_warnings(plan, &schema, &prepared.foreign_keys));
    Ok(())
}
