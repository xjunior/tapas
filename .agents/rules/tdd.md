# Test-driven development

Every change to behaviour starts with a test that fails without it.

## Loop
1. Write the test first. Run it and watch it fail, and check that it fails for the reason you expect (an assertion, not a typo or a compile error elsewhere).
2. Write the least code that makes it pass.
3. Refactor with the tests green, then run the whole suite.

## Where tests go
Follow the Rust convention from [The Rust Book, "Test Organization"](https://doc.rust-lang.org/book/ch11-03-test-organization.html). There are two kinds of tests.

- **Unit tests** "are small and more focused, testing one module in isolation at a time, and can test private interfaces." They go in the file with the code they test, in a module named `tests` annotated with `#[cfg(test)]`.
- **Integration tests** "are entirely external to your library and use your code in the same way any other external code would, using only the public interface and potentially exercising multiple modules per test." They go in `tests/`. Each file directly in `tests/` is a separate crate, so a suite of several files gets its own directory with a `main.rs`, and the helpers it shares go in a module of that directory (`tests/mysql/support.rs`), not in a top-level `tests/*.rs`.

Tests that need a database are integration tests. Write a scenario both databases can run once, in `tests/scenarios/<feature>.rs`, generic over `Database`, and run it from `tests/mysql/` and `tests/postgres/` as a test of the same name. Where the databases differ, add an item to `Database`: a scenario never asks which database it runs on. Only what one database can do stays in its folder. Tests that run the built `tapas` binary go in `tests/cli.rs`. Each database suite skips itself when its URL isn't set and fails under CI when it's missing; `docs/development.md` says how to run them. Run both against MySQL 8.4 and Postgres 18 before saying a change works. CI does the same.

## Rules
- Bug fixes start with a test that reproduces the bug.
- New config keys, CLI flags, SQL shapes and error messages each get a test that pins them down. Error tests assert on the message that users see.
- Test through the public behaviour (what a plan contains, the SQL produced, the rows that land in the target), not through private details that a refactor would break.
- Refactors that don't change behaviour need no new test. Do them in two passes:
  1. Change the code and leave the tests as they are. They must pass before and after without being edited to fit: that's what shows the behaviour didn't change. A re-export or a thin wrapper that keeps an old path or signature alive is fine here, as a temporary bridge. Where the tests don't pin what users see (a command's output, an error's words, the SQL written), compare it with `main`'s byte for byte, and say so in the PR.
  2. Then, in their own commit, fit the tests to the new code. Point them at the new paths and remove the bridges, rewrite tests that reach the code the old way, and delete tests that no longer make sense, such as one that repeats another or pins a detail that's gone. Fewer tests that each say something keep CI fast. The commit message says what went and why.
- Never delete or weaken an assertion to make a change pass. If an expectation really changed, say so in the commit message. Deleting a test that no longer makes sense belongs in the second pass above, once the change already passes.
- A pure refactor gets its own commit; a commit that changes behaviour also contains its test. A move or a rename is a commit with nothing else in it, one rename per commit, so `git diff --color-moved=dimmed-zebra` shows it as moved.
- A refactor keeps every answer, even a wrong one. When it finds a bug, or two paths that disagree, the fix is its own `fix:` commit with its test. It goes before the refactor when the refactor would merge those paths. Otherwise open an issue and name it in the PR.
