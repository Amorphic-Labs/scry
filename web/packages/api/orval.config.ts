import { defineConfig } from "orval";

// The client for the Rust API, from the OpenAPI document the server generates: fetch functions,
// TanStack Query hooks, Zod model schemas, and MSW handlers with faker data. Every request goes
// through `apiFetch` (src/fetch.ts), which times it out; a non-2xx response rejects the query, and
// each response is parsed with its Zod schema.
// The live feed is SSE, read by hand with EventSource, so its operation is left out while its
// LiveEvent schema is kept. Replay serves only on the admin port, which the web app never calls, so
// its operation is left out too.
// `POST /query` only reads, so its operation generates a query, not a mutation.
export default defineConfig({
  api: {
    input: {
      target: "./openapi.json",
      filters: { mode: "exclude", tags: ["live", "admin"], includeUnreferencedSchemas: true },
    },
    output: {
      mode: "tags-split",
      namingConvention: "kebab-case",
      target: "./src/generated/endpoints",
      schemas: { path: "./src/generated/model", type: "zod" },
      client: "react-query",
      httpClient: "fetch",
      mock: true,
      clean: true,
      override: {
        mutator: { path: "./src/fetch.ts", name: "apiFetch" },
        includeZodSchemaInArguments: true,
        fetch: { forceSuccessResponse: true, runtimeValidation: true },
        operations: { run_query: { query: { useQuery: true } } },
      },
    },
  },
});
