# Rust style

Rules for what rustfmt, Clippy and the compiler cannot check, beyond the shared naming, comment and structure rules in `STYLE.md`. `Cargo.toml` and `clippy.toml` hold the rules a tool enforces. The TypeScript rules are in `web/STYLE.md`.

## Baseline

- Derive every error type with `thiserror`. Only `scry-cli` uses `anyhow`.
- For a real invariant, write `.expect("why this cannot fail")`; Clippy rejects `unwrap()` outside tests. Input never panics (Never).
- Lint exceptions use `#[expect(<lint>, reason = "...")]`; Clippy rejects `#[allow]` and a missing reason. Printing is linted too: `scry-cli` opts in where it writes output.
- Modules: `foo.rs` next to `foo/`, never `mod.rs`.
- Tests: unit tests inline under `#[cfg(test)]`, integration tests in `crates/<crate>/tests/`, fixtures in `crates/<crate>/tests/fixtures/` and synthetic only. A test that needs ClickHouse or Postgres carries `#[ignore = "needs the services"]` and runs with `just test-int <crate>`. Snapshot output with insta and review snapshot changes as behaviour with `cargo insta review`. Integration tests compare values and don't use insta: rust-check doesn't run ignored tests, so its orphan check (`--unreferenced reject`) would reject their snapshots as unreferenced.
- Crates: declare each dependency version once in `[workspace.dependencies]`, when a crate first uses it. Turn default features off only when the defaults pull in something unused (a compression codec, TLS, a clock), and enable extra features in the crate that needs them. Harnesses, connectors and features depend only on stem crates, never on each other.

Write Rust shapes: closed sets as enums, domain strings as newtypes, and data stored once and referred to by index. TypeScript habits (string tags, objects of optional fields, classes with setters) compile in Rust but give up what the type system checks.

A rule marked **(mechanical)** names a pattern that a tool could find from syntax alone. Those are candidates for a future lint.

## Never

Mistakes that are costly once shipped and that the lints don't catch.

- **Never panic on input** (harness files, transcripts, OTLP payloads, spec files, API requests, CLI arguments, environment variables): return an error. `.expect("why this cannot fail")` is for a real invariant only.
- **Never pass input inward unparsed:** parse it once, where it enters, into types that can't hold invalid values (Types 5).
- **Never format a value into SQL text:** bind every value (Libraries: ClickHouse).
- **Never key an `FxHashMap` with values an attacker chooses:** it has no protection against hash flooding, so use std's `HashMap` there.
- **Never create an unbounded channel or queue:** bound it, and decide whether a full one waits or drops and counts (Concurrency 2).
- **Never run blocking or CPU-heavy work on the async runtime** (Concurrency 1).
- **Never spawn a long-running task that can't be stopped:** each one listens to a `CancellationToken` (Concurrency 4).
- **Never retry an operation that isn't idempotent** (`STYLE.md` Retries 2).
- **Never accept unknown keys in a config or spec type:** put `#[serde(deny_unknown_fields)]` on each, never together with `flatten`. Leave it off types that read upstream data, such as harness records (Libraries: serde).
- **Never write a bare `#[instrument]`:** it records every argument with `Debug`, secrets included (Tracing 4).

## Types

1. **Model a closed set of cases as an enum whose variants carry their own data.** Three patterns are enums written as data: a `kind: String`, a struct of `Option` fields that encode a state, and a `match s.as_str()` with literal arms. (mechanical)

   ```rust
   struct Source { kind: String, glob: Option<GlobSet>, sql: Option<String> } // before
   enum Source { Files(GlobSet), Query(Statement) }                          // after
   ```

2. **Replace a `bool` or `Option` argument that callers pass as a literal with an enum, or split the function.** `scan(&repo, true, None)` tells the reader nothing. (mechanical)
3. **Return a named struct when a result has more than one non-trivial part.** A `(Vec<String>, Vec<Vec<String>>)` or a tuple type alias is a struct without field names. (mechanical)
4. **Give each domain identifier a newtype**, as `ExtId`, `StreamName` and `MetricId` do. Session ids, host names and file paths get one too, even with no rule to check, so the compiler stops one kind of ID from passing as another. When the value has rules, keep the field private behind a fallible constructor. When a string operation on a newtype appears twice, make it a method on the newtype.
5. **Parse input once, where it enters, into types that cannot hold invalid values.** Pass only the parsed types inward. A `validate()` that returns `bool` or `Result<()>` is a parser that throws away its result.
6. **Put a precondition in the parameter type and move the check to the caller.** Take `&Session`, not `Option<&Session>` with `let Some(s) = s else { return }` as the first line. A doc comment that says a parameter MUST hold some property ("every row MUST belong to `table`", "`range` MUST start after the cursor") names a missing type: move the rule into a type that only a checked constructor builds.
7. **Return proof instead of a `bool`.** Prefer `Option<&T>`, a parsed value or a slice pattern (`match hits.as_slice() { [] => …, [one] => …, _ => … }`) over `is_empty()` followed by indexing.
8. **Implement std traits instead of ad hoc methods.** Use `FromStr` to parse, `Display` for user-facing text, `TryFrom` or `From` to convert, and `Default` only when a real default exists, in place of a zero-argument `new`. Give each `FromStr` and each conversion of outside input a named error type; `()` fits only a `TryFrom` that narrows an internal enum. Put an enum's string mapping in its own `impl`, never at the call site.
9. **Match your own enums exhaustively.** A `_ =>` arm hides the next variant someone adds. Keep wildcards for foreign types and integers.
10. **Make an out-of-order call a compile error.** Give each state of a multi-step process its own type, and make each transition take `self` and return the next state. A replay `plan()` returns a `ReplayPlan` whose `description()` serves a dry run and whose `apply(self)` writes the new table version, instead of `replay(.., dry_run: bool)`. When the states share most fields and methods, use one type with a marker parameter (`Index<Loaded>`).
11. **Match and destructure instead of probing.** Use `match`, `if let`, `let`-`else`, slice patterns and `matches!` instead of `is_some()` followed by `unwrap`, or a chain of `==` checks. Where every field must be handled, destructure your own struct in full (`let Fix { path, edits } = fix;`), so a new field fails to compile at that site.
12. **Name associated functions by the Rust API guidelines.** `new` and `with_*` construct, `from_*` converts, `as_*` borrows cheaply, `to_*` computes a new value, and `into_*` consumes `self`. (mechanical)
13. **Mark a type `#[must_use]` when dropping it unused loses work**: a plan whose later `apply` does the writing, a staged result, or a guard. Put the attribute on the type, not on the functions that return it.
14. **Put the category word last, and keep one word order across a family.** std writes `ParseIntError` and `ParseFloatError`, never `IntParseError` beside them.
15. **Brand ids of one family with a marker parameter when they share every behaviour.** When several kinds of id have one representation and all the same methods, and values of different kinds travel in one struct or signature, write one `Id<M>` holding `PhantomData<fn() -> M>`, a sealed marker trait, and aliases (`type SessionId = Id<Session>`), so a swapped id fails to compile. Give the family an erased default kind for columns that may point at several kinds, as `EventId<E = AnyEntity>` does, with a `From` that erases a specific kind. Use separate newtypes when the kinds differ in validation or behaviour. Hand-write the trait impls, because `#[derive]` adds a bound on `M`.
16. **Leave `#[non_exhaustive]` off types used only inside the workspace.** Inside the repository, a new variant should break every `match` (rule 9) and a new field every struct literal. Add it only to a type published for outside crates: on an enum outside code reads and must keep compiling as it grows, and on a struct outside code reads but never builds; give such a struct a constructor.

## Ownership and allocation

1. **Borrow what a function only reads. Take ownership of what it stores.** Take `&str`, `&[T]`, `&Path` and `Option<&T>` for reading. Never clone a borrowed parameter inside the callee: take the owned value and let the caller decide.
2. **Return borrowed views from getters** (`&str`, `&[T]`, `Option<&T>`). Return owned values from constructors and builders.
3. **Use concrete types in internal APIs.** Keep `impl AsRef<Path>` and `impl Into<String>` for the few functions with many external callers.
4. **Take a slice in a helper that only iterates, and return `impl Iterator` from a helper whose callers only iterate.** Take `impl IntoIterator` only when callers would otherwise collect a `Vec` just to make the call. Use `[T; N]` for a fixed count, and `Vec::with_capacity` when the length is known before the loop.
5. **Justify a `.clone()` inside a loop with a comment**, or restructure. Cloning a whole map once per item makes the loop quadratic.
6. **Move values out with `std::mem::take`, `Option::take` or `mem::replace`**, not clone-then-clear.
7. **Store immutable strings and lists as `Box<str>` and `Box<[T]>`.** Reach for `Cow` only on a measured path where most inputs pass through unchanged.
8. **Shorten a borrow, split a struct or use `mem::take` to satisfy the borrow checker.** A clone, `Rc` or `RefCell` added only to silence it hides a design problem.
9. **Own the data in a struct that outlives one call.** Give a struct a lifetime parameter only for a short-lived view, such as a cursor over a source buffer or a parser over a borrowed line. Copy what you keep into owned values before the buffer drops.
10. **Give each smart pointer a reason.** Use `Box` for a recursive type, a large and rare enum variant or a `dyn` value, and `Arc` to share immutable data between threads, as `Arc<str>` or `Arc<[T]>`. Use no `Rc` or `RefCell`: tokio tasks need `Send` data, and Data rule 1 replaces the graphs they build.
11. **Derive `Copy` on small plain values and pass them by value.** Index IDs, fieldless enums and spans are `Copy`, so take `SessionIdx`, not `&SessionIdx`. Derive `Clone` on a large type only when a caller needs a second copy.
12. **Write formatted text straight into its destination.** Use `write!` into a `String` or writer, or a `Display` impl, instead of `push_str(&format!(..))` or a temporary `String` that is printed once. (mechanical)
13. **Undo a temporary change in `Drop`.** For a file, a lock or other state outside the value, return a guard, as `MutexGuard` does, so early returns and panics restore it. For a field of `&mut self`, write a method that takes a closure and swaps the field with `mem::replace` around it, named for the state the closure runs in (`while_paused`), since `with_*` names a constructor (Types 12).

## Functions and modules

1. **Push `if`s up and `for`s down.** Decide once outside a loop. Give hot operations a batch signature, such as `check_all(&files)`, so setup runs once instead of once per `check(file)` call.
2. **Group shared state into a struct.** When three or more functions thread the same `&mut Vec<Signal>` or other accumulator, make it a struct with methods. Use one error channel per function: either return the results or push them, never both.
3. **Give each public item one path.** Keep modules private, re-export items one by one, and never use a glob re-export. (mechanical) The one exception is `scry-store`'s `server` module, with one public module per area of the server, such as `monitors` or `replay`, public even before it holds items (an exception to Functions 17 too), so adding an item edits no shared re-export line.
4. **Define a trait only for an open set with two or more real implementations.** Use an enum for a closed set and a concrete type for one case. Use generics inside a crate, and `dyn` when the set is open at run time. At a crate boundary, take `&dyn`, or write a thin generic function that calls a non-generic one, as `std::fs::read` does. Put trait bounds on `impl` blocks and functions, not on struct definitions. For one step that varies per call, take a closure (`impl Fn(&Row) -> bool`) instead of a one-method trait.
5. **Put a function on the type it builds or reads.** Construct a type from its own crate with an associated function (`File::open`), and make a function that mostly reads one of your own types a method. Free functions suit foreign types and operations that take a context first, as in `fn check(ctx: &Context, expr: &Expr)`. (mechanical)
6. **Prefer no accessors.** A field with no rule to protect is `pub`, at the visibility Functions 17 allows: a getter and setter around it add code and protect nothing. A field with a rule is private, read through a getter named after the field (`len()`, never `get_len()`), with `_mut` last for mutable access only where a borrow can't break the rule (`buffer_mut()` on a field whose type keeps its own invariant), and changed only through the checked constructor or a method named for the domain action (`advance_to(position)`, not `set_position(position)`), so every change goes through the code that keeps the rule. `set_x` is only for a plain field that must stay private for another reason. (Rust API Guidelines C-GETTER)
7. **Spell out every field when you build a domain struct.** Keep `..Default::default()` for option and config structs.
8. **Put shared code in the lowest crate that needs it.** A helper used in two crates moves to the lowest stem crate that both depend on. A shared test double goes there too, behind a `test-util` feature.
9. **Write plain code before a macro.** Write a `macro_rules!` only when one block repeats five or more times. Keep it to one level of repetition, with no recursive or token-munching macros, and write no procedural macros.
10. **Name a type for the data it owns, not its role.** Write `Pool`, not `ConnectionManager`, and name no type `Manager`, `Service` or `Factory`; traits are exempt. Implement `Deref` only from a newtype to the view it wraps, as `String` does to `str`. (mechanical)
11. **Return what a function produces instead of filling a `&mut` parameter.** Take `&mut` to change caller-owned data or reuse a buffer. A recursive walk may fill one accumulator, passed first, behind a function that returns it.
12. **Put each `unsafe` block under `#[expect(unsafe_code, reason = "...")]`, with a `// SAFETY:` comment** that names the invariant making it sound. Keep the unsafe part to the one call that needs it.
13. **Compute a derived value inside the value it describes.** When a function takes several arguments that are all parts of one value (a plan, a batch), or a struct stores a count or hash of an input it also receives, take the value and compute the count, hash or key in its own methods, so the parts can't drift apart.
14. **Seal a public trait that other crates use but must not implement.** A marker or capability trait whose implementations the crate owns (id markers, row kinds) gets a private supertrait (`mod sealed { pub trait Sealed {} }`). Never seal a seam that other crates exist to implement.
15. **Write an extension trait only for a foreign type that needs the same domain methods in two or more crates.** Name it `<Type>Ext` and put it in the lowest crate both use. When the value lives in your own structs, write a newtype instead, which can also keep the invariant.
16. **Use an associated type when each implementation picks exactly one type, and a generic parameter when one type implements the trait for several.** A trait used as `dyn` takes neither unless every object names the same type: model a closed set of outputs as an enum.
17. **Keep the public surface minimal.** Make an item `pub` only when another crate uses it now, and `pub(crate)` otherwise. Each `pub use` in `lib.rs` is a contract other crates may lean on: add one only for an item they need.

## Errors

1. **Carry a typed cause, never a string.** Write no `Result<_, String>` and no `map_err(|e| e.to_string())`. Keep the source error in a `#[source]` field. (mechanical)
2. **Put locations and identifiers in error fields, never only in the message.** A message that starts with `"{path}: "` with no `path` field loses the path as data.
3. **Give each operation its own error enum.** Operations that fail in the same ways can share one. One crate-wide enum makes callers match failures that cannot happen.
4. **Use `#[from]` only when every error of that type, at every `?` site, means the same thing.** Otherwise use `#[source]` plus the context that identifies the operand.

   ```rust
   #[error("io error")] Io(#[from] std::io::Error),                              // before
   #[error("cannot read transcript {path}")] Read { path: PathBuf, #[source] source: std::io::Error }, // after
   ```

5. **Make an error's message describe only its own layer.** Expose the cause through `source()`. Never also format the cause into the message, because chain printers would show it twice.
6. **Write error messages as lowercase fragments with no final period** that name the action and its operand: `cannot read transcript x.jsonl`. (mechanical)
7. **Recover at the smallest unit that can still give a correct result** (one record, one file, one source): keep the raw record, count it as malformed in the source's health (or as unmapped when it is well-formed but no rule covers it), and go on. Propagate everything else.
8. **Log an error where you handle it, or return it. Never do both.**
9. **Derive `Debug` on value, error and report types, and `PartialEq`, `Eq`, `Hash` and `Ord` on value types that need comparing or deduplicating.** Comparing `format!("{x:?}")` strings is an equality check by accident.
10. **In `scry`'s commands, give a failure a type and a next step.** What failed and its path, port or session go in an error type's fields, the cause stays below it as its source, and the command to type is `Next`'s own field. `report` in `terminal.rs` alone joins them into the three lines a person reads. A failed step on a file is `.at("cannot read", path)`. (mechanical: `tools/error_policy.py`)

    ```rust
    bail!("port {port} is taken: free it, then run `scry up`")                                   // before
    bail!(Failure::of(TakenPortError { port }, Next::run("free it, then run ", "scry up", ""))) // after
    ```

11. **Decide by an error's type, never by its text.** `error.to_string().contains("denied")` breaks when somebody rewords the message. Downcast to the type and match its variant or kind. Text another program wrote, such as Docker's standard error, is read once, where it arrives, into a variant. (mechanical: `tools/error_policy.py`)

## Data, state and determinism

1. **Store each entity once, in a `Vec` or map owned by one struct, and refer to it by a typed index.** Never build `Rc<RefCell<_>>` graphs or back-pointers.
2. **Keep mutable state on the value that owns it.** Use no `static` or `thread_local!` mutable state. A callback that needs state captures it in its closure. `LazyLock` for an immutable value, such as a compiled pattern, is fine. (mechanical)
3. **Choose maps by what reaches output.** Use `BTreeMap` or `BTreeSet` when sorted order is the output order, `IndexMap` when insertion order is, and `FxHashMap` for lookup only. Remove from an `IndexMap` with `shift_remove`.
4. **Sort by a content-derived total key before results reach output or a snapshot.** Task timing and query plans vary between runs.
5. **Give every query whose rows reach output an `ORDER BY` on a unique key.** ClickHouse and Postgres return rows in no defined order without one.
6. **Derive an identifier from content when a rerun must produce the same id**: a replay must reproduce each `event_id`, and a retry each dedup key, or the same record counts twice. When each creation must be distinct, such as one alert firing per occurrence, generate a random or time-based id at the edge (`scry-cli`, `scry-agent` or `scry-server`), at a call site that carries `#[expect(clippy::disallowed_methods)]` with its reason, and pass it in. Only `scry-cli` reads the environment; the stem crates and every normalizer take clocks and configuration as parameters.

## Expensive work

1. **Do each costly setup once per run, not per row, per subject or per evaluation.** Costly setup includes opening a repository or connection, creating a temporary directory, compiling a pattern and reading a file. A repeat needs a comment that says why.
2. **Write in batches.** A ClickHouse insert carries thousands of rows, never one row per call; Postgres writes that belong together share one transaction.
3. **Compile patterns once, at load time.** For many patterns, prefilter with one aho-corasick automaton over their literal keywords and run only the patterns it hits. Ask for only what you need: `is_match` costs less than `find`, and `find` less than `captures`.

## Concurrency

1. **Keep blocking work off the async runtime, and pick the tool by how long the work runs.** File and network I/O use tokio's async APIs. A short, bounded blocking call, such as compressing one batch, runs in `spawn_blocking`. Its pool grows to 512 threads and then queues without limit, and `tokio::fs` calls wait in that same queue, so limit CPU-heavy parallelism: take a `Semaphore` permit before each `spawn_blocking`, or give data-parallel work, such as parsing every file of a backfill, to rayon. A worker that runs for the whole life of the process gets its own thread from `std::thread::spawn`. A started `spawn_blocking` task can't be aborted and runtime shutdown waits for it, so a long CPU loop checks the `CancellationToken` between chunks.
2. **Bound every channel and queue**, and decide what happens when it is full: wait (backpressure) or drop and count. An unbounded channel turns a slow consumer into memory growth.
3. **Hold no `std::sync::Mutex` guard across an `.await`.** Share read-only inputs as `Arc<T>`; give mutable state one owning task that others message.
4. **Make every task cancellable.** Long loops check a `CancellationToken` or sit in `select!` with it, and a cancelled task leaves its cursor where the last acknowledged write left it.

## Tracing

1. **Emit `tracing` spans at phase boundaries in library crates**: capture, sanitize, export, normalize, replay and each query. Only `scry-cli` depends on `tracing-subscriber`, writes to stderr and reads `RUST_LOG`.
2. **Give spans static names and put identifiers in fields.** Use `normalize` with `stream = %name`, never `format!("normalize {name}")` as the name.
3. **Record data as structured fields and keep the message a fixed phrase**: `debug!(stream = %name, row_count = n, "batch normalized")`. (mechanical)
4. **Write `#[instrument(skip_all, fields(..))]`, at the default `info` level on the phase boundaries of Tracing 1 and at `level = "debug"` for detail inside them.** A bare `#[instrument]` records every argument with `Debug`, which can dump whole transcripts. The usual production filter, `RUST_LOG=info`, disables `debug` spans, so a `warn!` inside a phase whose span is at `debug` prints without that phase's fields. (mechanical)
5. **Use `debug` and `trace` for events in library crates.** A problem the user must see reaches them as data (source health, an unmapped count, an API error), never only as a log line.
6. **Keep disabled events cheap.** Put no `format!`, `to_string()` or `collect()` in event arguments. A spawned task does not inherit the current span: attach it with `.instrument(span)`.
7. **Skip the `log` crate in new code, and a metrics crate for counts the user must see.** tracing-subscriber still collects dependencies' `log` records through `tracing-log`, and a count the user must see belongs in source health or an API response (Tracing 5).

## Libraries

A crate earns its place by the test in `STYLE.md` Dependencies. In Rust that means it removes code scry would otherwise maintain (derives, retries with backoff, argument parsing), does what scry can't reasonably write (property tests, snapshot review), speaks an interface other crates already use (errors, tracing, serde), or brings a speed-up a profile shows; another way to do what std or a present crate does fails it. Features unify across one build: a feature any crate in the build enables is on for every crate, so leaving a feature off can't keep an API out of a library crate. Keep it out with `clippy.toml`'s `disallowed-methods`, as the clock reads are.

### std

Collect fallible iterators into `Result<Vec<_>, _>`. Use `Option` and `Result` combinators (`map`, `and_then`, `ok_or_else`, `unwrap_or_default`, `is_some_and`) when one expression covers both cases, and `match` or `let`-`else` when a case has its own logic. Group with `entry(k).or_default()`. Filter and sort in place with `retain`, `extract_if`, `sort_by_cached_key` and `chunk_by`. Handle paths with `Path` and `OsStr` methods, never string operations. Return `ExitCode` from `main`.

### thiserror and anyhow

Derive every error type a caller may match with thiserror: it writes the `Display`, `Error::source` and `From` impls, and a `Path` or `PathBuf` field formats with `{path}` directly. anyhow is for errors that are reported, never matched, so it stays in `scry-cli`: add context at each `?` with `.with_context(|| format!("cannot lock {DOWN_LOCK}"))`, report once at the top of `main` with `{error:#}`, which prints the whole cause chain on one line, and return `ExitCode`.

### serde

Put `deny_unknown_fields` and `rename_all` on every spec and config type, and never combine `deny_unknown_fields` with `flatten`. Use externally tagged enums or `tag = "kind"`, never `untagged`: its only error is "did not match any variant". Harness records are the exception: they are parsed leniently, because the raw line is kept anyway. Write config files a person edits, such as `config.toml`, in TOML with the `toml` crate. When a struct borrows from its input (zero-copy deserialisation, Patterns for later), borrow strings as `Cow<'a, str>` with `#[serde(borrow)]`: a `&'a str` field fails to deserialise a JSON string that holds an escape.

### clap

Model fixed choices as `ValueEnum` and paths as `PathBuf`. Declare exclusive flags with `#[group(multiple = false)]` or `conflicts_with`, not runtime checks. Keep one test that calls `Cli::command().debug_assert()`. Read an environment override through the argument (`#[arg(long, env = "SCRY_CONFIG")]`), so it is parsed with the rest of the command line.

### Async traits

An `async fn` in a trait can't be called through `dyn`. Put `#[async_trait]` on a trait that is used as a trait object (`Source`, `Harness`) and on each of its impls; harness and connector crates take the macro from `scry-pipeline`'s re-export, so they depend only on stem crates. A trait that is never a trait object and never leaves its crate may use a native `async fn`.

### Time and JSON

Hold instants as `chrono::DateTime<Utc>`; the `clickhouse` crate, sqlx and utoipa all read and write it. In `scry-store`'s ClickHouse row structs, write a `DateTime64(9)` field with `#[serde(with = "clickhouse::serde::chrono::datetime64::nanos")]`. chrono is declared with `default-features = false, features = ["std", "serde"]`; only `scry-server`, which reads the time, adds `clock`. Never add `time` beside chrono. Parse JSON with serde_json into typed structs; reach for `serde_json::Value` only where the shape is open, such as an `attributes` map.

### ClickHouse

Write each planned range to each target table as one `Insert` carrying `.with_setting("insert_deduplication_token", ..)`. Never enable the crate's `inserter` feature: it ends a batch on a timer, so a retried range can be cut differently and counted twice. Bind values with `Query::param` and `{name:Type}` placeholders; never format a value into SQL text. Bind an instant as nanoseconds, `fromUnixTimestamp64Nano({start_ns:Int64}, 'UTC')`: ClickHouse rejects chrono's RFC 3339 text for a `DateTime64` parameter. Row structs that derive `clickhouse::Row` live in `scry-store`, one per table, built from the `scry-schema` type with `From`, so no harness compiles the database client. Call `clear_cached_metadata()` after a migration, because the client caches each table's schema for validation. The crate is built with `default-features = false`, which leaves its `lz4` compression out: keep it out while ClickHouse runs on the same host as the server, where compression costs CPU and saves no transfer time.

### sqlx

Write queries with `sqlx::query_as::<_, T>()` and `#[derive(FromRow)]`, not the `query!` macros: the integration tests run every query against real Postgres, which is the check the macros would add.

### Retries and shutdown

Retry with `backon`, with a `when` that retries only errors that can pass. The agent's forward retries a collector refusal (`Unavailable`, HTTP 503) or a timeout, and never a too-large reply (`ResourceExhausted`, HTTP 413), whose record takes the placeholder path. `scry up`'s wait for Docker and the stores retries connection-refused and not-ready errors. Stop tasks with `tokio_util::sync::CancellationToken` and wait for them with `TaskTracker`. `TaskTracker` only waits until every task has exited; when the caller needs each task's result as it finishes, or must stop the rest on the first error or panic, use `tokio::task::JoinSet`, whose `join_next` returns tasks in finishing order and whose drop aborts the tasks still running.

### tokio

Use tokio where a crate waits on many sockets, files, timers or child processes at once, and enable in each crate's `Cargo.toml` only the features it uses, as the member crates do. Connect stages that run at different rates with a bounded channel (Concurrency 2). Make each `select!` branch a cancel-safe future (`recv` is): the arm body runs to completion, so the work goes in the body, not in a branch. `send().await` waits when the channel is full; `try_send` lets the producer drop and count. Await each stage's handle and handle its `Result`: a dropped handle drops the error.

### regex and aho-corasick

Use regex for patterns: it runs in linear time, so a crafted input can't make it backtrack. Compile once, at load time (Expensive work 3). The sanitizer's patterns are ASCII by intent, so build them with `RegexBuilder::unicode(false)` over `regex::bytes`: Unicode classes (`\w`, `\d`, `\b`) can make a compiled pattern many times larger. For one or two literals, `str::contains` or `memchr::memmem` is enough; aho-corasick finds many literals in one pass. A `RegexSet` says which patterns match, not where, and keeps one bounded cache where N separate `Regex` values keep N caches of up to about 2 MiB each, so it suits a large list when only which matched matters; when positions matter, prefilter with aho-corasick and run the `Regex` of each pattern whose keyword appeared.

### proptest

Use proptest for property tests (Tests 6): a hand-written parser never panics on arbitrary input, `decode(encode(x)) == x`, an invariant holds for any input. It is declared with `default-features = false, features = ["std"]`, which roughly halves the crates it pulls. Skip quickcheck (weaker shrinking, no regex strategies) and bolero (it pays off only with its fuzz engines).

## Tests

1. **Define each test helper once**, in a `#[cfg(test)]` module or a `test-util` feature, not once per test file.
2. **Create temporary files only through `tempfile`**, and bind the guard to a named variable for the whole test: `let dir = tempdir()?; let root = dir.path();`. The directory is deleted when the guard drops.
3. **Compare values or snapshots, never `Debug` text** in expected values.
4. **Build fixtures with typed builders or literal files**, not `.replace()` on YAML strings, which breaks silently when indentation changes.
5. **Snapshot a fixture set with `glob!` or named snapshots.** Unnamed snapshots in a loop are numbered, and the numbers shift when a case is added. Normalise unstable output with insta `filters` or `redactions`.
6. **Give every hand-written parser of outside input a proptest that it never panics**: arbitrary bytes or strings in, a value or a typed error out (REVIEW_RULES rule 8). Parsers derived with serde or clap are exempt; a normalizer's `map`, the tailer's line splitting and the sanitizer are not.
7. **Use each testing tool for its job:** proptest for properties of hand-written parsers (Libraries: proptest), and insta for large or structured output, with rust-check's orphan check (`cargo insta test --unreferenced reject --check`). A parser of untrusted input that needs more than a proptest gets cargo-fuzz, run on a schedule rather than on every push.

## Design review

Review the types and signatures before implementation, and review a finished stack the same way. Answer each question with file and line evidence.

- **Data model:** does each concept have exactly one type, and can any value hold an invalid state? (Types 1, 4, 5, 10)
- **Ownership and moves:** who owns each value, where does it move, and does any function clone what it could borrow or take, and are small values `Copy`? (Ownership 1, 5, 6, 11)
- **Lifetimes and smart pointers:** does a struct with a lifetime outlive one call, and does each `Box` and `Arc` have its reason? (Ownership 9, 10)
- **Mutability:** is every `mut` binding limited to the code that builds the value? (`STYLE.md` Structure 4)
- **API shape:** does each constructor and reader live on its type, is each type named for its data, and does each plan and guard carry `#[must_use]`? (Functions 5, 10, Types 13)
- **Public surface:** is each `pub` item used by another crate, are ids of one family branded, and is each derived value computed by the type it describes? (Functions 13, 17, Types 15)
- **Dispatch and generics:** is each trait an open set, does each crate boundary take `&dyn` or a thin generic wrapper, and are bounds on `impl` blocks? (Functions 4)
- **Pattern matching:** are own enums matched exhaustively, and are values destructured instead of probed? (Types 9, 11)
- **Result and Option:** does each `?` keep the context the caller needs? (Errors 4, std)
- **Iterators and closures:** are transforms chains and side effects loops, with no `Vec` collected only to be iterated, and does a varying step take a closure? (Functions 4, `STYLE.md` Structure 3, Ownership 4)
- **Collections:** do parameters take slices, are frozen lists `Box<[T]>`, and does each map's order match its output? (Ownership 4, 7, Data 3)
- **Cost:** is each setup done once, with no allocation or clone in a hot loop, and does each abstraction compile away, with generics or enums instead of `dyn` on hot paths inside a crate? (Expensive work, Ownership 5, Functions 4)
- **Concurrency:** is shared data `Send` and `Sync` without locks? (Concurrency)
- **Later patterns:** would a pattern from the next section remove code, a runtime check or a measured cost?

## Patterns for later

These patterns cost more than the current code needs. Reach for one when its trigger appears. A pattern that needs a new crate passes the Libraries test first: check std, then a crate already in `Cargo.lock`, then the candidate's maintenance, RustSec advisories and licence (`cargo deny check`) and its cost (`cargo tree`), and get it approved before adding it.

| Pattern | Reach for it when |
| --- | --- |
| Typestate with a marker parameter | states share most fields, and a wrong order must not compile |
| Arena allocation | many small nodes live and die together |
| Typed index vectors | a `Vec` is indexed by a domain ID |
| String interning | the same keys are hashed and compared many times |
| Bit sets | sets of small dense IDs are unioned in a loop |
| Worklist to a fixpoint | results depend on each other through cycles |
| Incremental queries (salsa) | an edit must re-derive only what depends on it |
| Enum dispatch | a closed set needs one interface, and `dyn` shows in a profile |
| `Cow<'a, str>` | most inputs pass through unchanged on a measured path |
| `SmallVec` | lists are usually short, and their allocation shows in a profile |
| Zero-copy deserialisation | large inputs parse on a hot path (the field form is in Libraries: serde); convert to owned types before the input buffer drops |
| Lending iterators (GATs) | an iterator yields borrows of its own buffer, and generic code consumes several such types; for one type, write an inherent `next_*` method |
| Channels between stages | producers and consumers run at different rates |
