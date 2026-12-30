import { hashKey, useMutationState } from "@tanstack/react-query";
import type { MutationKey } from "@tanstack/react-query";
import { useState } from "react";
import { problemText } from "#/lib/problem";

/** Where a page's changes of some kinds stand, by the subject each changes. */
interface ChangeStatus {
  /** The subjects a change is saving now. */
  savingSubjects: ReadonlySet<string>;
  /**
   * What the newest failure said among the subjects whose latest change failed; null when none
   * did, so a later change that saves clears its subject's failure.
   */
  failure: string | null;
}

/**
 * Where the changes under `mutationKeys` stand, each named by `subjectOf` from its variables; only
 * the changes made since the calling page mounted count.
 */
export function useChangeStatus(
  mutationKeys: readonly MutationKey[],
  subjectOf: (variables: unknown) => string,
): ChangeStatus {
  // A mutation hook's own state follows only its latest call, which would hide an earlier call on
  // another subject, so this reads every call from the cache, which lists them oldest first. The
  // cache keeps a call for minutes after the page or sheet that made it closes, hence `mountedAt`.
  const [mountedAt] = useState(Date.now);
  const keyHashes = new Set(mutationKeys.map(hashKey));
  const calls = useMutationState({
    filters: {
      predicate: ({ options, state }) =>
        state.submittedAt >= mountedAt &&
        options.mutationKey !== undefined &&
        keyHashes.has(hashKey(options.mutationKey)),
    },
    select: ({ state }) => ({
      subject: subjectOf(state.variables),
      isPending: state.status === "pending",
      failure:
        state.status === "error"
          ? (problemText(state.error !== null && "info" in state.error ? state.error.info : null) ??
            "the scry API didn't answer")
          : null,
    }),
  });
  // A subject's failure stands until a later call on it.
  const failures = calls.flatMap((call, index) =>
    call.failure === null || calls.slice(index + 1).some((later) => later.subject === call.subject)
      ? []
      : [call.failure],
  );
  return {
    savingSubjects: new Set(calls.filter((call) => call.isPending).map((call) => call.subject)),
    failure: failures.at(-1) ?? null,
  };
}
