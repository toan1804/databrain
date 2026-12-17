# Contributing to DataBrain

Thanks for helping. Bug reports, fixes and new database types are welcome. For a vulnerability, follow [SECURITY.md](SECURITY.md) instead of opening an issue.

## Before you start

- For a bug, open an issue with the version, platform, database type and steps to reproduce.
- For a feature or a larger change, open an issue first so we can agree on the approach.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the crates fit together. To add a database type, follow [docs/ADDING_A_CONNECTOR.md](docs/ADDING_A_CONNECTOR.md).

## Building and testing

The requirements and build commands are in the README ([Build from source](README.md#build-from-source)). Before opening a pull request, run:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets   # no warnings
cargo test --workspace
cd ui && npm run lint && npm test && npm run build
```

CI runs the same checks, plus `cargo deny check`, the UI smoke tests, the database tests against service containers and the speed budgets (`cargo run --release -p databrain-bench -- --check`; see [docs/PERFORMANCE.md](docs/PERFORMANCE.md) when you change a path it times).

- `cargo test` regenerates the TypeScript bindings in `ui/src/lib/bindings`. Commit them with the Rust change.
- `cargo +1.94 check --workspace --all-targets` checks the minimum Rust version; `cargo deny check` the advisories, licenses and sources (`deny.toml`).
- `npm run lint` is ESLint with the React hooks rules; a suppression must say why (`// eslint-disable-next-line rule -- reason`). `npm test` runs two Vitest projects: `unit` (`*.test.ts`, Node) and `dom` (`*.test.tsx`, components rendered with Testing Library in jsdom).
- The UI smoke tests (`npx playwright install chromium && npm run e2e` in `ui/`) run the app in Chromium against a mocked backend: `ui/e2e/tauri-mock.js` answers the Tauri commands from test data and lets a test push backend events.
- Tests that need a database server are `#[ignore]`d. Run the ones your change touches with `--ignored` and the server's variables; a missing variable fails the test rather than skipping it:

  ```sh
  DATABRAIN_PG_HOST=localhost DATABRAIN_PG_USER=postgres DATABRAIN_PG_PASSWORD=... \
    cargo test -p databrain-connector-postgres -- --ignored
  ```

  The variables are `DATABRAIN_PG_*`, `DATABRAIN_MYSQL_*`, `DATABRAIN_MSSQL_*`, `DATABRAIN_ORACLE_*`, `DATABRAIN_SF_*`, `DATABRAIN_DBX_*`, `DATABRAIN_BQ_PROJECT`, `DATABRAIN_MONGO_URI`, `DATABRAIN_NEO4J_*`, `DATABRAIN_CLICKHOUSE_*`, `DATABRAIN_REDSHIFT_*` and `DATABRAIN_SSH_*`. CI runs the Postgres, MySQL, MariaDB, MongoDB, ClickHouse, SQL Server, Oracle and Neo4j ones against service containers. A sample dataset for trying the app is in `examples/data`.
- The Oracle driver helper (`crates/connectors/oracle/agent`, Go) is pinned by `agent/SHA256SUMS`. Changing it, or its Go dependencies, needs a new helper release; see [docs/RELEASING.md](docs/RELEASING.md).

## Fuzzing and coverage

The splitter, classifier and identifier quoting have cargo-fuzz targets in `fuzz/` (nightly Rust): `cargo +nightly fuzz run split_classify` from `fuzz/`. A failing input is a bug in a safety check: add it to a test before fixing. The properties are in `connector-core/src/invariants.rs`. The "Fuzz and coverage" workflow runs the targets and measures coverage weekly; run it by hand from the Actions tab.

## Pull requests

- One change per commit, with a message like `fix(jobs): …`, `feat(ui): …` or `perf(engine): …`.
- Add tests for what you fix or add, and a line to `CHANGELOG.md` under **Unreleased** (Security, Added, Changed or Fixed).
- Keep safety checks intact: anything that decides whether SQL is a read, a write or needs confirmation (`connector-core` classification, the AI policy, the DuckDB sandbox) needs tests showing both the allowed and the refused case.
- Don't commit credentials, connection files or `.env` files.

## License

By contributing, you agree that your contributions are dual licensed under the [Apache License 2.0](LICENSE-APACHE) and the [MIT license](LICENSE-MIT), as stated in the README.
