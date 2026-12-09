# SOLID design

Keep tapas easy to change: each piece has one job, and pieces depend on small, stable interfaces. Apply SOLID the Rust way, within `style-guide.md`. Don't add a trait or a layer just to tick a principle.

## Single responsibility
Each module has one reason to change. `architecture.md` lists the modules and their jobs.

Functions follow the same rule: if a description needs "and", split it. A function that does several jobs in a row reads as a short list of named steps, in the same order, as `build_statement` does. Add no `#[allow(clippy::too_many_arguments)]`: group the parameters into a struct or an enum.

A decision also lives in one place: a list (which types are numbers), a message users see, a rule (which columns a reference follows), how a file lands on disk. Before writing one, grep for it. When callers differ in scope, each passes its scope to the one function, as the callers of `sanitize::followed_by` do. None copies the decision.

A value is whole when it's built, and means the same for its whole life. Don't add a field that starts empty for another module to fill, or a method whose answer changes once a later stage has run. What a later stage learns lives on that stage's type: the planner's `Notes` are on the `Plan`, not on `config::Sampler`.

## Open/closed
Add a kind of output, column or span by adding a variant and handling it in the `match`es that the compiler points to. Don't use flags or `if`s scattered across modules. Exhaustive matches (no `_` catch-alls) are what make this safe.

The same goes for a collaborator that may be absent, like the board without `--tui`. Don't repeat `if let Some(…)` at each call site: wrap it in one type whose methods branch inside, as `RunReport` and `WriterReport` do.

## Liskov substitution
Every implementation of a trait, and every variant of an enum used through one API (like `Sink`), must keep the same promises: the same ordering, the same error and cleanup behaviour, and no surprise panics. A new `Sink` variant must also keep "nothing kept unless the outcome is `Keep`".

## Interface segregation
Functions take only what they use: `&Sampler` or `&[Dep]`, not the whole `Plan`; `&str` or `&[u8]`, not owners. Keep public APIs small: a module or a re-export in `lib.rs` is `pub` only when `tests/` or the binary uses it, and `pub(crate)` otherwise, so the compiler reports dead code. Keep helpers private until a second module needs them.

## Dependency inversion
Pure logic never depends on I/O. `architecture.md` says which modules are pure and what checks them. Data flows in as plain values: a step takes the `&Schema` that was already read, or the open `&Source`, and never opens a connection of its own.

When a feature both decides and does, split it. The decisions (which tables, which slices, which statements) go in a pure module as plain data, and a thin loop in `command`, `extract` or `output` runs them, as `command/sanitize.rs` runs `sanitize::in_place`.

If a module needs a seam, for a second implementation or to test without a database, add a small trait used through generics, not `dyn`, and only once that need is real.
