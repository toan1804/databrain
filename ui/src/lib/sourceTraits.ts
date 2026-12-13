// What each source type is like (quoting, name levels, row limits, query
// language, formatter…), as the backend declares it (`SourceTraits` in
// crates/connector-core/src/traits.rs). The app replaces the built-in copy
// with the backend's list at start (`setSourceTraits`); the copy keeps pure
// helpers and tests working without a backend. A Rust test keeps the copy in
// sync (`UPDATE_SOURCE_TRAITS=1 cargo test -p databrain-connector-core traits`).
import builtIn from "./sourceTraits.json";
import type { SourceTraits } from "./bindings/SourceTraits";
import type { ConnectorKind } from "./types";

// The type is generated from the Rust struct (`cargo test` writes the bindings).
export type { SourceTraits } from "./bindings/SourceTraits";
export type { QueryLanguage } from "./bindings/QueryLanguage";

const FALLBACK: SourceTraits = {
  name: "this database",
  language: "sql",
  parser: "generic",
  dialect_name: "SQL",
  quote: "double",
  upper_folding: false,
  levels: "two",
  whole_path_quotes: false,
  always_qualify_catalog: false,
  catalog_noun: "database",
  table_folder: "Tables",
  view_folder: "Views",
  preview: "sql",
  row_limit: "limit",
  explain: null,
  cost_preview: false,
  cloud: false,
  local: false,
  network: "unknown",
  ssl_setting: false,
  formatter: "sql",
  // As the backend's `STANDARD_SYNTAX`.
  syntax: {
    backslash_escapes: false,
    backslash_in_double_quotes: false,
    backtick: false,
    backslash_in_backticks: false,
    hash_comment: false,
    slash_comment: false,
    brackets: false,
    bracket_doubling: false,
    nested_block_comments: false,
    dash_comment_needs_space: false,
    dollar: "none",
    triple_quotes: false,
    escape_strings: false,
    raw_strings: false,
    q_quotes: false,
    delimiter_directive: false,
    block_end: "none",
    block_starts: [],
    block_objects: [],
    block_on_alter: false,
    trigger_row_binds: false,
    ampersand_vars: false,
    colon_params: true,
  },
  transactions: null,
  load: null,
  change_password: false,
};

let table: Record<string, SourceTraits> = builtIn as unknown as Record<string, SourceTraits>;

/** Use the backend's traits (from `list_connectors`). */
export function setSourceTraits(infos: { kind: ConnectorKind; traits?: SourceTraits }[]): void {
  const next = { ...table };
  for (const i of infos) if (i.traits) next[i.kind] = i.traits;
  table = next;
}

/** Traits of a source type (a neutral SQL default for an unknown kind). */
export function traitsOf(kind: ConnectorKind | string | undefined | null): SourceTraits {
  return (kind && table[kind]) || FALLBACK;
}

/** Kinds whose schema ids may carry a catalog (`catalog.schema`). */
export function kindMayHaveCatalog(kind: ConnectorKind | string): boolean {
  return traitsOf(kind).levels !== "two";
}

/** Kinds that always show catalogs first. */
export function kindIsThreeLevel(kind: ConnectorKind | string): boolean {
  return traitsOf(kind).levels === "three";
}

/** Short engine name for messages and tooltips (`SQL Server`). */
export function engineName(kind: ConnectorKind | string | undefined | null): string {
  return (kind && table[kind]?.name) || kind || FALLBACK.name;
}
