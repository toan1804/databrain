# oracledb 26.0.0-beta.6, vendored

The crates.io release of oracledb 26.0.0-beta.6, Oracle's Rust driver
(`Cargo.toml` points `[patch.crates-io]` here), with these changes for
DataBrain's thin Oracle driver (`crates/connectors/oracle/src/native.rs`).
Every change is marked `DATABRAIN` in the source.

- **Cancel handle** (upstream issue #24: no break API).
  `Connection::cancel_handle()` returns a `CancelHandle` that another thread
  uses while a call waits for its answer. `cancel()` writes an in-band
  INTERRUPT marker on a clone of the socket, between messages (a write lock
  shared with `Transport::send_packets`), plain TCP only: a TLS stream can't
  be written from two threads. An interrupt the server reads after the call
  it was meant for ended is answered once the server reads it; that answer
  (a break marker, the reset, ORA-01013) is read and dropped at the end of
  the call (`Client::drain_break`), so the next call isn't answered with it.
  `abort()` shuts the socket down (TLS too): the waiting call fails.
  `src/transport.rs` (`CancelHandle`, `CallState`), `src/client/mod.rs`
  (`perform_round_trip`, `drain_break`, `marker_seen`),
  `src/connection/{mod,conn_impl}.rs`.
- **A time limit on the whole connect** (upstream #107, #110). The
  transport connect timeout covered only the TCP dial; a listener that
  accepted and never answered waited forever. Every read and write of the
  connect and sign-in now has it (`Transport::connect` sets it,
  `Client::connect` clears it once signed in), a read that times out while
  connecting fails the connect instead of sending a break, and a redirect's
  dial has the timeout too.
- **Errors instead of panics** (upstream #40, #41, #43). `todo!()` became
  `Error::not_implemented` for: a server that requires native network
  encryption (`messages/connect.rs`; DataBrain then uses its go-ora helper),
  an unknown packet during the connect, batch errors and array DML row
  counts (`response/error_info.rs`, `messages/execute.rs`), and an empty
  statement (`Client::execute`; serializing one panicked with the client
  locked). `Statement`'s drop no longer unwraps a lock a panic poisoned
  (that panicked again while unwinding, which aborts the process).
- **XMLTYPE values** (the crate refused them: `UnsupportedDbType`). Decoded
  from the object image as python-oracledb's thin driver does
  (`PendingDbObject::decode_xmltype`): the text itself, or a CLOB locator to
  read it from.
- **Value access** (upstream #90). `Row::take_value`, `DbObject::take_value`
  and `DbCollection::into_values` give the driver's `DbValue` (now exported),
  so a reader can handle every type; `Metadata::described_db_type` tells a
  CLOB, NCLOB or BLOB fetched inline (as LONG) by its own type;
  `Lob::read_whole` reads a LOB in one call (a CLOB read in pieces could
  split a character, upstream #18); `Lob::bfile_name` reads a BFILE's
  directory and file name from its locator.
- **Listener redirects** (upstream #88; `config/connect_string_parser.rs`,
  `parse_redirect_data`; `config/connect_options.rs`,
  `Address::redirected_to`; `src/client/mod.rs`, `connect_phase_one`). The
  redirect's address may come inside a `DESCRIPTION` (or a
  `DESCRIPTION_LIST`, or an `ADDRESS_LIST` in one), as a RAC SCAN listener
  sends it; the first address is used, as python-oracledb and go-ora do.
  Upstream accepted only a bare `ADDRESS` and failed with "invalid
  redirect". Only its host and port are taken: the protocol stays the
  connection's, as python-oracledb does (upstream took the redirect's, so a
  TCPS connection redirected with `PROTOCOL=TCP`, or none, went on in plain
  text). A redirect without the NUL and the connect data after it keeps the
  connection's connect data (go-ora and JDBC do that). An address without a
  `HOST`, or with a bad port, is an invalid redirect (not localhost, not a
  descriptor error), and more than 10 redirects in one connect fail it
  (upstream followed a listener redirecting to itself forever).
- **JSON member order.** `JsonValue::JsonObject` holds its members in a
  `Vec` in the order the value has them; a `HashMap` gave them in another
  order on each run.

Removed from the copy: `tests/`, `examples/`, `doc/` (the user guide, and
its `pub mod guide`), `src/bin/`, CI files, `Cargo.lock`, cargo's packaging
files, the dev-dependencies and the optional Arrow dependencies (the
`arrow` feature is declared empty, so its `cfg` stays valid; it can't be
turned on). The release has no unit tests in `src/`; its integration tests
(`tests/`, against its own test schema) aren't part of the copy.

To update: copy the new release from `~/.cargo/registry`, then apply the
same changes (`git log -p -- vendor/oracledb/src`). Offer them upstream;
drop each once a release has it, and the copy once none is left. The
statement cache stays off in DataBrain (`set_stmtcachesize(0)`) until
upstream #106 (wrong results after another session changes a table) is
fixed.

Security advisories: `cargo deny` matches RustSec advisories against
crates.io packages, so one for oracledb isn't reported while this copy is
used. Check https://rustsec.org/packages/oracledb.html and the upstream
release notes when updating, and before a release.

License: UPL-1.0 OR Apache-2.0 (`LICENSE.txt`, `NOTICE.txt`).
