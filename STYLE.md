# Style

The rules both languages share that no formatter, linter or compiler checks: naming, comments, structure, exceptions to the checks, retries, security and dependencies. Each language's style file holds the rules only that language has. The configs in `Cargo.toml`, `clippy.toml`, `web/vite.config.ts` and the tsconfig files hold the rules a tool enforces.

Read this file and the style file of each language you work in before implementing and before any style review, and name both in the prompt of every subagent that writes or reviews code.

| Language | Style file | Lint config |
|---|---|---|
| Rust | `crates/STYLE.md` | `Cargo.toml` (`[workspace.lints]`), `clippy.toml` |
| TypeScript | `web/STYLE.md` | `web/vite.config.ts` (Oxlint), `web/tsconfig.base.json` |

Each rule gives its reason and an example in each language. A rule marked **(mechanical)** names a pattern that a tool could find from syntax alone; those are candidates for a future lint.

Where existing code follows a clearly worse pattern than a rule here, use the better pattern in the code you change and say why in the pull request. Leave untouched code as it is and mention it instead.

## Naming

A reader sees a name at every use and its definition only once, so the name has to say what the thing is and what it does, in the words of the project's vocabulary (Naming 4).

1. **Name a value for what it is in the domain, not its container.** `data`, `info`, `item`, `value`, `result`, `tmp`, `handle` and `process` say only that something exists, so they fit a scope a few lines long. Rust: `let sessions = load_sessions(dir)?;`, not `let data = …`. TypeScript: `SessionTimeline` and `useQuotaRunway`, not `DataTable2` and `useData`.
2. **Name the exact concept, not a broader one it belongs to.** A broad name sends the reader into the body to learn what the function does. Rust `fn dedupe_ranges(ranges: &mut Vec<Range>)`, which changes its argument, and TypeScript `dedupedRanges(ranges)`, which returns a new array; not `process_ranges` or `processRanges`.
3. **Use one word per concept and one concept per word.** A synonym makes a reader look for a difference that isn't there, and a homonym hides one that is. Once a stored read position is a `cursor`, no module calls it an `offset` or a `checkpoint`, and `cursor` means nothing else. Rust `struct ReadCursor` and `fn cursor_for(stream)`; TypeScript `cursorFor(stream)`.
4. **Check a new domain word against "Vocabulary" in `AGENTS.md`, and add a new concept's term there.** Two developers choose the same name for a concept only rarely, so the shared words have to be written down. A type for an agent tool is a `Harness` in Rust and `harness` in a TypeScript union, as that section defines it, never an `Agent` in one crate and a `Client` in another.
5. **Make a name promise no more and no less than the code does.** Callers decide from the name whether a call is cheap, safe to repeat and free of I/O. `connect`, `load` and `fetch` do I/O; `as_*` and accessors are cheap and can't fail; a function named for one step does only that step. Rust: `fn parse_header(line: &str) -> Result<Header, ParseHeaderError>` doesn't also write the row. TypeScript: `sortedRows(rows)` doesn't fetch.
6. **Name a function without side effects with a noun phrase, a function with effects with an imperative verb, and an expensive or remote read with a verb.** The form tells the reader whether calling it twice is safe and cheap. Predicates (Naming 9) and the conventional conversion and constructor prefixes (`parse`, `to_*`, `as_*`, `from_*`, `new`) keep their forms. Rust: `fn row_count(&self)`, `fn flush(&mut self)`, `async fn fetch_lag(&self)`. TypeScript: `relativeAge(ms)`, `invalidateLag()`, `computeRunway(usage)`.
7. **Make the return type agree with the name.** A plural returns a collection, `is_` and `has_` a bool, `to_`, `into_` and `parse` the converted value, and `set_` nothing. When they disagree, the reader's guess from the name is wrong. Rust: `fn parse_header(line: &str) -> Result<Header, ParseHeaderError>`, not `-> bool`. TypeScript: `sessions(): Session[]` and `isStale(row): boolean`, not a `sessions()` that returns a count.
8. **Keep a name, its type and its comment saying the same thing, and name a stateful type for every state it reaches.** A contradiction leaves the reader to guess which one is true. Rust: an `is_loading: bool` that stays `true` after an error is a status enum with one variant per state. TypeScript: an `isLoading` that stays `true` after an error is a `status` union.
9. **Name booleans and the functions that return them as questions (`is_`, `has_`, `can_`), and never negated.** `if !is_not_ready` makes the reader undo two negations. Rust `is_stale`, `has_rows`; TypeScript `isStale`, `hasRows`, `canRetry`; not `not_ready` or `noCache`.
10. **Put the unit in the name when the type doesn't carry it.** A bare `timeout` invites a seconds-for-milliseconds bug. Rust `timeout_ms: u64`, or a `Duration`, which carries it; TypeScript `timeoutMs`, `refetchIntervalMs`, `sizeBytes`.
11. **Name bounds with fixed pairs: `start` and `end` are half-open, `first` and `last` are inclusive, and the pairs never mix.** Readers infer from the words whether the end is included. Rust `start..end` and `first..=last`; TypeScript `{ start, end }` with `end` excluded.
12. **Put computed-value qualifiers (`max`, `min`, `count`, `total`, `sum`, `avg`) last, so a family sorts together, and keep one word order across it.** An adjective that says which value it is (`raw_rows`, `pending_ranges`) stays in front. Rust `lag_max`, `lag_min`, `row_count`; TypeScript `lagMax`, `rowCount`. Put a category word (`Error`, `Props`) where the language's standard library and generated code put it: Rust's like std's `ParseIntError` (`ParseHeaderError`, `InvalidSpecError`), TypeScript's like the generated `LagQueryError` and `MetricQueryError`; keep one order within each language.
13. **Don't repeat what the receiver, type or module already says.** The context is in front of the reader at every use. Rust `Session::id` and `store::Pool`, not `session_id` on `Session` or `store::StorePool`; TypeScript `session.id`, not `session.sessionId`. Review checks this; clippy's `module_name_repetitions` stays allowed in `Cargo.toml`.
14. **When the type is weak (`&str`, `u64`, `string`, `number`), let the parameter name carry the role.** The type doesn't say which string or which number. Rust `fn tag(rule_id: &str, line_number: u64)`; TypeScript `sessionUrl(sessionId: string)`.
15. **Let a name's length follow its scope, and use single letters only for short, conventional roles.** A closure variable lives for one line; a module item is read everywhere. Rust `rows.iter().map(|r| r.id)` and `pending_ranges` across a function; TypeScript `rows.map((r) => r.id)` and `pendingRanges`.
16. **Write whole words, and abbreviate only established terms** (`id`, `url`, `ms`), never a project-coined one. Whole words are read faster than abbreviations. Rust `normalizer`, not `nrm`; TypeScript `lagThreshold`, not `lagThld`.
17. **Use no numeric suffixes and no near-twin names in one scope.** `rows2` and `rowsNew` don't say how they differ from `rows`. Rust `raw_rows` and `deduped_rows`; TypeScript `rawRows` and `dedupedRows`.
18. **Treat an `and` in a name, or a name you can't make precise, as a design problem.** Split or redesign the function instead of naming it. Rust `parse_and_store` becomes `parse` and `store`; TypeScript `fetchAndRender` becomes a query and a component.
19. **Name an error variant for the step that failed, not the system it called.** The step tells the reader what went wrong and what to fix. Rust `Read { path, source }`, not `Io(io::Error)` (`crates/STYLE.md` Errors 4); TypeScript `{ failed: "parse-event" }`, not `{ failed: "zod" }`.
20. **Name a test for the behaviour it protects.** A failing test's name is the first line of its bug report. Rust `fn skips_a_range_already_inserted()`, not `fn test_insert_2()`; TypeScript `it("shows the problem's title when the API returns a 404")`, not `it("works")`.
21. **Name a type for one value in the singular.** A plural type name reads as a collection at every use. Rust `enum HarnessKind`, not `HarnessKinds`, for one harness's kind; TypeScript `interface Feature`, not `Features`, for one feature.

## Comments

Code documents itself through its names and types, and every non-obvious choice gets a comment. Comments are concise and precise: one line by default, longer for interface docs and for anything a reader can't follow without it.

1. **Give each public item that other modules use a doc comment** (`///` in Rust, `/** */` in TypeScript) that says what it is, what it guarantees and when it fails, unless its error type already says so. Editors show it on hover, so it is the item's contract. In Rust, `missing_docs` checks that it exists; in TypeScript, write no types in `@param` or `@returns`, since the signature has them.
2. **Write the doc summary in words other than the item's name.** `/// Returns the path.` on `fn path()` and `/** Gets the lag. */` on `getLag` say nothing; say what the path or lag is.
3. **State whichever of these the caller needs: units, inclusive or exclusive bounds, what `None`, `null` or empty means, ownership and cleanup, thread safety, and invariants.** Skip parameters whose meaning is obvious. Rust: `/// Rows in start..end; empty when the range was already inserted.` TypeScript: `/** Milliseconds since the newest row, or null when the stream has none. */`
4. **Keep how it works out of the doc comment.** A doc comment says what the caller needs; how it works goes in `//` comments in the body, next to the code that changes with it. Rust: `/// The rows in start..end.` above the function and `// The ranges are sorted, so binary search.` inside it; TypeScript the same split between `/** */` and `//`.
5. **Comment the why above the code it explains, in one line unless the reader needs more**: an optimisation, a workaround, an invariant, a unit, or a choice that would make a reviewer stop. Apart from the section comments of rule 6, code that reads clearly gets no comment. Rust: `// ClickHouse rejects RFC 3339 text for a DateTime64 parameter, so bind nanoseconds.` TypeScript: `// The client doesn't validate error bodies, so a problem's text is shown only once it parses.`
6. **Section a long block, even one of simple lines, with blank lines and a short comment over each section that names what it achieves, in words not already in the code.** Blank lines do more for readability than comments do. Test a section comment by deleting it and reading the section's first line: if that line says the same, the comment goes. In a parser, put one comment over each group of related `match` or `switch` arms, not one per arm. Extract a function to keep control flow flat, not to replace a section comment.

   ```rust
   fn publish(path: &Path) -> Result<Version, PublishError> {
       // Pick the next version nobody has published yet.
       let manifest = Manifest::read(path)?;
       let version = manifest.next_version()?;
       if registry::has(&manifest.name, version)? {
           return Err(PublishError::Exists(version));
       }

       // The registry rejects a partial upload, so a failure here leaves nothing to clean up.
       let archive = Archive::build(&manifest, version)?;
       registry::upload(&archive)?;
       Ok(version)
   }
   ```

   ```ts
   function lagSummary(rows: readonly LagRow[]): LagSummary {
     // A stream with no rows yet is idle, not lagging.
     const live = rows.filter((row) => row.newest !== null);
     const idleCount = rows.length - live.length;

     // The most-lagged stream sets the card's state.
     const worst = live.reduce<LagRow | null>((max, row) => (max === null || row.lagMs > max.lagMs ? row : max), null);
     return { worst, idleCount };
   }
   ```

7. **Keep comments true.** A change that makes a comment or doc wrong fixes or deletes it in the same commit, because a reader trusts a wrong comment over the code. Rust: the commit that makes `retry` try five times instead of three fixes its `/// Tries three times.`; TypeScript: the commit that stops returning `null` deletes the `/** … or null when … */` clause.
8. **Write about the code, never about the review or the agent.** `// per review feedback` and `// added for the agent` tell a later reader nothing about the code.
9. **Write no banner comments, commented-out code or change history**: git holds the history. Rust `// ===== helpers =====` and `// let old = parse_v1(line);`; TypeScript `// changed to fix the 404 loop`. (mechanical)

## Structure

1. **Keep functions flat.** Return early, make decisions in the caller and put the straight-line work in the helpers it calls, so each function reads top to bottom. Rust uses early returns, `let`-`else`, `?` and let chains: `let Some(cursor) = cursors.get(stream) else { return Ok(None); };`. TypeScript returns early and narrows with guards: `if (rows.length === 0) { return null; }` before the main path.
2. **Organise modules by domain, and keep each type next to the code that keeps its invariants.** A grab-bag module collects code nobody owns, so name no module or file `types`, `utils`, `helpers`, `common` or `models`. Rust `mod cursor`; TypeScript `relative-age.ts` and `session-timeline.tsx`. (mechanical)
3. **Write pure transforms as chains and side effects as loops.** A chain reads as data flow; keep its callbacks free of side effects, and write a loop when the body pushes, writes, logs, exits early or fills several outputs, or when the transform is measured-hot. Add a `pipe` helper only where the code already has one. Rust: `filter`, `map` and `collect` for a transform, and a `for` loop when a chain needs nested closures, captured mutable state or early exits; `for_each` fits only as the last step of a longer chain whose body is one call. TypeScript: `map`, `filter` and `flatMap` for a transform and `for…of` for effects; iterations that must await one after another, such as a paginated read, carry a `no-await-in-loop` disable with the reason, and the rest run concurrently (`web/STYLE.md` Async 2).
4. **Build a value, then stop changing it.** A binding that never changes after construction is one fewer thing to track. Rust: construct it with `collect`, a struct literal or a block expression, so the binding that outlives construction is not `mut`. TypeScript: construct it with a literal, a chain or `Object.fromEntries`, so the binding is a `const` that is never mutated. Mutating a local value while it is being built is fine, as long as nothing else holds it yet.
5. **Declare each fact once.** When two declarations must agree, derive one from the other instead of keeping them in step by hand. Rust: derive a table name from its enum variant rather than asserting that they match; when each copy of a repeated call names the same thing twice, as in `record(&[File], insert(table(File), rows))`, change the signature or add a helper so each call names it once. TypeScript: derive a route's query key from its search schema, and check a lookup table against its union with `satisfies`.
6. **Make each new module, wrapper, layer or option hide more complexity than it adds.** A file that only forwards calls is a cost every reader pays: inline it. Rust: a `mod client` whose functions only call the ClickHouse client with the same arguments goes. TypeScript: an `api.ts` that re-wraps each generated `@scry/api` function one to one goes.
7. **Make every advanced construct pay for itself.** A trait, generic, brand, marker or lifetime parameter, macro, smart pointer, or conditional or mapped type stays only where it removes a runtime check, a cast, a clone, a duplicated declaration or a measured cost, or turns a likely mistake into a compile error; one whose payoff nobody can name becomes the plain form. Rust: a `Store<B: Backend>` with one backend becomes `Store`. TypeScript: a `DeepPartial<Config>` used once becomes the interface it produces.

## Exceptions

1. **Fix the code, not the check.** A failing lint, compiler flag or hook is fixed in the code, with every rule and level kept as it is. A green run bought with a loosened rule hides the next real failure. Rust: restructure the `unwrap` away instead of adding `#[allow(clippy::unwrap_used)]`; TypeScript: narrow the value instead of adding `as`.
2. **Keep each exception to the smallest scope, and name the rule and the reason.** One line or one item, never a file or a crate, so the exception leaves with the code that needed it. Rust: `#[expect(clippy::print_stdout, reason = "the command's output")]` on the one function; TypeScript: `// oxlint-disable-next-line <rule> -- <why>`.
3. **Change lint or compiler settings as a task of its own.** Inside an unrelated change, propose the setting and its reason in the pull request instead, so a reviewer weighs it on its own. Rust: propose a new `[workspace.lints]` entry in `Cargo.toml`; TypeScript: propose a new Oxlint rule in `web/vite.config.ts`.
4. **Where the config lacks a rule this file or a language's style file states, write the code as if it were on, and propose it; where the config contradicts a rule here, the config wins and the pull request names the conflict.** The config is what CI runs. Rust: write no `unwrap` even in code where `unwrap_used` is allowed; TypeScript: write no `!` even in a file where `no-non-null-assertion` is off.
5. **Turn a rule off repo-wide only when it fires on code that follows these rules at many sites, with a comment saying why.** "Too many warnings to fix now" is not a reason: fix them, or leave the rule on and propose the cleanup. Rust: `missing_panics_doc = "allow" # the .expect message states the invariant`; TypeScript: `"oxc/no-map-spread": "off"` under a comment that spreading inside `map` is how React state and query data are copied immutably.
6. **Give every escape hatch in a diff its reason where the language puts it.** An escape hatch without a reason is a finding, because the next reader can't tell a proven case from a shortcut. Rust: the `reason =` of an `#[expect]`, a `// SAFETY:` comment, an `.expect("why")` message; TypeScript: the `-- why` of a disable, a comment above an `as`.

## Retries

1. **Time out each attempt and the whole operation.** A per-attempt timeout alone lets retries run forever; a total timeout alone lets one attempt use it all. Rust: `timeout(total, retry(timeout(per_try, insert)))` around a ClickHouse insert. TypeScript: the query function joins Query's `signal` with `AbortSignal.timeout(perTryMs)` (`web/STYLE.md` Async 1), and the `QueryClient`'s retry policy caps the attempts, which bounds the whole.
2. **Retry only an operation that is idempotent, or made idempotent with a dedup key derived from its content.** A retried write that isn't idempotent applies twice. Rust: a retried ClickHouse insert carries an `insert_deduplication_token` derived from its rows; TypeScript: Query retries reads, and a mutation doesn't retry.

## Security

1. **Compare secrets in constant time over fixed-length digests.** An early-exit comparison leaks how much of a guess was right, and a length mismatch can leak or throw. Rust: compare HMACs with `subtle::ConstantTimeEq`. TypeScript: `crypto.timingSafeEqual` on HMACs of both values.
2. **Take security randomness from the platform's cryptographic generator.** A general-purpose generator is predictable. Rust: `rand::rngs::OsRng` or `getrandom`. TypeScript: `crypto.randomUUID()` or `crypto.getRandomValues()`, never `Math.random`.
3. **Keep patterns that run on input linear-time, or cap the input first.** Nested quantifiers can backtrack exponentially on a crafted string and freeze the process. Rust: the `regex` crate, which runs in linear time. TypeScript: no `(a+)+` on input, and a length cap before matching.
4. **Around a security decision, derive the type from a parse, never an assertion, and await every check before acting on it.** An assertion and an unawaited check both compile and both let the request through. Rust: `let claims = verify(token)?;` before the handler body. TypeScript: `await authorize(user)` before the write, with no `as Claims`.

## Dependencies

1. **Add a library only when it earns its place.** It removes code you would otherwise maintain, enables something you can't reasonably write, gives a standard interface other tools speak, or brings a measured speed-up; another way to do what the standard library or a present dependency does is a cost. Rust: `backon` instead of a hand-written backoff loop. TypeScript: Zod instead of hand-written guards for every payload.
2. **Before adding one, check the standard library, then what's already locked, then the candidate's maintenance, advisories, licence and cost.** A dependency the task didn't call for is the maintainers' decision: propose it in the pull request with the test it passes. Rust: `cargo tree` and `cargo deny check`. TypeScript: `web/pnpm-lock.yaml`, then the package's release history and install size.
