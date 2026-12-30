import type { ZodType } from "zod";

/**
 * How long a request may take before the client gives up on it. Well above the readers' 60 s
 * ClickHouse limit (`max_execution_time` in `crates/store/src/migrate.rs`), since the server may
 * queue a read behind others before it runs.
 */
export const REQUEST_TIMEOUT_MS = 180_000;

/** What a request rejects with on a non-2xx response: its status, and its JSON body as `info`. */
export interface ErrorType<E> extends Error {
  info?: E;
  status?: number;
}

/**
 * What a request rejects with when no answer, or only part of one, arrives: `fetch` and reading
 * the body reject with a `TypeError`, each engine worded its own way, so the client names it once.
 */
export class NetworkError extends Error {
  override name = "NetworkError";
}

/** `read`, with the `TypeError` a lost connection rejects with as a `NetworkError`. */
async function asNetworkError<T>(read: () => Promise<T>): Promise<T> {
  try {
    return await read();
  } catch (error) {
    if (error instanceof TypeError) throw new NetworkError(error.message, { cause: error });
    throw error;
  }
}

/**
 * The generated client's fetch (Orval's mutator): `init.signal`, when the caller sets one, joined
 * with a timeout of `REQUEST_TIMEOUT_MS`. A non-2xx response rejects with its status and JSON body
 * as `status` and `info`, and a lost connection with a `NetworkError`. A JSON body is parsed with
 * `init.schema` when Orval passes one; an empty body answers `{}`, and a non-JSON body its text.
 */
export async function apiFetch<T>(
  url: string,
  { schema, signal, ...init }: RequestInit & { schema?: ZodType },
): Promise<T> {
  const timeout = AbortSignal.timeout(REQUEST_TIMEOUT_MS);
  const response = await asNetworkError(() =>
    fetch(url, { ...init, signal: signal ? AbortSignal.any([signal, timeout]) : timeout }),
  );
  const body = [204, 205, 304].includes(response.status)
    ? null
    : await asNetworkError(() => response.text());
  const isEmpty = body === null || body === "";
  if (!response.ok) {
    const error: ErrorType<unknown> = new Error(`the scry API answered ${response.status}`);
    error.info = isEmpty ? {} : JSON.parse(body);
    error.status = response.status;
    throw error;
  }
  let data: unknown = isEmpty ? {} : body;
  if ((response.headers.get("content-type") ?? "").toLowerCase().includes("json")) {
    if (!isEmpty) data = JSON.parse(body);
    if (schema) data = schema.parse(data);
  }
  const result = { data, status: response.status, headers: response.headers };
  // oxlint-disable-next-line typescript/no-unsafe-type-assertion -- Orval types each call's result, and a JSON body passed its schema
  return result as T;
}
