# Changelog

Every notable change to tapas lands here. Versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [3.1.0](https://github.com/xjunior/tapas/compare/v3.0.2...v3.1.0) (2026-12-22)


### Features

* create Postgres tables with their indexes, keys and triggers ([#124](https://github.com/xjunior/tapas/issues/124)) ([2013191](https://github.com/xjunior/tapas/commit/2013191d0d07c99c067f52a32d760d83773cc7d8))
* **mysql:** bring triggers over with --create and --force-create ([#125](https://github.com/xjunior/tapas/issues/125)) ([0fe4b41](https://github.com/xjunior/tapas/commit/0fe4b41d38560218e0404cc76f2a06899e72923c))
* sanitize encrypted columns with values the app can read ([#127](https://github.com/xjunior/tapas/issues/127)) ([fcdb6c2](https://github.com/xjunior/tapas/commit/fcdb6c28fd73e07fd1bfdd0b9620d8de081d8b9b))

## [3.0.2](https://github.com/xjunior/tapas/compare/v3.0.1...v3.0.2) (2026-12-10)


### Bug Fixes

* show a finished phase once a run worked ([#122](https://github.com/xjunior/tapas/issues/122)) ([cb7d46d](https://github.com/xjunior/tapas/commit/cb7d46da1848cc9be98820fdb4e8c7296524fae1))

## [3.0.1](https://github.com/xjunior/tapas/compare/v3.0.0...v3.0.1) (2026-12-10)


### Bug Fixes

* say what a run does to the tables before the first row ([#120](https://github.com/xjunior/tapas/issues/120)) ([6bbd6a2](https://github.com/xjunior/tapas/commit/6bbd6a2e5b5b4c2ab60d46c4731703f316a49c2e))

## [3.0.0](https://github.com/xjunior/tapas/compare/v2.1.0...v3.0.0) (2026-12-09)


### ⚠ BREAKING CHANGES

* a config with a fake, or a value that isn't a finite number, on a MySQL bit column now refuses to start.
* refuse to sanitize a foreign key whose parent keeps every row ([#88](https://github.com/xjunior/tapas/issues/88))
* scripts that check for exactly 1 after a database failure now see 3 for the source, 4 for the target, or 130 for Ctrl+C.
* **tui:** open on Activity and drop the All, tree and Cycles views ([#65](https://github.com/xjunior/tapas/issues/65))

### Features

* say which side, step and fix in every error ([#67](https://github.com/xjunior/tapas/issues/67)) ([43b16a9](https://github.com/xjunior/tapas/commit/43b16a90bad09cb26b57ca5348a6571a2d49f1f0))
* show the writer in the heartbeat, and fail when the screen can't start ([#85](https://github.com/xjunior/tapas/issues/85)) ([dc648a7](https://github.com/xjunior/tapas/commit/dc648a7d72ef832265e47e58e70d728b6c9213e2))
* **tui:** open on Activity and drop the All, tree and Cycles views ([#65](https://github.com/xjunior/tapas/issues/65)) ([ad07ffc](https://github.com/xjunior/tapas/commit/ad07ffccb4ea3921876211567a293fcfe39ea1a4))


### Bug Fixes

* close the source when the output doesn't open ([77aee3a](https://github.com/xjunior/tapas/commit/77aee3a1761049de8254bee0743943be6c1f8ceb))
* correct five texts users read before 3.0 ([#89](https://github.com/xjunior/tapas/issues/89)) ([24d5738](https://github.com/xjunior/tapas/commit/24d573846190daf1aa0a1c95c75f9d34ad817edd))
* correct two texts [#89](https://github.com/xjunior/tapas/issues/89) left wrong before 3.0 ([#92](https://github.com/xjunior/tapas/issues/92)) ([d5bd39f](https://github.com/xjunior/tapas/commit/d5bd39f99232ea068c69b6405e28cc848ead1765))
* **deps:** move off yanked dependency versions ([#80](https://github.com/xjunior/tapas/issues/80)) ([638b4b9](https://github.com/xjunior/tapas/commit/638b4b9c4662060552012b5cfedb4cc42cb75269))
* draft a numeric rule for year and bit columns in tapas init ([147e639](https://github.com/xjunior/tapas/commit/147e639b5dd54264d70efcd5a48094144e6c81f5))
* exit with 130 when a second Ctrl+C stops a run ([#115](https://github.com/xjunior/tapas/issues/115)) ([0f6a7fe](https://github.com/xjunior/tapas/commit/0f6a7fe48f3c8a2e4f01e2d1718f9d0ec9fbf940)), closes [#106](https://github.com/xjunior/tapas/issues/106)
* keep an empty Postgres bytea empty when sanitizing ([#91](https://github.com/xjunior/tapas/issues/91)) ([bf635a0](https://github.com/xjunior/tapas/commit/bf635a0f4b4609babeb0a6e9a575e968560fb225))
* keep an empty value under a null rule in tapas sanitize ([#104](https://github.com/xjunior/tapas/issues/104)) ([1b60fd9](https://github.com/xjunior/tapas/commit/1b60fd910bb902c81d8a0cfd1faccc92b393cf21)), closes [#94](https://github.com/xjunior/tapas/issues/94)
* keep values out of errors and exit cleanly on every failure ([4a18d60](https://github.com/xjunior/tapas/commit/4a18d60a896d05a7d4fb1072441415859c3ea9d4))
* let an explicit --output win over TAPAS_TARGET_URL ([#70](https://github.com/xjunior/tapas/issues/70)) ([0ec099e](https://github.com/xjunior/tapas/commit/0ec099e9719142f9197b92d6c5b926b6a786b8bb))
* refuse a fake and a non-finite value on a MySQL bit column ([#99](https://github.com/xjunior/tapas/issues/99)) ([1bd2200](https://github.com/xjunior/tapas/commit/1bd220097076028131fb4276d7dad9a9ba00a856))
* refuse a target that is the source under another spelling ([#96](https://github.com/xjunior/tapas/issues/96)) ([77aee3a](https://github.com/xjunior/tapas/commit/77aee3a1761049de8254bee0743943be6c1f8ceb)), closes [#93](https://github.com/xjunior/tapas/issues/93)
* refuse to sanitize a foreign key whose parent keeps every row ([#88](https://github.com/xjunior/tapas/issues/88)) ([24c7c03](https://github.com/xjunior/tapas/commit/24c7c0321abcf46e1fc1aebc42c4e6b552052b05))
* register for Ctrl+C before CtrlC::listen returns ([#102](https://github.com/xjunior/tapas/issues/102)) ([26c26c5](https://github.com/xjunior/tapas/commit/26c26c540245699b6a70d1ecca76964178acbc59)), closes [#100](https://github.com/xjunior/tapas/issues/100)
* roll back and exit with 130 when Ctrl+C stops tapas sanitize ([#105](https://github.com/xjunior/tapas/issues/105)) ([79252ad](https://github.com/xjunior/tapas/commit/79252adc25aea1e6eb079349dbc706109006bd0c)), closes [#103](https://github.com/xjunior/tapas/issues/103)
* three inconsistencies in init, plan and sanitize --output ([#68](https://github.com/xjunior/tapas/issues/68)) ([147e639](https://github.com/xjunior/tapas/commit/147e639b5dd54264d70efcd5a48094144e6c81f5))
* time out connecting, and keep long runs connected ([#82](https://github.com/xjunior/tapas/issues/82)) ([2c4d652](https://github.com/xjunior/tapas/commit/2c4d6526fc682b4635893634ca2d0c44b2909c5c))
* treat a Postgres bit column as bits, not as a number ([#87](https://github.com/xjunior/tapas/issues/87)) ([509f9aa](https://github.com/xjunior/tapas/commit/509f9aad2cdfa360fc4c4c8778b7feb871e6be0a))
* write a value rule on a MySQL bit column as a number ([#97](https://github.com/xjunior/tapas/issues/97)) ([f0dd8e4](https://github.com/xjunior/tapas/commit/f0dd8e4e26873a9289f87abe71fcde72ec255702))


### Performance Improvements

* use mimalloc as the global allocator ([#79](https://github.com/xjunior/tapas/issues/79)) ([f9b6ed3](https://github.com/xjunior/tapas/commit/f9b6ed32a019afed61134b886507ea1e2a00b818))

## [2.1.0](https://github.com/xjunior/tapas/compare/v2.0.0...v2.1.0) (2026-12-08)


### Features

* add --truncate, --create and --force-create for a target ([#60](https://github.com/xjunior/tapas/issues/60)) ([79ae778](https://github.com/xjunior/tapas/commit/79ae7784fcf0046def493d4bcb52ed26e77720fe))
* add tapas sanitize to sanitize a database in place ([#63](https://github.com/xjunior/tapas/issues/63)) ([4bf7400](https://github.com/xjunior/tapas/commit/4bf74005a347a7bf15218250bd53c76f4f4a1b4c))
* let --on-conflict apply to a SQL file ([#61](https://github.com/xjunior/tapas/issues/61)) ([85fbb73](https://github.com/xjunior/tapas/commit/85fbb73cee6acceeb0bb665e7b855ad367d05a2f))
* show the writer on the Activity tab and fix a scheduler stall ([#64](https://github.com/xjunior/tapas/issues/64)) ([f32d622](https://github.com/xjunior/tapas/commit/f32d622848a179adb018fac355e3e8db1db861b3))

## [2.0.0](https://github.com/xjunior/tapas/compare/v1.7.0...v2.0.0) (2026-12-04)


### ⚠ BREAKING CHANGES

* commit a target per table by default ([#57](https://github.com/xjunior/tapas/issues/57))
* turn the mode flags into plan and validate subcommands ([#56](https://github.com/xjunior/tapas/issues/56))

### Features

* add tapas init to draft a config from the source's schema ([#54](https://github.com/xjunior/tapas/issues/54)) ([5ada31c](https://github.com/xjunior/tapas/commit/5ada31c5b6e10462517a1fc51ae5dcd9e2d9dd67))
* commit a target per table by default ([#57](https://github.com/xjunior/tapas/issues/57)) ([761cb7a](https://github.com/xjunior/tapas/commit/761cb7a78dd8b140dc1995aee7925b36c03030c5))
* forecast the sample's size with --plan --source ([#55](https://github.com/xjunior/tapas/issues/55)) ([59f26ce](https://github.com/xjunior/tapas/commit/59f26ce97bd89d443e7df297bc4bb6068cc24f6b))
* lint the source's schema in --validate and --plan ([#51](https://github.com/xjunior/tapas/issues/51)) ([36e130d](https://github.com/xjunior/tapas/commit/36e130d694b1fb689a843fbaa916370b97a6f91f))
* turn the mode flags into plan and validate subcommands ([#56](https://github.com/xjunior/tapas/issues/56)) ([978b767](https://github.com/xjunior/tapas/commit/978b767f8bf22982293e300cd8206b0bda404982))

## [1.7.0](https://github.com/xjunior/tapas/compare/v1.6.0...v1.7.0) (2026-12-04)


### Features

* add an Activity tab to the TUI ([#47](https://github.com/xjunior/tapas/issues/47)) ([a4461b0](https://github.com/xjunior/tapas/commit/a4461b032299481599ae9c7ebb34812802380567))
* re-runnable target writes with --on-conflict and --transaction ([#48](https://github.com/xjunior/tapas/issues/48)) ([daf8311](https://github.com/xjunior/tapas/commit/daf831132bb3a997d42840a3af79e77586547e66))


### Performance Improvements

* leaner key sets, and feat: --plan --explain ([#50](https://github.com/xjunior/tapas/issues/50)) ([69a1eb0](https://github.com/xjunior/tapas/commit/69a1eb04810fe468b365f9e9ce47a14a5ba1e345))

## [1.6.0](https://github.com/xjunior/tapas/compare/v1.5.0...v1.6.0) (2026-12-04)


### Features

* add tabs and a tree view to the TUI ([#45](https://github.com/xjunior/tapas/issues/45)) ([6ac7a33](https://github.com/xjunior/tapas/commit/6ac7a339b4d94a99faeadbbf15b60e7bad094bbb))

## [1.5.0](https://github.com/xjunior/tapas/compare/v1.4.0...v1.5.0) (2026-12-02)


### Features

* add --validate to check configs without connecting ([#42](https://github.com/xjunior/tapas/issues/42)) ([cddffd4](https://github.com/xjunior/tapas/commit/cddffd4fb041aad9a661e25fe104198aab9e5ab3))


### Performance Improvements

* skip samplers that add nothing beside one that takes every row ([#43](https://github.com/xjunior/tapas/issues/43)) ([5fbe805](https://github.com/xjunior/tapas/commit/5fbe805808c33a6a8ab1a0fbcff12d929a318be8))

## [1.4.0](https://github.com/xjunior/tapas/compare/v1.3.0...v1.4.0) (2026-12-02)


### Features

* add an install script that takes a version ([#38](https://github.com/xjunior/tapas/issues/38)) ([2969d60](https://github.com/xjunior/tapas/commit/2969d60ad5f88ec7de5b4e043426faaeec564bcc))
* publish a multi-arch Alpine image to Docker Hub ([#40](https://github.com/xjunior/tapas/issues/40)) ([9bd38f3](https://github.com/xjunior/tapas/commit/9bd38f345e25180d9364d53bd675d1445f293ebd))


### Bug Fixes

* tell rows apart by primary key when dropping duplicates ([#41](https://github.com/xjunior/tapas/issues/41)) ([080e152](https://github.com/xjunior/tapas/commit/080e1526bef0f77394d73ebd4067db2dd22f3c44))

## [1.3.0](https://github.com/xjunior/tapas/compare/v1.2.0...v1.3.0) (2026-11-30)


### Features

* add a batch_rows key to set how many rows a table's INSERT holds ([#33](https://github.com/xjunior/tapas/issues/33)) ([272fa0d](https://github.com/xjunior/tapas/commit/272fa0dc248f5ac87d59581b15e1ebf6d3ef1d37))


### Bug Fixes

* exit at once when a failed run's source queries are still sending ([#34](https://github.com/xjunior/tapas/issues/34)) ([d97ae65](https://github.com/xjunior/tapas/commit/d97ae65ed4d6441179e0331c50aeaf7176d2a8ee))

## [1.2.0](https://github.com/xjunior/tapas/compare/v1.1.0...v1.2.0) (2026-11-29)


### Features

* show a live progress TUI with --tui ([#29](https://github.com/xjunior/tapas/issues/29)) ([d0223a6](https://github.com/xjunior/tapas/commit/d0223a685d675bac4b180a393c04c93b669f8941))
* show how many cycles a plan has, in --plan and in the TUI ([#32](https://github.com/xjunior/tapas/issues/32)) ([2da0301](https://github.com/xjunior/tapas/commit/2da0301f0e4ee2217115a01cb7123e8ffdb7e15e))


### Performance Improvements

* build release with one codegen unit ([#30](https://github.com/xjunior/tapas/issues/30)) ([e8e0fa1](https://github.com/xjunior/tapas/commit/e8e0fa1b126300fe35200dfcb3aa5075be96afa9))

## [1.1.0](https://github.com/xjunior/tapas/compare/v1.0.1...v1.1.0) (2026-11-29)


### Features

* add --max-rows to stop a run that writes too much ([#26](https://github.com/xjunior/tapas/issues/26)) ([b8f3b36](https://github.com/xjunior/tapas/commit/b8f3b3633d2d015f0f2ed959b2b33edb2468a635))
* add a heartbeat that says what is still running ([#27](https://github.com/xjunior/tapas/issues/27)) ([95c1c52](https://github.com/xjunior/tapas/commit/95c1c52730685fbceca2cc1ba430d8de79159a90))
* log every query with its rows and time under --debug=full ([#23](https://github.com/xjunior/tapas/issues/23)) ([4c04986](https://github.com/xjunior/tapas/commit/4c049865b011b8037b5cb777cc9250b48ffa59b5))


### Bug Fixes

* pull in only the parents a full child points at ([#22](https://github.com/xjunior/tapas/issues/22)) ([58e9686](https://github.com/xjunior/tapas/commit/58e968607bcf724e4df64fbef4f7e526b7590dfd))


### Performance Improvements

* ask a table for each value once ([#24](https://github.com/xjunior/tapas/issues/24)) ([37308df](https://github.com/xjunior/tapas/commit/37308df55adbeeaf6fcafba5b82f993ef241eff8))

## [1.0.1](https://github.com/xjunior/tapas/compare/v1.0.0...v1.0.1) (2026-11-28)


### Bug Fixes

* roll back the target's transaction on Ctrl+C and on failure ([#20](https://github.com/xjunior/tapas/issues/20)) ([2ed37a2](https://github.com/xjunior/tapas/commit/2ed37a2698c4032f199eb0bfcacb5083d0f8dedf))

## [1.0.0](https://github.com/xjunior/tapas/compare/v0.3.0...v1.0.0) (2026-11-28)


### ⚠ BREAKING CHANGES

* a config that relied on its declared `deps` alone now also follows the source's foreign keys, which can bring more rows. Add `foreign_keys: false` to the config, or pass `--disable-foreign-keys`, to keep the old behaviour.
* make limit say how far a sampler reaches ([#14](https://github.com/xjunior/tapas/issues/14))

### Features

* add --debug to show the values errors leave out ([#12](https://github.com/xjunior/tapas/issues/12)) ([bc017d3](https://github.com/xjunior/tapas/commit/bc017d3af970295127e4601e8400f7973d9c3d2e))
* follow the source's foreign keys as deps ([#16](https://github.com/xjunior/tapas/issues/16)) ([6e705e6](https://github.com/xjunior/tapas/commit/6e705e6e93a4cb3428c5158ea4a08be7c4ec8b06))
* let of and deps follow several columns ([#15](https://github.com/xjunior/tapas/issues/15)) ([56c9757](https://github.com/xjunior/tapas/commit/56c9757b5651b6792680fa8fbabc42712d1bafd2))
* make limit say how far a sampler reaches ([#14](https://github.com/xjunior/tapas/issues/14)) ([961e170](https://github.com/xjunior/tapas/commit/961e1700113ef3b70fbb0d8b88e59bba10204a85))

## [0.3.0](https://github.com/xjunior/tapas/compare/v0.2.0...v0.3.0) (2026-11-27)


### Features

* read from and write to Postgres ([#9](https://github.com/xjunior/tapas/issues/9)) ([cc9e2a2](https://github.com/xjunior/tapas/commit/cc9e2a22d81dddf168aa501a866969644c06d657))


### Bug Fixes

* say why the target refused a statement ([#11](https://github.com/xjunior/tapas/issues/11)) ([43003a5](https://github.com/xjunior/tapas/commit/43003a59704cf887ecda65bf9c3c652cc751aa6d))

## [0.2.0](https://github.com/xjunior/tapas/compare/v0.1.0...v0.2.0) (2026-11-27)


### Features

* gzip the output when its path ends in .gz ([6c198d6](https://github.com/xjunior/tapas/commit/6c198d6d95a3b1ab538eeac0d81df9de1f53f8fd))
* read sanitize rules from the config ([ed3a086](https://github.com/xjunior/tapas/commit/ed3a086223b345f56400807d3e73385938f1cc6b))
* sanitize values on their way into the sample ([f2b7710](https://github.com/xjunior/tapas/commit/f2b7710e735424c071a48023aa27b4f656e31e73))
* write the sample straight into a target database ([8fab89d](https://github.com/xjunior/tapas/commit/8fab89da73e858286f5f2da589cd088e3a6c2a6b))


### Bug Fixes

* require Rust 1.89, the oldest that builds the dependencies ([c3c2260](https://github.com/xjunior/tapas/commit/c3c226030371c1cd05b5abbdec33ba72f3293bdf))


### Performance Improvements

* cut allocations on the per-row paths ([35e25f0](https://github.com/xjunior/tapas/commit/35e25f092dae7d3715c156f7d5b672384c6d27c0))

## [0.1.0] - 2026-11-27

The first version: a sample of a MySQL database, written to a SQL file, with every reference intact.

### Added

- **Samplers** in YAML, each picking rows from one table with `where`, `order_by` and `limit`. A table can have as many
  samplers as you like; its rows are each written once.
- **`of`**, to take only the rows that belong to rows already in the sample.
- **`deps`**, to bring along every row a table's rows point at, including rows that were themselves brought along.
- **`name`**, so an `of` can follow one sampler's rows instead of its whole table's.
- **Cycles.** Tables that lead to each other, or to themselves, are extracted in rounds until nothing new turns up.
- **`time_column` and `--since`**, so one config gives each environment its own size: `--since '2 weeks'`,
  `--since '3 months'`, or `--since ever`. `--since` is required once any sampler has a `time_column`.
- **`--plan`**, which prints every table in run order with the queries its samplers will send, without connecting.
- **Several config files at once**, with glob patterns tapas expands itself, `**` included.
- **Parallel extraction.** Independent tables, samplers and `IN (...)` chunks all run at once, up to `--connections`.
- **A SQL file you can trust.** It's written to `<file>.partial` and only renamed once the whole sample worked, with
  foreign-key checks off so it loads in any order.
- **Read-only connections** to the source, set up from `--source` or `TAPAS_SOURCE_URL`.
- **Clear errors.** Unknown keys, missing parents, name clashes and conflicting `deps` are caught before anything runs,
  and every error names the file and sampler it came from.

[0.1.0]: https://github.com/xjunior/tapas/releases/tag/v0.1.0
