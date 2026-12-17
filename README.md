# DataBrain

A desktop SQL client for many databases, with column lineage, scheduled jobs and an AI assistant. Built with Rust, Tauri 2 and React.

[Download](#download) · [Features](docs/FEATURES.md) · [Architecture](docs/ARCHITECTURE.md) · [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md)

![A query on Postgres with its results](docs/screenshots/query-results.png)

## Download

| Platform | Installer |
|---|---|
| macOS (Apple Silicon) | [DataBrain_0.5.10_aarch64.dmg](https://github.com/toan1804/databrain/releases/download/v0.5.10/DataBrain_0.5.10_aarch64.dmg) |
| macOS (Apple Silicon), without DuckDB | [DataBrain-no-duckdb_0.5.10_aarch64.dmg](https://github.com/toan1804/databrain/releases/download/v0.5.10/DataBrain-no-duckdb_0.5.10_aarch64.dmg) |
| macOS (Intel) | [DataBrain_0.5.10_x64.dmg](https://github.com/toan1804/databrain/releases/download/v0.5.10/DataBrain_0.5.10_x64.dmg) |
| Windows | [DataBrain_0.5.10_x64-setup.exe](https://github.com/toan1804/databrain/releases/download/v0.5.10/DataBrain_0.5.10_x64-setup.exe) |
| Windows (MSI) | [DataBrain_0.5.10_x64_en-US.msi](https://github.com/toan1804/databrain/releases/download/v0.5.10/DataBrain_0.5.10_x64_en-US.msi) |
| Linux (AppImage) | [DataBrain_0.5.10_amd64.AppImage](https://github.com/toan1804/databrain/releases/download/v0.5.10/DataBrain_0.5.10_amd64.AppImage) |
| Linux (Debian, Ubuntu) | [DataBrain_0.5.10_amd64.deb](https://github.com/toan1804/databrain/releases/download/v0.5.10/DataBrain_0.5.10_amd64.deb) |
| Linux (Fedora, RHEL) | [DataBrain-0.5.10-1.x86_64.rpm](https://github.com/toan1804/databrain/releases/download/v0.5.10/DataBrain-0.5.10-1.x86_64.rpm) |

All versions are on the [Releases](https://github.com/toan1804/databrain/releases) page, with a `SHA256SUMS` file to check downloads ([how](docs/RELEASING.md#checksums-and-provenance)). The app checks for updates once a day and installs one from its banner (**Update and relaunch**); Linux `.deb` and `.rpm` installs link to the download instead.

> [!NOTE]
> DataBrain isn't signed with an Apple Developer ID yet (see [Signing](docs/RELEASING.md#signing-and-in-app-updates)), so macOS blocks it the first time, or says it "is damaged and can't be opened". Move DataBrain.app to Applications, then clear the quarantine flag once in Terminal:
>
> ```sh
> sudo xattr -cr /Applications/DataBrain.app
> ```

The "without DuckDB" build is a 24 MB download instead of 78 MB and uses the DuckDB library installed on the computer (1.5 or newer, e.g. `brew install duckdb`).

## Screenshots

| AI assistant | Column lineage | Job canvas |
|---|---|---|
| ![The AI assistant answering from the database](docs/screenshots/ai-assistant.png) | ![Column lineage of an insert from a CTE and a join](docs/screenshots/lineage.png) | ![A scheduled job of three steps](docs/screenshots/job-canvas.png) |
| **ER diagram** | **Session bot** | **Bot characters** |
| ![ER diagram of a schema](docs/screenshots/er-diagram.png) | ![The session bot's card: the tables in the editor, the last error and questions for the assistant](docs/screenshots/session-bot.png) | ![The five session bot characters in Settings, with bot packs](docs/screenshots/bot-characters.png) |

Made from the UI with sample data: `cd ui && npm run screenshots`.

## Features

- **Databases:** PostgreSQL, Redshift, MySQL/MariaDB, SQL Server, Oracle (no Instant Client needed), SQLite, ClickHouse, Snowflake, Databricks, BigQuery, DuckDB, MongoDB and Neo4j. Passwords stay in the OS keychain; browser sign-in, cloud CLI logins and SSH tunnels work; connections import from DBeaver, DataGrip and `~/.pgpass`.
- **Local files:** CSV, Parquet, JSON, Excel, Delta Lake and Iceberg, queried with DuckDB.
- **Explorer and editor:** cached schemas that open at once and work offline, DDL, schema compare; dialect-aware completion and formatting, parameters, transactions, query plans and traces, Vim keys.
- **Results:** a virtualized, editable grid, charts and dashboards, and export to CSV, JSON, Parquet, XLSX and more. Every result can be queried as `results.<name>`, and one query can join tables from several connections.
- **Lineage:** column lineage of SQL scripts, exported to draw.io, Mermaid, DOT, SVG or PNG.
- **Notebooks and jobs:** SQL and Markdown cells in one session; jobs whose steps query, load into another database or save files, on a schedule, with logs and resume after a failure.
- **AI assistant:** Kiro, OpenAI, Anthropic, Gemini, Azure OpenAI, OpenRouter, Databricks, Snowflake Cortex, Ollama, LM Studio or any OpenAI-compatible server. It uses your schema and notes and runs only what each connection's policy allows. `databrain-mcp` gives Kiro CLI, Claude Code, Cursor and other MCP clients the connections you choose.
- **Session bot:** a character in the corner that knows the tab in front and hands questions about it to the assistant. Five characters, or your own as a [bot pack](docs/BOT_PACKS.md).

The full reference is [docs/FEATURES.md](docs/FEATURES.md).

## Command line

`dbr` opens files and SQL in the app, or runs SQL in a terminal on a saved connection, with its credentials and safety rules:

```sh
dbr orders.csv                                    # the file's rows in a tab of the running app
dbr -c Sales -i "select * from orders limit 10"   # a table in the terminal
dbr -c Sales -i --csv report.sql > out.csv        # every row (also --json, --tsv)
dbr jobs run "Daily revenue"                      # jobs: list, run, runs, stop
```

Install it from Settings → Terminal. `dbr --help` lists every option; [docs/FEATURES.md](docs/FEATURES.md) has the details.

## Build from source

Rust 1.94+ and Node 22.22+ (Go 1.27+ only for the Oracle driver helper), plus the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) on Linux, Xcode Command Line Tools on macOS, or WebView2 and the MSVC build tools on Windows.

```sh
cd ui
npm install
npm run app:dev               # app with hot reload
npm run app:build             # release bundle for this platform
npm run app:build:no-duckdb   # bundle that uses the computer's DuckDB
```

Tests, checks and the layout of the code are in [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## License

DataBrain is licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you state otherwise, any contribution you submit for inclusion is dual licensed as above, without additional terms or conditions.
