# Searching CLP+ archives

CLP+ archives are searched with [KQL](../reference-json-search-syntax), the same query language used
by CLP-S. Because each log message is parsed into named rules (see
[Terminology](index.md#terminology)), you can query those rule matches directly rather than
substring-matching the whole log message.

CLP+ archives are searched with the same `clp-s s` command as regular `clp-s` archives (see
[Search](../core-clp-s.md#search)); no CLP+-specific flag is needed. The sections below cover the
query and projection features specific to CLP+ archives.

## Querying leaf rule matches

Each leaf rule is a column addressed by its dotted path. Given a log shape of
`blk_%block_id.num%_%block_id.gen_stamp%` on the `message` field:

```shell
# Exact match on a leaf rule
./clp-s s /mnt/data/archives 'message.block_id.gen_stamp: 5660'

# Wildcards
./clp-s s /mnt/data/archives 'message.block_id.gen_stamp: 566*'

# Numeric comparison; matches that look like numbers are stored as numbers
./clp-s s /mnt/data/archives 'message.block_id.num > 1073746400'

# Existence
./clp-s s /mnt/data/archives 'message.block_id.num: *'

# Combine with AND/OR, like any KQL query
./clp-s s /mnt/data/archives \
    'message.block_id.num: 1073746400 and message.block_id.gen_stamp: 566*'
```

## Matching rule shapes with `shape()`

`shape(column)` matches against the shape rather than the leaf rule matches, which is useful for
finding all log messages of a given form regardless of the matches they carry.

```shell
# Log messages whose log shape contains this static text
./clp-s s /mnt/data/archives 'shape(message): "*to MEMORY*"'

# Log messages containing a block_id whose rule shape starts with blk_
./clp-s s /mnt/data/archives 'shape(message.block_id): "blk_*"'
```

A shape only exists where `column` is a structurized text field or a parent rule, so a `shape()`
filter can't match any other log event, whether or not it is negated:
`NOT shape(message): "*to MEMORY*"` matches the log events whose `message` has a shape that doesn't
match, and `NOT shape(message): *` matches nothing. Likewise, a `shape()` filter on a column that
has no shape anywhere, such as a leaf rule or a number, matches nothing.

`shape()` may be used both as a filter and as a [projection](#projections).

`shape()` and `decompose()` require an archive compressed with `--flavour clpp`; using them on any
other archive or on a KV-IR stream is an error.

## Wildcards in column names

A `*` in place of a column name matches every column at that position, and the query is the union of
the results from each. Every matched column behaves exactly as if you had written its full dotted
path. Therefore, a wildcard that reaches a log message or a parent rule searches that log message
or parent rule, any child parent rules, and any child leaf rules.

:::{note}
Because a wildcard can reach a log message or a parent rule, `message.*` and `message.block_id.*`
take on the text queries described in
[Filters that require an opt-in build](#filters-that-require-an-opt-in-build). Wildcards that
resolve only to leaf rules, such as `message.*.gen_stamp`, are unaffected.
:::

## Filters that require an opt-in build

Filtering on the *text* of a log message or a parent rule match requires **query decomposition**:
working out which combinations of leaf rule matches could produce the queried text.

:::{warning}
Query decomposition is still under development and is **not yet reliable**. It is disabled by
default, and running one of these queries against a default build aborts the search with an error.
To enable it, build with `-DCLP_BUILD_CLPP_DECOMPOSITION=ON`.
:::

| Query                                                          | Default build | Needs decomposition |
| -------------------------------------------------------------- | :-----------: | :-----------------: |
| `message.block_id.gen_stamp: 566*` (leaf rule match)           |      yes      |          no         |
| `message.*.gen_stamp: 566*` (leaf rule wildcard)               |      yes      |          no         |
| `shape(message): "*to MEMORY*"` (log shape)                    |      yes      |          no         |
| `shape(message.block_id): "blk_*"` (rule shape)                |      yes      |          no         |
| `message: *` (existence)                                       |      yes      |          no         |
| `message: "*blk_1073746491_5667*"` (log message text)          |       no      |         yes         |
| `message.block_id: "*blk_*"` (parent rule match text)          |       no      |         yes         |
| `message.block_id.*: *blk*` (wildcard reaching a parent rule)  |       no      |         yes         |
| `message.*: "566"` (wildcard reaching the log message)         |       no      |         yes         |

Everything else (i.e. projection, compression, and extraction) is unaffected by this flag.

:::{note}
`--ignore-case` is ignored when filtering on log message text. Those queries are always
case-sensitive. It works as expected for `shape()` filters and parent rule match text queries.
:::

## Projections

`--projection` selects which parts of a result to output, and must come after all positional
arguments. Alongside plain column names, two functions are available:

* `shape(column)` outputs the shape.
* `decompose(column)` outputs the shape plus every leaf rule match beneath the column.
  Note, `decompose(X)` implies `shape(X)`.

Both require a log message or parent rule column. Projecting either onto a column that is neither
in the archive being searched, such as a leaf rule, is an error:

```text
shape(<col>) can only be applied to StructurizedText or ParentRule columns; no StructurizedText or
ParentRule nodes match "message.block_id.gen_stamp".
```

`decompose()` is projection-only; it cannot be used as a filter.

### Column syntax

Single-quoting each `--projection` argument is recommended so the shell passes it through
unchanged.

A plain column is written as a key path, without any KQL quoting — spaces are part of the name:

```shell
--projection 'my key'      # the key "my key"
--projection 'a.b'         # the key "b" nested in "a"
--projection 'a\.b'        # the key "a.b"
```

Inside `shape(...)` or `decompose(...)`, the column is written exactly as it would be in a query,
so names containing spaces or special characters are double-quoted:

```shell
--projection 'shape(message)'
--projection 'shape("my key")'
--projection 'message' 'decompose("message.my field")'
```

An argument shaped like a function call that doesn't parse (unknown function, unquoted space,
trailing text) is an error. To project a plain column whose own name looks like a function call,
escape the parenthesis: `'foo\(bar\)'`.

:::{warning}
Avoid double-quoting at the shell. `"shape("my key")"` is split by the shell into `shape(my` and
`key")`, and no quotes reach `clp-s`.
:::

### Output format

Without `--projection`, a CLP+ log message is emitted as its reconstructed original text. With a
projection, each log message (or parent rule match) is emitted as a JSON object whose fields each
come from a projection.

* `text` is the reconstructed original text. It is present when the message (or parent rule) itself
  is projected.
* `shape` is the log shape, or the rule shape when projected at a parent rule.
* Leaf rule matches are one array per leaf rule, since a leaf rule may match several times per log
  message.
* Parent rules are one array per parent rule, holding one object per parent rule match.

The examples below use a log message with the log shape
`blk_%block_id.num%_%block_id.gen_stamp%` and the leaf rule matches `1073746484` and `5660`.

| `--projection`                                 | Output                                                                                                   |
| ---------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| *(omitted)*                                    | `{"message": "blk_1073746484_5660"}`                                                                     |
| `message`                                      | `{"message": {"text": "blk_1073746484_5660"}}`                                                           |
| `shape(message)`                               | `{"message": {"shape": "blk_%block_id.num%_%block_id.gen_stamp%"}}`                                      |
| `decompose(message)`                           | `{"message": {"shape": "...", "block_id": [{"num": [1073746484], "gen_stamp": [5660]}]}}`                |
| `message shape(message)`                       | `{"message": {"text": "...", "shape": "..."}}`                                                           |
| `message decompose(message)`                   | `{"message": {"text": "...", "shape": "...", "block_id": [...]}}`                                        |
| `message.block_id`                             | `{"message": {"block_id": [{"text": "blk_1073746484_5660"}]}}`                                           |
| `message.block_id.gen_stamp`                   | `{"message": {"block_id": [{"gen_stamp": [5660]}]}}`                                                     |
| `message.block_id message.block_id.gen_stamp`  | `{"message": {"block_id": [{"text": "...", "gen_stamp": [5660]}]}}`                                      |
| `shape(message.block_id)`                      | `{"message": {"block_id": [{"shape": "blk_%block_id.num%_%block_id.gen_stamp%"}]}}`                      |
| `decompose(message.block_id)`                  | `{"message": {"block_id": [{"shape": "...", "num": [1073746484], "gen_stamp": [5660]}]}}`                |
| `message.block_id decompose(message.block_id)` | `{"message": {"block_id": [{"text": "...", "shape": "...", "num": [...], "gen_stamp": [...]}]}}`         |
| `message decompose(message.block_id)`          | `{"message": {"text": "...", "block_id": [{"shape": "...", "num": [...], "gen_stamp": [...]}]}}`         |

Three noteworthy details:

* **`decompose()` applies only where you put it.** `decompose(message.block_id)` outputs `block_id`
  and everything under it, but does not add `message.text` or `message.shape`, and does not output
  other parent rules in the log message. To get the text as well, project both, as in the last row.
* **`decompose()` reaches all the way down.** Applied to a log message, it emits every leaf rule
  match at every nesting depth, cascading through nested parent rules.
* **Fields an event doesn't have are omitted**, as with any `clp-s` projection, along with any
  enclosing object that would otherwise be empty. With `message.block_id`, an event that has no
  `block_id` match is emitted as `{}`. Parent rule arrays keep one element per match, so a match
  that lacks a projected leaf rule is emitted as `{}` within the array.

### Examples

```shell
# Shape only
./clp-s s /mnt/data/archives 'message.block_id: *' \
    --projection "shape(message)"

# Full structural breakdown
./clp-s s /mnt/data/archives 'message.block_id: *' \
    --projection "decompose(message)"

# Original text alongside the breakdown
./clp-s s /mnt/data/archives 'message.block_id: *' \
    --projection "message" "decompose(message)"
```

:::{note}
Projection applies to search only. `clp-s x` always extracts the original log message text.
:::

## Archive statistics

Three queries report archive metadata instead of log events. All work on both CLP+ and regular
`clp-s` archives. Each output line carries an `archive_id` so results from multiple archives can be
told apart.

```shell
./clp-s s /mnt/data/archives 'stats.archives'
./clp-s s /mnt/data/archives 'stats.log_shapes'
./clp-s s /mnt/data/archives 'stats.schema_tree'
```

`stats.archives` — one line per archive:

```json
{"archive_id": "...", "num_log_shapes": 1024, "num_vars": 58211}
```

`stats.log_shapes` — one line per log shape, with the number of log messages sharing it:

```json
{"archive_id": "...", "id": 0, "count": 275, "shape": "blk_%block_id.num%_%block_id.gen_stamp%"}
```

`stats.schema_tree` — one line per archive, listing every schema-tree node. Each node has `id`,
`parent_id`, `key`, `type`, `count`, and `children`.

:::{note}
For regular `clp-s` archives, `num_log_shapes` counts log types, and `stats.log_shapes` reports each
log type without a `count` (shape counts are only stored in archives compressed with
`--flavour clpp`).
:::

:::{note}
`stats.schema_tree` omits the node `count` field for archives older than version 0.6.0, which don't
store node counts.
:::
