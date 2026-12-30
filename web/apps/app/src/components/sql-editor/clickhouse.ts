import { autocompletion } from "@codemirror/autocomplete";
import type { Completion, CompletionContext, CompletionResult } from "@codemirror/autocomplete";
import { SQLDialect, sql } from "@codemirror/lang-sql";
import type { SQLNamespace } from "@codemirror/lang-sql";
import type { Extension } from "@codemirror/state";
import { Decoration, ViewPlugin } from "@codemirror/view";
import type { DecorationSet, EditorView, ViewUpdate } from "@codemirror/view";
import type { SqlTableOutput } from "@scry/api/model";
import { placeholdersOf } from "#/lib/sql-placeholders";

// The words are written as ClickHouse spells them: its functions and types are case-sensitive,
// where lang-sql matches a word's lowercase form, so the dialect gets the lowercase list and a
// completion gets its word back through `SPELLINGS`.
const KEYWORDS =
  "select from where prewhere final sample group by order having limit offset fetch with totals rollup cube fill interpolate window qualify settings format into union all distinct except intersect as and or not in global between like ilike is null case when then else end asc desc nulls first last join inner left right full outer cross semi anti any asof array on using exists interval over partition rows range unbounded preceding following current row true false explain cast";

const TYPES =
  "String FixedString UInt8 UInt16 UInt32 UInt64 UInt128 UInt256 Int8 Int16 Int32 Int64 Int128 Int256 Float32 Float64 Decimal Decimal32 Decimal64 Decimal128 Decimal256 Bool Date Date32 DateTime DateTime64 UUID IPv4 IPv6 Enum8 Enum16 Array Tuple Map Nullable LowCardinality JSON";

const FUNCTIONS =
  "count sum avg min max any anyLast uniq uniqExact uniqCombined quantile quantiles quantileExact quantileTDigest median stddevPop stddevSamp varPop varSamp groupArray groupUniqArray argMax argMin topK countIf sumIf avgIf minIf maxIf uniqIf anyIf toDate toDateTime toDateTime64 toStartOfInterval toStartOfMinute toStartOfHour toStartOfDay toStartOfWeek toStartOfMonth toUnixTimestamp toUnixTimestamp64Nano fromUnixTimestamp64Nano formatDateTime dateDiff dateAdd dateSub now now64 today yesterday toString toInt32 toInt64 toUInt32 toUInt64 toFloat64 toDecimal64 toUUID ifNull coalesce if multiIf nullIf assumeNotNull isNull isNotNull length empty notEmpty lower upper lowerUTF8 upperUTF8 lengthUTF8 substring substringUTF8 position positionCaseInsensitive startsWith endsWith match like extract replaceAll replaceOne replaceRegexpAll replaceRegexpOne splitByChar splitByString concat concatWithSeparator trim trimBoth trimLeft trimRight reverse arrayJoin arrayMap arrayFilter arrayExists arrayAll arrayCount arrayElement arraySum arraySort arrayDistinct arrayConcat arrayStringConcat has hasAny hasAll indexOf mapKeys mapValues JSONExtractString JSONExtractInt JSONExtractUInt JSONExtractFloat JSONExtractBool JSONExtractRaw JSONExtract JSONHas JSONLength tuple tupleElement round floor ceil abs sqrt exp log log2 log10 pow intDiv modulo greatest least hex unhex sipHash64 cityHash64 toTypeName runningDifference neighbor row_number rank dense_rank lagInFrame leadInFrame";

/** Each word as ClickHouse spells it, by its lowercase form. */
const SPELLINGS: ReadonlyMap<string, string> = new Map(
  [KEYWORDS, TYPES, FUNCTIONS].flatMap((words) =>
    words.split(" ").map((word): [string, string] => [word.toLowerCase(), word]),
  ),
);

/** ClickHouse's SQL, as far as the readers' `SELECT`s go; a `{name:Type}` placeholder is a token. */
const CLICKHOUSE = SQLDialect.define({
  keywords: KEYWORDS,
  types: TYPES.toLowerCase(),
  builtin: FUNCTIONS.toLowerCase(),
  backslashEscapes: true,
  hashComments: true,
  identifierQuotes: '`"',
  caseInsensitiveIdentifiers: true,
});

/** A table of the schema as a completion level: itself, with its columns inside. */
function tableLevel(table: SqlTableOutput): SQLNamespace {
  const self: Completion = {
    label: table.name,
    type: "class",
    detail: table.engine,
    ...(table.comment === undefined ? {} : { info: table.comment }),
  };
  return { self, children: table.columns.map((column) => columnCompletion(column)) };
}

function columnCompletion(column: SqlTableOutput["columns"][number]): Completion {
  return {
    label: column.name,
    type: "property",
    detail: column.type,
    ...(column.comment === undefined ? {} : { info: column.comment }),
  };
}

/** The word before the cursor, which a column's completion replaces. */
const WORD = /\w*/u;
/** A table a statement reads: the name after `FROM` or `JOIN`. */
const READ_TABLE = /\b(?:from|join)\s+`?([A-Za-z_]\w*)/giu;

/**
 * A completion source for the columns of the tables the text reads, anywhere in the statement,
 * since `SELECT ses` names its columns before the `FROM` that says which table they are of.
 */
function columnSource(tables: readonly SqlTableOutput[]) {
  return (context: CompletionContext): CompletionResult | null => {
    const word = context.matchBefore(WORD);
    if (word === null || (word.from === word.to && !context.explicit)) return null;
    const read = new Set(
      [...context.state.doc.toString().matchAll(READ_TABLE)].map(([, name]) => name),
    );
    const options = tables
      .filter((table) => read.has(table.name))
      .flatMap((table) => table.columns.map((column) => columnCompletion(column)));
    return options.length === 0 ? null : { from: word.from, options, validFor: WORD };
  };
}

const PLACEHOLDER_MARK = Decoration.mark({ class: "cm-sql-parameter" });

/** The marks of the placeholders the scanner finds in the text, as the parameter rows read them. */
function marksOf(view: EditorView): DecorationSet {
  return Decoration.set(
    placeholdersOf(view.state.doc.toString()).map(({ from, to }) =>
      PLACEHOLDER_MARK.range(from, to),
    ),
  );
}

/** Marks each `{name:Type}` placeholder that ClickHouse substitutes, so a parameter reads as one. */
const placeholderMarks = ViewPlugin.define(
  (view: EditorView) => {
    const plugin = {
      marks: marksOf(view),
      update(update: ViewUpdate) {
        if (update.docChanged) plugin.marks = marksOf(update.view);
      },
    };
    return plugin;
  },
  { decorations: (plugin) => plugin.marks },
);

/**
 * ClickHouse SQL for the editor: its keywords, functions and types, the placeholders marked, and
 * completion of `tables` and their columns, each column with its type and comment.
 */
export function clickhouseSql(tables: readonly SqlTableOutput[]): Extension {
  const support = sql({
    dialect: CLICKHOUSE,
    schema: Object.fromEntries(tables.map((table) => [table.name, tableLevel(table)])),
    keywordCompletion: (label, type) => ({ label: SPELLINGS.get(label) ?? label, type }),
  });
  return [
    support,
    support.language.data.of({ autocomplete: columnSource(tables) }),
    autocompletion(),
    placeholderMarks,
  ];
}
