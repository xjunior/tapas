//! The entries the list shows, in the order and with the branches of the tree or the flat list.

use std::collections::HashMap;

use super::model::Model;

/// Why a row is on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The table is listed under the current tab and matches the typed filter.
    Match,
    /// The table is only here because a table under it matches.
    Context,
    /// The table is listed again, without its children, under another parent.
    Repeat,
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The index into `Model::tables`.
    pub table: usize,
    /// The branch lines drawn before the table's name, empty in the flat list and for roots.
    pub prefix: String,
    pub kind: Kind,
}

/// Returns a row for every table that `matches`, in the plan's order.
#[must_use]
pub fn flat(matches: &[bool]) -> Vec<Entry> {
    let mut rows = Vec::new();
    for (table, &matched) in matches.iter().enumerate() {
        if matched {
            rows.push(Entry {
                table,
                prefix: String::new(),
                kind: Kind::Match,
            });
        }
    }
    rows
}

/// Returns the tables of `model` as a tree, each under the tables it takes rows from, with
/// `matches[table]` telling which ones the filters let through. A table that doesn't match
/// stays as context when one under it does.
#[must_use]
pub fn tree(model: &Model, matches: &[bool]) -> Vec<Entry> {
    let filtered = matches.contains(&false);
    let mut entries = Vec::with_capacity(model.tables.len());
    walk_all(model, &mut entries);

    // `ends[at]` is where the entries under `at` stop.
    let mut ends = vec![entries.len(); entries.len()];
    let mut open: Vec<usize> = Vec::new();
    for (at, entry) in entries.iter().enumerate() {
        while let Some(&top) = open.last() {
            if entries[top].depth < entry.depth {
                break;
            }
            ends[top] = at;
            open.pop();
        }
        open.push(at);
    }
    // `matched_before[at]` counts the entries before `at` that are shown for matching.
    let mut matched_before = Vec::with_capacity(entries.len() + 1);
    matched_before.push(0);
    for entry in &entries {
        let matched = matches[entry.table] && !(filtered && entry.repeat);
        matched_before.push(matched_before[matched_before.len() - 1] + usize::from(matched));
    }

    let mut shown: Vec<(&Place, Kind)> = Vec::new();
    for (at, entry) in entries.iter().enumerate() {
        if entry.repeat {
            if !filtered {
                shown.push((entry, Kind::Repeat));
            }
        } else if matches[entry.table] {
            shown.push((entry, Kind::Match));
        } else if matched_before[ends[at]] > matched_before[at + 1] {
            shown.push((entry, Kind::Context));
        }
    }
    draw_branches(&shown)
}

/// A table at its place in the tree.
struct Place {
    table: usize,
    depth: usize,
    /// Whether the table was already listed, with its children, earlier.
    repeat: bool,
}

/// Lists every table in tree order: the roots, then the tables only reachable through a cycle.
fn walk_all(model: &Model, entries: &mut Vec<Place>) {
    let position: HashMap<&str, usize> = model
        .tables
        .iter()
        .enumerate()
        .map(|(at, table)| (table.name.as_str(), at))
        .collect();
    let mut children: Vec<Vec<usize>> = Vec::with_capacity(model.tables.len());
    for (at, table) in model.tables.iter().enumerate() {
        let mut under: Vec<usize> = table
            .children
            .iter()
            .filter_map(|name| position.get(name.as_str()).copied())
            .filter(|&child| child != at)
            .collect();
        under.sort_unstable();
        children.push(under);
    }
    let mut seen = vec![false; model.tables.len()];
    for (at, table) in model.tables.iter().enumerate() {
        if table.parents.iter().all(|parent| *parent == table.name) {
            walk(at, 0, &children, &mut seen, entries);
        }
    }
    // What is left follows itself around a cycle, so it has no root.
    for at in 0..model.tables.len() {
        if !seen[at] {
            walk(at, 0, &children, &mut seen, entries);
        }
    }
}

fn walk(
    at: usize,
    depth: usize,
    children: &[Vec<usize>],
    seen: &mut [bool],
    entries: &mut Vec<Place>,
) {
    seen[at] = true;
    entries.push(Place {
        table: at,
        depth,
        repeat: false,
    });
    for &child in &children[at] {
        if seen[child] {
            entries.push(Place {
                table: child,
                depth: depth + 1,
                repeat: true,
            });
        } else {
            walk(child, depth + 1, children, seen, entries);
        }
    }
}

/// Turns the entries to show, in tree order, into rows with their branch lines.
fn draw_branches(shown: &[(&Place, Kind)]) -> Vec<Entry> {
    // Whether each entry is the last one shown under its parent, found from the end.
    let mut last = vec![false; shown.len()];
    let mut later_at: Vec<bool> = Vec::new();
    for (at, (entry, _)) in shown.iter().enumerate().rev() {
        // Resizing drops what was recorded deeper, which belongs to this entry's own children.
        later_at.resize(entry.depth + 1, false);
        last[at] = !later_at[entry.depth];
        later_at[entry.depth] = true;
    }
    let mut rows = Vec::with_capacity(shown.len());
    // Whether the branch of the entry shown last at each depth goes on below.
    let mut goes_on: Vec<bool> = Vec::new();
    for (at, (entry, kind)) in shown.iter().enumerate() {
        goes_on.resize(entry.depth + 1, false);
        let mut prefix = String::new();
        if entry.depth > 0 {
            for &more in &goes_on[1..entry.depth] {
                prefix.push_str(if more { "│  " } else { "   " });
            }
            prefix.push_str(if last[at] { "└─ " } else { "├─ " });
        }
        goes_on[entry.depth] = !last[at];
        rows.push(Entry {
            table: entry.table,
            prefix,
            kind: *kind,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::model::TableInfo;

    /// Builds a model from `(name, parents)` pairs, in plan order.
    fn model(tables: &[(&str, &[&str])]) -> Model {
        let mut infos: Vec<TableInfo> = tables
            .iter()
            .map(|(name, parents)| TableInfo {
                name: (*name).to_string(),
                parents: parents.iter().map(|parent| (*parent).to_string()).collect(),
                ..TableInfo::default()
            })
            .collect();
        for (name, parents) in tables {
            for parent in *parents {
                let at = tables.iter().position(|(known, _)| known == parent);
                infos[at.expect("a parent in the model")]
                    .children
                    .push((*name).to_string());
            }
        }
        Model {
            tables: infos,
            ..Model::default()
        }
    }

    /// Renders each row as its prefix and table name, with `~` for context and `^` for repeats.
    fn lines(model: &Model, rows: &[Entry]) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let mark = match row.kind {
                    Kind::Match => "",
                    Kind::Context => "~",
                    Kind::Repeat => "^",
                };
                format!("{}{}{mark}", row.prefix, model.tables[row.table].name)
            })
            .collect()
    }

    fn all(model: &Model) -> Vec<bool> {
        vec![true; model.tables.len()]
    }

    #[test]
    fn the_flat_list_keeps_the_tables_that_match_in_order() {
        let rows = flat(&[true, false, true]);
        let tables: Vec<usize> = rows.iter().map(|row| row.table).collect();
        assert_eq!(tables, [0, 2]);
        assert!(rows.iter().all(|row| row.prefix.is_empty()));
        assert!(rows.iter().all(|row| row.kind == Kind::Match));
    }

    #[test]
    fn children_hang_under_their_parent_with_branch_lines() {
        let model = model(&[
            ("users", &[]),
            ("orders", &["users"]),
            ("items", &["orders"]),
            ("addresses", &["users"]),
            ("countries", &[]),
        ]);
        let rows = tree(&model, &all(&model));
        assert_eq!(
            lines(&model, &rows),
            [
                "users",
                "├─ orders",
                "│  └─ items",
                "└─ addresses",
                "countries"
            ]
        );
    }

    #[test]
    fn a_table_with_two_parents_is_expanded_once_and_pointed_to_after() {
        let model = model(&[
            ("users", &[]),
            ("shops", &[]),
            ("orders", &["users", "shops"]),
            ("items", &["orders"]),
        ]);
        let rows = tree(&model, &all(&model));
        assert_eq!(
            lines(&model, &rows),
            ["users", "└─ orders", "   └─ items", "shops", "└─ orders^"]
        );
    }

    #[test]
    fn tables_that_follow_each_other_still_show_up_once_each() {
        let model = model(&[("a", &["b"]), ("b", &["a"])]);
        let rows = tree(&model, &all(&model));
        assert_eq!(lines(&model, &rows), ["a", "└─ b", "   └─ a^"]);
    }

    #[test]
    fn a_table_that_follows_itself_is_not_its_own_child() {
        let model = model(&[("employees", &["employees"]), ("badges", &["employees"])]);
        let rows = tree(&model, &all(&model));
        assert_eq!(lines(&model, &rows), ["employees", "└─ badges"]);
    }

    #[test]
    fn a_match_keeps_the_tables_above_it_as_context_and_drops_the_rest() {
        let model = model(&[
            ("users", &[]),
            ("orders", &["users"]),
            ("items", &["orders"]),
            ("addresses", &["users"]),
            ("countries", &[]),
        ]);
        let rows = tree(&model, &[false, false, true, false, false]);
        assert_eq!(
            lines(&model, &rows),
            ["users~", "└─ orders~", "   └─ items"]
        );
    }

    #[test]
    fn branch_lines_follow_the_siblings_that_are_left() {
        let model = model(&[
            ("users", &[]),
            ("orders", &["users"]),
            ("items", &["orders"]),
            ("addresses", &["users"]),
        ]);
        let rows = tree(&model, &[false, false, true, false]);
        assert_eq!(
            lines(&model, &rows),
            ["users~", "└─ orders~", "   └─ items"],
            "addresses is gone, so orders is the last child"
        );

        let rows = tree(&model, &[false, false, true, true]);
        assert_eq!(
            lines(&model, &rows),
            ["users~", "├─ orders~", "│  └─ items", "└─ addresses"]
        );
    }

    #[test]
    fn filtering_drops_the_pointers_to_tables_listed_elsewhere() {
        let model = model(&[
            ("users", &[]),
            ("shops", &[]),
            ("orders", &["users", "shops"]),
        ]);
        let rows = tree(&model, &[true, true, false]);
        assert_eq!(lines(&model, &rows), ["users", "shops"]);

        let rows = tree(&model, &[true, true, true]);
        assert_eq!(
            lines(&model, &rows),
            ["users", "└─ orders", "shops", "└─ orders^"],
            "everything matches, so nothing is filtered"
        );
    }

    #[test]
    fn a_match_that_is_a_pointer_is_found_where_it_is_expanded() {
        let model = model(&[
            ("users", &[]),
            ("shops", &[]),
            ("orders", &["users", "shops"]),
        ]);
        let rows = tree(&model, &[false, false, true]);
        assert_eq!(lines(&model, &rows), ["users~", "└─ orders"]);
    }

    #[test]
    fn nothing_matching_leaves_no_rows() {
        let model = model(&[("users", &[]), ("orders", &["users"])]);
        assert!(tree(&model, &[false, false]).is_empty());
    }
}
