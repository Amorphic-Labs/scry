# TypeScript style

Rules for what Oxlint, the formatter and the compiler cannot check, beyond the shared naming, comment and structure rules in `STYLE.md`. The tsconfig flags and the Oxlint rules in `vite.config.ts` already enforce no `any`, no `!`, handled index reads, floating promises, named exports, import style. The Rust rules are in `crates/STYLE.md`.

## Never

Mistakes that are costly once shipped and that the lints don't catch.

- Never pass outside data inward unparsed: env vars, CLI arguments, queue messages and other input are `unknown` until a schema (or, without a schema library, a guard that checks every field) parses them, once, at the boundary (Errors 1).
- Never let a missing security setting fall back to a permissive default: a missing limit never means "unlimited", nor a missing origin "allow all"; define what `0`, `""` and `-1` mean for each limit. Parse config once at startup into a typed object; a missing required setting fails with its name.
- Never swallow an error: `catch { return [] }` and `?? []` on required data hide the failure. Catch only to recover, to translate at a boundary or to clean up (Errors 3).
- Never make an outbound call without a timeout or the caller's `AbortSignal` (join them with `AbortSignal.any`), and never retry an operation that isn't idempotent (Async 1, 6; `STYLE.md` Retries 2).
- Never write `target[key] = value` with a key from input: `__proto__`, `constructor` or `prototype` changes the prototype every object shares, so store user-keyed data in a `Map` (Data 9).
- Never compare a secret, token or MAC with `===`, which returns at the first differing byte; compare fixed-length digests in constant time (`STYLE.md` Security 1).
- Never use `Math.random` for tokens, ids or nonces: use `crypto.randomUUID()` or `crypto.getRandomValues()` (`STYLE.md` Security 2).
- Never read an id above 2^53 as a number: `JSON.parse` loses its precision silently, so keep it a string or a `BigInt`.

## Baseline

- Compiler and lint exceptions are one line and name the rule and the reason: `// oxlint-disable-next-line <rule> -- <why>`. `@ts-expect-error -- <why>` appears only in type tests (Tests 6). Never disable a Hooks or React Compiler rule (`react/hooks`, `react/exhaustive-deps` and the compiler ports): react.dev calls every finding of the dependency lint legitimate, and the compiler rules check the same Rules of React, so fix the code.
- The tsconfig turns on the strict flags beyond `strict`: `noUncheckedIndexedAccess`, `exactOptionalPropertyTypes`, `noPropertyAccessFromIndexSignature`, `noImplicitReturns`, `noImplicitOverride`, `noFallthroughCasesInSwitch` and `erasableSyntaxOnly`. Keep them in every package and never loosen one to pass a check; when a library's types clash with one, wrap the library at the boundary (Errors 1).
- No enums: the compiler rejects them. A closed set is a literal union, written once `as const` when its values are needed at run time (Types 2); API sets come from the generated `zod.enum`.
- No classes, except an `Error` subclass a caller checks with `instanceof` and a type a library requires. Behaviour lives in module functions and closures, state in React, TanStack Query and the URL.
- Imports name the defining file: a relative path inside the current folder, `#/lib/age` across folders, never a folder's re-export file. The API package is imported through its `exports` entries (`@scry/api/endpoints/<tag>/<tag>`, `@scry/api/model`). Write no re-export file, not even one built from `export { x } from`, which the barrel lint doesn't see.
- Tests sit beside their module as `<name>.test.ts` or `<name>.test.tsx`, and type tests as `<name>.test-d.ts`.
- Generated files are never edited: `routeTree.gen.ts` regenerates from the routes, and everything under `web/packages/api/src/generated/` from the OpenAPI document and `orval.config.ts`.
- `as` appears only right after a check the compiler can't follow, inside a brand's validating constructor (Types 4), or inside a small transform whose parameters and return type are fully typed. Elsewhere, fix the type. `!` stays an Oxlint error (`typescript/no-non-null-assertion`) everywhere: narrow instead.

Write TypeScript shapes: unions with a discriminant, literal unions, interfaces of required fields, and functions over plain data. Habits from other languages (enums, classes with setters, a base class with overrides) compile, but give up narrowing and structural checks.

A rule marked **(mechanical)** names a pattern that a tool could find from syntax alone. Those are candidates for a future lint.

## Layout

`web/apps/app/src` uses TanStack Start's own layout (TanStack Start docs, Routing guide):

- `src/routes/`: the pages, as file routes, with the root route in `__root.tsx`. A page's own components sit beside it in `-components/`, which the route generator skips (its default `routeFileIgnorePrefix` is `-`). A feature's pages go under `src/routes/<name>/`, its slot registrations in `src/routes/<name>/-feature.ts`, and the components it registers in that folder's `-components/` (`routes/settings/pipeline/-components/harnesses-settings.tsx`).
- `src/router.tsx` exports `getRouter`; `src/routeTree.gen.ts` is generated from the routes.
- `src/components/`: UI that isn't one feature's own, such as the route error and pending pages.
- `src/lib/`: shared code that isn't UI, such as the slot contract (`slots.ts`).
- `src/shell.ts`: the features the shell shows, each imported from its route folder's `-feature.ts`.

File names are kebab-case (`look-list.tsx`), and Orval's `namingConvention` keeps its generated files kebab-case too. Oxlint's `unicorn/filename-case` checks file names, not folders, and skips leading underscores, so TanStack's `__root.tsx` passes. A one-word param can be a file (`$id.tsx`); a camelCase param is a folder with an `index.tsx` (`sessions/$sessionId/index.tsx`), since the rule would rename a `$sessionId.tsx` file to `$session-id.tsx`, which isn't a valid param name.

## Types

1. **Make illegal states unrepresentable.** When a comment would explain which field combinations are valid, split the type into a discriminated union. Two booleans that must stay in sync become one union, and a window is `startMs` plus `durationMs`, not two times that must stay ordered. Name the discriminant after what it distinguishes (`harness`, `unit`, `phase`), so the field keeps its domain meaning; use `kind` only when no domain word names the distinction, and `type` for a reducer's actions, as react.dev writes them (React 16). A union from the API keeps the API's field: the Rust enums tag with `kind` (`#[serde(tag = "kind")]`), and TanStack Query's results with `status`.
2. **Derive types from the one canonical value.** API shapes come from the generated client in `web/packages/api`; never redeclare one by hand. A set of values needed at runtime is written once `as const`, checked with `satisfies`, and its union derived from it.

   ```ts
   const TIME_WINDOWS = ["1h", "24h", "7d"] as const;
   type TimeWindow = (typeof TIME_WINDOWS)[number];
   const TIME_WINDOW_MS = {
     "1h": 3_600_000,
     "24h": 86_400_000,
     "7d": 604_800_000,
   } as const satisfies Record<TimeWindow, number>;
   ```

3. **Switch over a domain union with every case listed and a `never` arm that throws**, so a new variant fails the build.
4. **Brand primitives the app itself creates or parses that mean different things** and travel side by side. The only `as` lives in the one validating constructor, under a `typescript/no-unsafe-type-assertion` disable that names the check above it; a hand-written Zod schema brands with `.brand<"X">()` in the same step. Ids from the API keep their generated types until Orval brands them (Patterns for later).
5. **Write object types as `interface`, and compose them with `extends`, not `&`.** An interface is one flat type whose conflicts the compiler reports and whose relations it caches; an intersection is rechecked at each use and can collapse to `never`. Use `type` for unions, tuples, function types and types derived with `Pick`, `Omit` or `Awaited`. The lint enforces `interface`; review checks `extends`.
6. **Take the variant a function needs, not the whole union.** A helper that only renders loaded data takes `Extract<LagState, { status: "success" }>` or the loaded value itself, so the caller narrows once.
7. **Stop at the simplest total type.** Keep `T[]` while every operation works for all values; strengthen a type (a non-empty tuple `[T, ...T[]]`, a brand) only where the loose one forces a cast, a check or a "can't happen" throw. A conditional, mapped or template-literal type must remove a cast or a duplicated declaration; otherwise write the plain interface.
8. **Pass an options object instead of a `boolean` or optional positional parameter**, and split a function whose boolean switches between two behaviours. `relativeAge(ms, true)` tells the reader nothing. (mechanical)
9. **Return a named interface when a result has more than one non-trivial part.** A tuple fits a hook that mirrors `useState` (`[value, setValue]`) and a labeled pair whose order every reader knows (`[start: number, end: number]`).
10. **Key runtime collections with `Map` and `Set`.** Plain objects are for fixed shapes, and `Record<Union, T>` for a table that must list every member of a closed union. A `Map` keeps insertion order and never confuses a key with an inherited property.
11. **Make every type guard and assertion function check all it claims.** The compiler trusts `x is T` and `asserts x is T` without reading the body, so a guard that checks one field of five is an unchecked cast with a reassuring name. Prefer the generated schema's `safeParse`; hand-write a guard only for a small local shape.
12. **Treat an interface as a minimum, not an exact shape.** A value typed `Session` may carry extra keys, because only a fresh object literal gets the excess-property check. Before storing or sending a value whose extra keys matter, parse it (Zod's `z.object` strips unknown keys) or copy the fields you mean.
13. **Derive variants with utility types when they must change together; declare a separate type when it must stay stable**, such as a payload that must not gain every new field of its source.

    | Need                             | Write                                                           |
    | -------------------------------- | --------------------------------------------------------------- |
    | A subset or superset of fields   | `Pick<T, K>`, `Omit<T, K>`, `interface B extends A`             |
    | Every field optional or required | `Partial<T>`, `Required<T>`                                     |
    | A total table keyed by a union   | `Record<Union, V>`                                              |
    | Some members of a union          | `Extract<U, { status: "success" }>`, `Exclude<…>`               |
    | A function's inputs or output    | `Parameters<typeof f>[0]`, `ReturnType<typeof f>`, `Awaited<…>` |
    | A nested field's type            | `Session["harness"]`, `(typeof TIME_WINDOWS)[number]`           |
    | Drop `null` and `undefined`      | `NonNullable<T>`                                                |

14. **Remember that `Omit` doesn't check its keys and collapses a union, and name a type past two nested utilities.** `Omit<Session, "harnes">` compiles and removes nothing: prefer `Pick` for a small subset, and drop a field from each variant of a union with a distributive helper (`T extends unknown ? Omit<T, K> : never`). Give a result of more than two nested utilities a name and a one-line comment.
15. **Narrow in this order:** discriminant, `in`, `typeof` or `instanceof`, a verifying guard (Types 11), then `as` in one of the cases Baseline allows.
16. **Let inline predicates narrow.** `rows.filter((row) => row.newest !== null)` is already narrowed (TypeScript 5.5); `.filter(Boolean)` still isn't.
17. **End an `if`/`else` chain over a domain union with a `never` assignment, as Types 3 ends a `switch`**, and handle the unknown case explicitly over an open set (`string`, `number`), which has nothing to exhaust. If the code gains an `assertNever` helper, call it in both places.
18. **Treat a type parameter used only in the return type as an unchecked cast.** A boundary function takes a schema and returns its output type, or returns `unknown`: `function readStored(key: string): unknown`, not `function readStored<T>(key: string): T`.
19. **Avoid deep recursive conditional types and unions of tens of thousands of members.** Both show as slow checks and "type instantiation is excessively deep". Measure before changing anything: `tsc --extendedDiagnostics` for totals, `tsc --generateTrace <dir>` for what costs most.

## Absence

Each empty state has one spelling:

- `x?: T`: the key may be missing. With `exactOptionalPropertyTypes` an explicit `undefined` is rejected; write `x?: T | undefined` only where callers pass `undefined` on purpose.
- `T | null`: the field is always present and known to be empty. This matches a Rust `Option` that serde always sends.
- `undefined`: what lookups return (`Map.get`, `find`, `.at`). Return it; store and send `null` or omit the key.

Make a field required and nullable when every caller passes it, even if the value can be empty; never make a field optional so a test or fixture is shorter. Keep `| null` and `| undefined` out of type aliases (`type MaybeRow = Row | null`): write them where the value is used, so each use shows that it can be empty.

Under `exactOptionalPropertyTypes`, omit a key with a conditional spread instead of assigning `undefined`: `{ ...(cursor === undefined ? {} : { cursor }) }`. `Partial<T>` makes `?:` keys and inherits the same rule. `"x" in value` tests for the key and `value.x !== undefined` for a value; use the one that matches the meaning, and convert between spellings once, where the value enters.

## Type patterns

scry's web app is a thin client: the Rust API computes the data, and the app fetches, arranges and renders it. Most of the patterns below will be rare here. Each earns its place only where it removes a cast, a duplicated declaration or a runtime check, or turns a likely mistake into a compile error (Types 7). A reviewer asks for that payoff, and a pattern without one is rewritten as the plain type. Check the pinned TypeScript version before using a feature: `satisfies` 4.9, `const` type parameters 5.0, `NoInfer` 5.4, inferred type predicates 5.5.

| Pattern                                               | Use it when                                                                                               | Skip it when                                                                                                                |
| ----------------------------------------------------- | --------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| Event map, keyed with `keyof` and indexed access      | a payload, handler or result depends on a name or discriminant, in more than one place                    | two or three variants are handled in one `switch`                                                                           |
| Mapped union over the event map                       | a message, action or job union must stay in step with that map                                            | the union is written once and nothing else is derived from it                                                               |
| Generic over `keyof T` returning `T[K]`               | the result type depends on which key the caller passes                                                    | the function treats the value opaquely: take the wide type                                                                  |
| Labeled tuple, `NonEmpty<T>`                          | positions have fixed meanings, or a length guarantee removes a check                                      | items are uniform (`readonly T[]`), or a reader would have to look up what each position means: a named interface (Types 9) |
| `const` type parameter                                | a declaration helper must keep the literal types callers pass, without `as const` at each call            | the parameter only feeds a wide type such as `string[]`                                                                     |
| `NoInfer<T>`                                          | a default or fallback argument must match another argument instead of widening it                         | one argument decides `T` alone                                                                                              |
| Assertion function (`asserts x is T`)                 | an invariant whose failure is a bug, after which the caller continues on the narrowed value               | failure is an expected outcome: return a union (Errors 2)                                                                   |
| Branded unit (`Milliseconds`, `Cents`)                | values in different units meet in arithmetic across modules                                               | a unit suffix on the name is enough (`STYLE.md` Naming 10)                                                                  |
| Template literal type                                 | a small closed set of structured strings: event names, CSS custom properties, `` `${Entity}.${Action}` `` | the set is open, or the cross product grows past a few hundred members: parse a `string`                                    |
| Mapped type with key remapping (`as`)                 | many contracts follow one naming rule, such as an `onXChange` per field                                   | one or two contracts: write them out                                                                                        |
| Conditional type with `infer`                         | a small, named transformation that no built-in utility covers                                             | `Awaited`, `ReturnType`, `Parameters`, `NonNullable` or `Extract` already does it                                           |
| Typestate: one type per lifecycle step                | calling a step out of order is a bug (draft, validated, submitted)                                        | the flow has one step, or the server checks the order anyway                                                                |
| Command type per operation                            | an operation may change only some fields (`RenameSession`)                                                | the operation is a true patch: `Partial<Pick<T, …>>`                                                                        |
| Patch field `x?: T \| null`                           | an update must tell "leave as is" (absent), "clear" (`null`) and "replace" apart                          | the field can't be cleared                                                                                                  |
| Capability parameter (a function or narrow interface) | a module needs a side effect, such as the clock, a stream opener or storage, that a test must replace     | React context or TanStack Query already provides it                                                                         |

```ts
// Event map: the name decides the payload, so a listener can't read the wrong one.
interface PanelEvents {
  "range.selected": { readonly startMs: number; readonly endMs: number };
  "series.hidden": { readonly seriesId: SeriesId };
}
declare function on<K extends keyof PanelEvents>(
  event: K,
  listener: (payload: PanelEvents[K]) => void,
): Unsubscribe;
on("series.hidden", (payload) => payload.seriesId);

// Mapped union: one { name, payload } pair per key. `{ name: keyof M; payload: M[keyof M] }` would let them vary apart.
type PanelMessage = {
  [K in keyof PanelEvents]: { readonly name: K; readonly payload: PanelEvents[K] };
}[keyof PanelEvents];

// Tuples: labels name positions, and a non-empty list needs no emptiness check.
type Range = readonly [startMs: number, endMs: number];
type NonEmpty<T> = readonly [T, ...T[]];
function first<T>(items: NonEmpty<T>): T {
  return items[0];
}

// const keeps the literals; NoInfer checks the fallback against them instead of widening.
function tabs<const T extends readonly string[]>(names: T): T {
  return names;
}
declare function optionOr<const T extends string>(options: readonly T[], fallback: NoInfer<T>): T;
```

Two traps when writing type-level code. A conditional type over a bare type parameter distributes over a union: `IsString<string | number>` is `boolean`, while `[T] extends [string]` tests the union as a whole. And past one level of nesting, give each step a name and a one-line comment, or generate the types from their source instead, as the API client already does. Overload a function only when its return type depends on which argument shape was passed and a union return would force callers to narrow.

## Functions and modules

1. **Write each named module-level function and component as a `function` declaration.** Use arrows for callbacks, for handlers inside a component, and for a function typed as a whole (`const handleSearch: SearchHandler = (event) => …`). A declaration reads the same at every level, is hoisted, and needs no `<T,>` to be generic in a `.tsx` file. Oxlint's `react/function-component-definition` could enforce the component half. (mechanical)
2. **Keep the core pure and the effects at the edges.** A transform takes what it needs as arguments (`now`, the rows) instead of reading the clock, the URL or a store, so a test calls it with plain values. A card that shows ages takes its query's `dataUpdatedAt` as `now` for this reason.
3. **Annotate the return type of an exported function that other modules rely on**, such as a parser, a query options builder or a hook that returns an object, and of any other function with several return paths. Let inference type the rest, including components and framework factories such as `getRouter`, whose full type only inference can write. The annotation makes a changed result fail at the function, not at a distant caller.
4. **Use a type parameter to relate an input to an output.** It appears in at least two positions, its constraint names only what the body reads (`T extends { id: string }`, not `T extends Session`), and callers pass no type arguments; if they would have to, pass a value that carries the type, such as a schema or a key. A parameter that appears once is its constraint: write the wide type.
5. **Write small total functions.** A function returns a value for every input its parameter type allows; when some inputs have no answer, narrow the parameter (a `NonEmpty<T>`, one variant) or return the typed failure (Errors 2). A throw is for the bug case only.

## Naming

1. **Write types, interfaces, components and type parameters in UpperCamelCase, values in lowerCamelCase, and module-level constants whose value is deeply immutable in CONSTANT_CASE** (`REFETCH_INTERVAL_MS`, `AGE_UNITS`). An object with behaviour, such as an `Intl` formatter, stays lowerCamelCase, and so does a local constant; a name a framework requires keeps its form (`Route`, `getRouter`). Treat acronyms as words: `sessionUrl`, `sessionId`, `SseEvent`, as Orval's generated names do. No `I` prefix on interfaces. (mechanical)
2. **Name a local event handler `handleX` and a handler prop `onX`**; a callback that runs inside `startTransition` is `xAction`. (mechanical)
3. **Start a function's name with `use` only if it calls a Hook.** A helper that only computes is `sortedRows`, not `useSortedRows`.
4. **Name a component's props interface `<Component>Props`.** One fixed form lets a reader find a component's props from its name.
5. **Name a type parameter `T` when there is one obvious parameter, and descriptively when there are two or more** (`TObject`, `TKey`). No lint checks it.

## Errors

1. **Data from outside is `unknown` until parsed**, once, at the boundary: the generated Zod schemas for API responses and live events, a schema in `validateSearch` for URL search params, and a schema for storage and `postMessage`. Inside, trust the type.
2. **Throw for bugs and broken invariants**, with the original error as `cause`, and let the route's error boundary handle it. **Return a discriminated union for outcomes the caller branches on** (not found, conflict, validation failed).
3. **Catch only to recover, to translate at a boundary, or to clean up.** A `catch` that returns `[]` or a default hides a failure, and so do `?? []` and `|| {}` on data the caller requires.
4. **Narrow a caught value before reading it, and pass it on unchecked.** `catch (error)` is `unknown`, so `new Error("cannot open the live feed", { cause: error })` needs no check, while reading `error.message` needs `error instanceof Error` first.
5. **Treat a query's `error` as wider than its declared type.** The generated `XQueryError` promises an `Error` with `info` and `status`, but a non-JSON error body arrives as a `SyntaxError`, a 2xx body that fails its schema as a `ZodError`, and a network failure as a `TypeError`. Parse `error.info` with `Problem.safeParse` before showing it.
6. **Subclass `Error` only when a caller tells it apart with `instanceof`**, and set its `name`. Put identifiers in fields, not only in the message.
7. **Write the messages of thrown errors as lowercase fragments with no final period** that name the action and its operand: `cannot parse live event 42`. (mechanical)
8. **Surface each error where the user is looking.** A query's error renders in its own `status` branch; a route's render or loader error reaches the route's `errorComponent`; an event handler's error never reaches an error boundary, so the handler or the mutation's `onError` shows it.
9. **Parse with a throwing `parse` where bad data is a bug, and with `safeParse` where failure is an expected branch.** A response from the Rust API that fails its schema is a bug; a URL a user pasted is a branch the caller handles.
10. **Give each failure variant of a returned union the data the caller needs**, not a message to parse: `{ outcome: "over-limit"; limit: number }`, not `{ outcome: "failed"; message: "limit 50 reached" }`.
11. **Clean up in `finally`.** The `lib` is ES2023, without `esnext.disposable`, so `using` and `await using` are out until it gains them.
12. **Around a security decision, derive the type from a parse, never from an assertion** (`STYLE.md` Security). `as`, `!`, `any` and a guard that returns `true` without checking everything compile cleanly and fail at run time.

## Async work and cancellation

1. **Give outbound work a timeout or an `AbortSignal`**, passed through from TanStack Query's `signal` when there is one. The generated query functions forward it already; never pass `request: { signal }` to them, which replaces Query's signal with yours.
2. **Run independent work concurrently** with `Promise.all`, or `Promise.allSettled` when each outcome is handled on its own.
3. **Give each deliberate fire-and-forget a comment that says where its errors go.** The lint requires the `void`; only the comment tells a reader the dropped promise is safe.
4. **Give every subscription a cleanup that ends it.** An Effect that opens an `EventSource`, a timer or a listener returns the function that closes it. An async iterator that feeds `experimental_streamedQuery` closes its `EventSource` when the signal aborts: the query checks for cancellation only between events, so an idle stream would never end.
5. **Poll with Query's `refetchInterval`, not `setInterval`.** Query pauses polling in a background tab, dedupes it with other fetches and stops it on unmount.
6. **Retry only through TanStack Query**, with the one retry policy set on the `QueryClient`. A hand-written retry loop doubles the attempts and ignores cancellation.
7. **Await every validation or authorization check before acting on its result** (`STYLE.md` Security 4). A missed `await` lets the next line run before the check finishes, and its rejection goes unhandled.

## Data and immutability

1. **Never mutate props, state, query data, a Hook's arguments or results, or a value already passed to JSX.** Return a new value; React and Query compare by reference, so an in-place change shows stale UI.
2. **Take `readonly T[]`, `ReadonlyMap` and `ReadonlySet` for collections a function only reads, and mark shared hand-written domain types' fields `readonly`.** Freeze module-level tables with `as const`. `readonly` is shallow, so mark nested fields where they are declared. Props need no `Readonly<…>`: React's rules already forbid changing them.
3. **Derive, don't store.** A value computable from props, state, query data or search params is computed during render, never kept in a second `useState` or synced by an Effect.
4. **Keep wire timestamps as the API sends them** (ISO 8601 strings), parse them with `Date.parse` where they're compared, and format them for people with `Intl`. Create each `Intl` formatter once at module level.
5. **Check a number string against a pattern such as `/^-?\d+$/`, or a Zod string regex followed by a transform, before calling `Number()`.** `Number("")`, `Number(" ")` and `Number(null)` all return 0, which passes `Number.isInteger`. The API keeps wire integers within 2^53, so its numbers are safe as `number`.
6. **Sort only a list whose order the API doesn't set, by a total key**, breaking ties with a unique field so rows don't jump between refetches. Sort a copy with `rows.toSorted(byNewest)`, which the ES2023 `lib` has, never the original with `sort`.
7. **Iterate a typed `Map` or a typed key list rather than casting `Object.keys` to `keyof T`.** `Object.keys` and `Object.entries` return `string` keys by design.
8. **Convert to numbers where a value enters, and compare numbers.** `+` concatenates as soon as one side is a string, and `<` on two strings compares character by character (`"10" < "9"`).
9. **When a plain object keyed by input is unavoidable, create it with `Object.create(null)` and reject `__proto__`, `constructor` and `prototype`.** A recursive merge or `Object.assign` from parsed JSON carries the same risk as `target[key] =`, and `key in value` also finds inherited properties (`"toString" in {}`): test ownership with `Object.hasOwn`.
10. **Use `parseInt(s, 10)` only when a trailing suffix is expected.** `parseInt` stops at the first non-digit (`"12abc"` gives 12).
11. **Keep patterns that run on input linear** (`STYLE.md` Security). JavaScript's regex engine backtracks, so nested quantifiers (`(a+)+`), overlapping alternatives (`(a|aa)+`) and adjacent greedy wildcards (`.*.*`) can freeze the main thread; cap the input length first.
12. **Confirm the tsconfig `target` and `lib` include a built-in before using it, then use it instead of a helper.** A newer `lib` only changes what type-checks: Vite lowers syntax but adds no polyfills, so a built-in the browser lacks throws with no type error to warn of it.

## React components and hooks

1. **All data comes from the Rust API through the generated client and TanStack Query.** No Start server functions or server routes (Oxlint bans the server-function imports and Start's server subpaths; server routes need no import, so a Vitest test over the route tree catches them, `src/router.test.tsx`); no `fetch` calls outside the API package.
2. **Server state lives in TanStack Query, URL state in typed search params, and only UI state in React state.** Never copy a query result into `useState`. Keep UI state in the closest component that needs it, as one `status` union rather than several booleans, and store an id, not a copy of the object it names.
3. **A feature is a route folder plus slot registrations** (Layout): its pages under `src/routes/<name>/`, their own components in `-components/` beside them, and its registrations in `-feature.ts` there, which `src/shell.ts` lists. Features import the slot contract, shared code and the API package, never each other, so each can change or go without touching another.
4. **Keep render pure.** Rendering reads props, state and context and returns JSX: no clock, randomness, mutation of outside values or request. Read `Date.now()` in an event handler or take the time from the query (`dataUpdatedAt`).
5. **Put side effects in event handlers, and use an Effect only to synchronize with an outside system** (an `EventSource`, a DOM API, a third-party widget). A submit, a POST and a parent notification belong to the handler that caused them, and a reset is a `key` (React 6).
6. **Reset a subtree's state with a `key`**, not an Effect that watches a prop: `<SessionPanel key={sessionId} sessionId={sessionId} />`.
7. **One exported component per file.** A route's own components get files of their own in its `-components/` folder (Layout); a helper component only one file uses stays in that file, unexported, as `LookLink` and `LookTime` sit beside `LookList`.
8. **Type props with an `interface` named `<Component>Props`, not `React.FC`.** A private helper component may type its props inline. Props follow Absence; a rendered control requires its handler, so a menu item can't render and do nothing. Several booleans that combine into states (`isPrimary`, `isDanger`) become one `variant` union.
9. **Use React 19's forms**: `ref` as an ordinary prop instead of `forwardRef`, and `<Context value={…}>` instead of `<Context.Provider>`. No lint flags the old forms yet. (mechanical)
10. **Let React Compiler memoize.** It runs on every build (`babel-plugin-react-compiler`), so write no `useMemo`, `useCallback` or `memo` unless a comment names a measured cost the compiler misses or an Effect dependency that must stay stable. Write code it can compile: Oxlint runs its checks (`react-compiler/*`), and a component it skips loses its memoization silently. Compose with `children` first, as before.
11. **Extract a custom Hook to wrap an Effect or to compose queries, and name it for its use case** (`useLiveSessions`, not `useMount` or `useFetch`). A Hook that only wraps one `useState` is noise.
12. **Put error boundaries where a message makes sense**: the route's `errorComponent`, and around a panel whose failure shouldn't blank the page. One per component is too many.
13. **Use the data's id as a list `key`.** Generate an id when the item is created, never during render.
14. **Pass an updater function when the next state depends on the previous one**: `setSelected((previous) => new Set(previous).add(id))`. The state a handler captured is the state of its render, so two updates in one event would both start from the same value. Keep updaters pure; React calls them twice in development to check.
15. **Create a context with `createContext<T | null>(null)` and read it through one hook that throws outside its provider.** The hook removes the `null` once, so no consumer needs a check or a fabricated default.

    ```tsx
    const SlotsContext = createContext<Slots | null>(null);
    export function useSlots(): Slots {
      const slots = use(SlotsContext);
      if (slots === null) throw new Error("useSlots must be used inside SlotsProvider");
      return slots;
    }
    ```

16. **Write a reducer as a pure, exhaustive `switch` over a discriminated action union**, with actions named for what happened (`{ type: "range-selected", range }`), not for the field they set.
17. **Type `children` as `ReactNode`, and make it optional only when rendering nothing is a real case.**
18. **Treat the live call sites as the props' contract.** Routes, wired components and the shell's slots define what a component accepts; tests and fixtures adapt to it and never widen it. Before changing a prop type, find every live call site and classify each prop as required (every call site passes it), optional (some omit it and absence is a real state) or removed; a value every caller passes but that can be empty is required and nullable (Absence). Then remove fallbacks that existed only for widened props (`items ?? []`, `onSelect && …`), and tighten child props that were optional only because the parent's were.
19. **Derive props from what you wrap:** `ComponentProps<typeof Card>`, `ComponentProps<"button">`, and `Parameters<typeof handleSelect>[0]` for a callback's argument.
20. **Give `useState` an explicit type when the initial value is `null`, an empty collection, or a literal inference would widen:** `useState<SeriesId | null>(null)`.
21. **Pass setters as `Dispatch<SetStateAction<T>>`**, not a hand-written `(value: T) => void`.
22. **Type event handlers with React's event types (`ChangeEvent<HTMLInputElement>`), or let the JSX attribute type an inline handler.**
23. **Import icons and components from their own entry points, not from a library's root barrel**, unless the build is configured to optimise that package's imports.

## React patterns

Like the type patterns, these are for components whose callers would otherwise get something wrong, and most screens need none of them. The table is written without scry specifics.

| Pattern                                                                    | Use it when                                                                                         | Skip it when                                                                   |
| -------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------ |
| Discriminated props for modes                                              | modes need different props, so `mode: "edit"` can't arrive without its `record`                     | every mode takes the same props: one `variant` literal prop                    |
| `prop?: never` on the other branch                                         | two prop sets are each valid but meaningless together (`href` or `onAction`)                        | more than two sets, or the branches share little: write separate components    |
| Controlled and uncontrolled props as a union                               | a reusable input must let its caller either own the value or leave it to the input                  | the app owns the value at every call site: controlled only                     |
| Generic component (`Picker<T>`)                                            | items and callbacks must keep the item type, as in tables, lists and selects over several row types | there is one item type: write it concretely                                    |
| `ComponentProps<"button">` passthrough (it includes React 19's `ref` prop) | a component wraps one native element and should accept all its attributes                           | the component is more than a thin wrapper                                      |
| `ComponentProps<typeof X>` for a wrapper's props                           | a wrapper tracks another component's API on purpose                                                 | the wrapper offers a smaller API deliberately                                  |
| Named JSX slots (`navigation={<Nav />}`)                                   | a layout composes parts its caller owns                                                             | one region: use `children`                                                     |
| Render prop (a function as `children`)                                     | the caller needs data or actions only the component has                                             | the composition is static: plain `children`                                    |
| Compound components sharing a context                                      | a family of coordinated parts that callers arrange (`Tabs.List`, `Tabs.Panel`)                      | a simple wrapper with one layout                                               |
| Reducer with an action union                                               | three or more related transitions must keep one invariant                                           | the fields change independently: `useState` per field                          |
| Hook returning semantic actions (`addRange`, `clear`)                      | callers must not be able to break the state's invariant with a raw setter                           | simple local state: return the setter                                          |
| Separate state and dispatch contexts                                       | many consumers only dispatch and shouldn't re-render on state changes                               | few consumers                                                                  |
| `useEffectEvent`                                                           | an Effect must read the latest props or state without re-running when they change                   | anything else; never as a general event handler or passed to another component |
| `useImperativeHandle`                                                      | an action can't be expressed as a prop: focus, scroll, select text                                  | a prop can say it: `isOpen`, not `{ open, close }`                             |

```tsx
// Discriminated props: edit mode can't render without the record it edits.
type SessionFormProps =
  | { mode: "create"; onCreate: (input: NewSession) => void }
  | { mode: "edit"; session: SessionOutput; onSave: (input: SessionPatch) => void };

// Generic component: onSelect receives the caller's row type, not unknown.
interface PickerProps<T> {
  items: readonly T[];
  keyOf: (item: T) => string;
  onSelect: (item: T) => void;
}
export function Picker<T>({ items, keyOf, onSelect }: PickerProps<T>) { … }
```

## TanStack Query and Router

### Query

1. **Call the generated hook (`useLag`) or spread the generated options (`getLagQueryOptions()`)**, and pass per-use settings through `{ query: { … } }`. Build no key by hand for a generated endpoint; read and invalidate the cache with `opts.queryKey`, which carries the data type. There are five exceptions. An endpoint read over the global time window goes through `windowQueryOptions` (`lib/time-range.ts`), which keys the generated options on the window's range and comparison instead of its times, so a refresh refetches the same key; the key also names the chart bucket, picked at the `nowMs` the route's loader reads and returns as loader data, so the page reads the keys the loader prefetched. An endpoint that reads the window's range and its compared span in one request goes through `pairedWindowQueryOptions` (`lib/time-range.ts`), keyed the same way, with the zone the compared span is shifted on. A paged read that must show every page keys on the generated key with a `"pages"` segment after it, so a whole answer never shares an entry with the generated one-page read, and invalidating by the generated key still reaches it as a prefix: a metric read goes through `metricPagesQueryOptions` (`lib/metric-pages.ts`), and the session page reads its steps and messages through `timelineOptions` and `messagesOptions` (`routes/sessions/$sessionId/-components/session-queries.ts`). The read of the messages a live event says changed, `changedMessagesOptions` in the same file, keys on the messages list's key with a `"changed"` segment after it: the page token it reads comes from each event, so a key naming the token would change with every event; since the list's key is its prefix, a cache read meant for the list alone passes `exact: true`. A secret reveal, `useSecretReveal` (`components/tool-content/secret-text.tsx`), calls the generated fetch function from a `useMutation` with `gcTime: 0`, never from a query: the top bar's refresh invalidates every query and a refocus refetches a stale one, so a reveal kept as a query is read again without a click, while a mutation runs only on its click and no cache keeps its answer once its component unmounts. `windowQueryOptions` and `metricPagesQueryOptions` compose: the first takes the second as the options it keys on the window.
2. **Pass no type arguments to `useQuery` or the generated hooks.** Types flow from the query function; an explicit generic breaks the inference of the others.
3. **Branch on `status` with an exhaustive `switch`.** Use `isFetching` for a background refresh indicator, never as a reason to hide data already shown.
4. **Derive a slice with `select`, written as a stable module-level function.** `select` re-runs whenever its identity changes, and it must not throw: a failure belongs in the query function.
5. **Read query results by property, never with rest destructuring.** Query tracks which properties a component reads and re-renders only for those; `...rest` subscribes to all of them. (mechanical)
6. **Set freshness per query from how fast its data changes**: `refetchInterval` for live numbers, `staleTime` for data that changes rarely. Change the `QueryClient` defaults only in `getRouter`, whose `staleTime` of 30 s every read starts from.
7. **Disable a query that lacks an input** with `{ query: { enabled: false } }` on a generated hook, or `skipToken` in a hand-written query, never with a conditional Hook call.
8. **In a mutation, invalidate the queries whose data it changed in `onSuccess`, and return that promise**, so the mutation stays pending until the fresh data arrives.
9. **Write a hand-written query (the live feed) with `queryOptions`**, a key that starts with its domain and lists every input, its function reading Query's `signal`, and each event parsed with its generated schema before it's yielded.
10. **Outside a component, use `queryClient.query`**, which replaces `ensureQueryData`, `prefetchQuery` and `fetchQuery`, all deprecated in Query 5.105; an infinite query uses `queryClient.infiniteQuery` the same way, which replaces the infinite forms of those three. Read the cache or fetch once with `query({ ...opts, staleTime: "static" })`; prefetch with `void queryClient.query({ ...opts, staleTime: "static" }).catch(noop)` (`noop` from `@tanstack/react-query`, and Router 7 for why `static`) under a comment that says where a failure shows (Async 3), since `query` rejects on failure where `prefetchQuery` didn't. (mechanical)

### Router

1. **Validate search params with a Zod schema passed straight to `validateSearch`.** `.default()` fills a missing value but sends a malformed one to the route's `errorComponent`; chain `.catch()` where a bad value should fall back instead. Read them with `Route.useSearch()`, never from `window.location`.
2. **Give a loader only the search params it uses, through `loaderDeps`**, and put the ones that change the result in the query key. `loaderDeps` is the loader's cache key, so returning the whole search object reloads on every change. When a query loads every page, a parameter that only sets the first page size belongs in `initialPageParam`.
3. **Navigate with `<Link>` for anything a user clicks, and with `useNavigate` only after a side effect.** Pass `from` to router-wide hooks and links: `Route.fullPath` inside the route's file, and the literal path elsewhere (`from: "/settings/pipeline"`), or read through `getRouteApi("/settings/pipeline")`'s hooks, since importing `Route` from another file makes an import cycle. Without `from`, the types are checked against every route, which costs type-check time.
4. **Export nothing from a route file but `Route`.** Start splits each route's component into its own chunk only when the component isn't exported.
5. **Write route options in inference order**: `params` and `validateSearch`, then `loaderDeps`, `context`, `beforeLoad`, `loader`, then the components. Each option's types flow from the ones before it.
6. **Throw `notFound()` or `redirect()` from a loader or `beforeLoad`**, not from a component, so the route never renders with missing data. The `only-throw-error` lint rejects both until it allows Router's `Redirect` and `NotFoundError`; until then each throw carries `// oxlint-disable-next-line typescript/only-throw-error -- Router's notFound() and redirect() are control flow`.
7. **Start every query a route's first screen reads in the route's `loader`, without awaiting it**, and read it in the component with the generated hook and the same parameters, branching on `status` (Query 3). The fetch then starts on hover or navigation, alongside the route's code chunk, instead of after the component renders; and each panel keeps its own loading and error state, so one failing endpoint doesn't blank the page. `staleTime: "static"` fetches only what isn't cached, so hovering a link never refetches; the hook refetches on mount only data older than the client's 30 s freshness (`getRouter`), so a read the loader just finished isn't fetched twice. Leave out a query the page disables until it has an input (Query 7): `query` ignores `enabled`, so the loader would fetch it anyway. The loader reads `queryClient` from the router context (`createRootRouteWithContext<{ queryClient: QueryClient }>()`). A loader whose reads are keyed on the metric time zone starts its zone-free reads and passes the zone-keyed ones to `prefetchZoned` (`lib/time-zone.ts`), which starts them once the install's zones load, without holding the page: their keys can't be built without the zone, and each zone-keyed panel waits, or fails, in its place. A page whose costliest reads a hover shouldn't spend starts on hover, when the loader's `preload` is true, only its cheaper reads, and the rest on navigation: the session page's hover reads its header and tree, not its timeline or messages. The loader starts only what the first screen shows at 1280 by 800: a panel below the fold passes `enabled` from `useHasShown` (`lib/has-shown.ts`) to its queries and its `ref` to its `Panel`, a hidden tab's reads start when the tab mounts, and the loader leaves all of them out.

   ```tsx
   export const Route = createFileRoute("/settings/pipeline")({
     loader: ({ context: { queryClient } }) => {
       // A failure shows in the page's useLag; the prefetch only starts the fetch.
       void queryClient.query({ ...getLagQueryOptions(), staleTime: "static" }).catch(noop);
     },
     component: PipelinePage,
   });
   ```

8. **Await in the loader and read with `useSuspenseQuery` only when the route has nothing to show without the data**, such as a detail page whose id may not exist: `await queryClient.query({ ...opts, staleTime: "static" })`, and catch its rejection to `throw notFound()` when the error's `status` is 404, since the generated client rejects on every non-2xx response (Errors 5). This blocks the navigation and sends a failure to the route's `errorComponent`. The first such route turns on Orval's `useSuspenseQuery: true`, since the generated options don't type-check with `useSuspenseQuery`.
9. **Let Query decide freshness.** `getRouter` keeps `defaultPreloadStaleTime: 0`, and no route sets the router's own `staleTime`, `preloadStaleTime` or `shouldReload`; otherwise the router skips the loader while its own cache is fresh, and the fetch waits for the component to mount.

### Start

scry runs TanStack Start in SPA mode: the build renders only the root route, into a static shell that the Rust server embeds and the browser hydrates.

1. **Keep the root route and the shell deterministic.** The root route's `beforeLoad`, `loader` and components run at build time, so they fetch no API data, read no session or `localStorage`, and render no clock, locale-dependent text or random id; anything that differs on the first browser render breaks hydration.
2. **Write every other route as browser-only code.** Nothing below the root is prerendered, so route code needs no `ClientOnly`, `useHydrated` or `createClientOnlyFn`; browser APIs are read in Effects and handlers, as render purity requires.
3. **Set the error, not-found and pending components once in `getRouter`** (`defaultErrorComponent`, `defaultNotFoundComponent`, `defaultPendingComponent`), and override one per route only where its message differs. The pending component is also what the shell shows until the bundle loads.
4. **Give each route its title through `head()`.** The deepest route's title and same-name meta tags win.
5. **Read build-time settings from `import.meta.env.VITE_*`, typed in an `env.d.ts` and parsed once in one module.** Vite inlines the values at build, so anything that varies per deployment comes from the Rust API at run time. Use `import.meta.env.DEV`, `PROD` or `MODE`, never `NODE_ENV` or `process.env`.
6. **Write no async component.** Async components need React Server Components, which a Start SPA doesn't run.

## The generated client

1. **Change the client by changing the Rust API or `orval.config.ts`, then regenerate.** Wrap nothing the generator produces in a second layer that only forwards calls.
2. **Annotate values from the client with the `XOutput` type**, the shape after the schema has parsed it. `X` is the input shape, for request bodies and mocks.
3. **Use relative `/api/v0/…` paths through the generated `getXUrl` functions.** The SPA is served by the API's own server, so no base URL is configured anywhere.
4. **Read the live feed with the browser's `EventSource`, parse each event with `LiveEvent.safeParse`, and take the function that opens the stream as a parameter** so a test can pass a fake (Tests 5).

## Tests

1. **Test what a user sees.** Find elements by role and accessible name first, then by label or text, and by test id last; use `findBy…` to wait for something to appear. Assert on rendered output, never on a component's state or which Hooks it called.
2. **Fake the network with MSW, never `fetch` or the generated client.** Each test file calls `server.listen({ onUnhandledFrame: "error" })` before its tests, `cleanup()` and `server.resetHandlers()` after each one (Vitest's globals are off, so Testing Library doesn't clean up by itself), and `server.close()` at the end. Each test installs the responses it needs with `server.use(getXMockHandler(value))`, or ``http.get(`*${getXUrl()}`, …)`` for an error status, which the generated handlers don't mock. Assert on what the UI shows, not on which requests were made, unless the request is itself the contract, such as a PATCH of the one field a switch changes: then record its body in the handler and assert on it.
3. **Give each test a new `QueryClient` with `retry: false`**, so a failure shows at once and no cache leaks between tests.
4. **Pass explicit values to generated mocks for every enum field.** Orval's faker draws enum values from the Zod schema object and produces invalid ones, which the client's validation rejects. Fixtures satisfy the full generated type, as a typed literal or through `getXResponseMock(overrides)` when only top-level fields change (its overrides are shallow), never with `as`.
5. **Inject what the test environment lacks.** Neither Node nor happy-dom has `EventSource`, so a live-feed test passes a fake stream opener (Generated client 4).
6. **Test a type contract in `<name>.test-d.ts`** with `expectTypeOf`, and assert that something must not compile with `// @ts-expect-error -- <why>`, the only place that comment is allowed.
7. **Fake only the clock the test needs**: `vi.useFakeTimers({ toFake: ["Date"] })`, restored after each test. MSW 3 doesn't patch timers, so a test that fakes `setTimeout` advances it for delayed responses.
8. **Run pure logic in the `node` environment** (`// @vitest-environment node` at the top of the file); DOM tests use the default happy-dom.
9. **Keep tests deterministic**: seed faker with `faker.seed(n)` when a test reads generated values, and compare values, not whole-DOM snapshots.

## Design review

Review the types and signatures before implementation, and review a finished change the same way. Answer each question with file and line evidence.

- **Data model:** does each concept have one type, derived from the generated client or one `as const` value, and can any value hold an invalid state? (Types 1, 2, 7)
- **Boundaries:** is every outside value parsed once where it enters, and does nothing inside re-check it? (Errors 1, Router 1)
- **State placement:** is each piece of state in Query, the URL or the closest component, with nothing derived stored twice? (React 2, Data 3)
- **Effects:** does each Effect synchronize with an outside system and clean up, and does each event's work live in its handler? (React 5, Async 4)
- **Errors:** does each error reach a place the user sees, and does each `catch` recover, translate or clean up? (Errors 3, 8)
- **Cancellation:** does every request and subscription end when its query or component goes away? (Async 1, 4)
- **API shape:** is each module-level function a declaration, and each contract's return type annotated? (Functions 1, 3)
- **Tests:** does each test find elements as a user would, fake only the network and the clock, and fail if the code returned a constant? (Tests 1, 2, 7)
- **Loading:** does each route's loader start the queries its first screen reads, and does only a route with nothing to show without its data block on them? (Router 7, 8)
- **Later patterns:** would a pattern from the next section remove code or a measured cost?

## Patterns for later

These cost more than the current code needs. Reach for one when its trigger appears, and get a new dependency approved before adding it.

| Pattern                                                                                                | Reach for it when                                                                 |
| ------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------- |
| TanStack Virtual beyond the session timeline and span waterfall, the long lists that already run on it | another list or table renders enough rows to show in a profile                    |
| A pathless `_authed` layout route whose `beforeLoad` throws `redirect`                                 | the app gains sign-in; never on the root route, which runs at build time          |
| `useDeferredValue` or `startTransition`                                                                | typing or filtering lags behind input                                             |
| `useOptimistic`                                                                                        | a mutation's round trip is visible to the user                                    |
| Hierarchical query keys (Orval `shouldSplitQueryKey`)                                                  | a mutation must invalidate a family of queries by prefix                          |
| Branded API ids (Orval `override.zod.useBrandedTypes`)                                                 | ids of different kinds from the API travel side by side                           |
| `zod/mini` (Orval `override.zod.variant`)                                                              | bundle size or startup time measures too high                                     |
| fast-check property tests                                                                              | a hand-written parser of outside input appears (a URL format, the live feed loop) |
| A Web Worker                                                                                           | parsing or aggregation blocks the main thread in a profile                        |
