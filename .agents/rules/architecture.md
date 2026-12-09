# Architecture

Where code goes, and what each module may name.

## Modules
Each module has one reason to change. Keep this split:
- `config` reads and validates YAML.
- `plan` decides what to extract and in what order. It does no I/O.
- `sql` builds SQL text and does no I/O. It asks `Dialect` how each database spells it.
- `db` holds everything one database does differently, and nothing else: one folder per database, and the types that pick one.
- `extract` runs queries and tracks state.
- `output` writes the sample.
- `command` runs each subcommand from its own file, wiring the rest together: it checks the inputs in one place, opens the source once, and returns what to print. Its dispatch prints it.
- `cli` defines the command line and checks how its flags combine.
- `main` only parses the CLI.
