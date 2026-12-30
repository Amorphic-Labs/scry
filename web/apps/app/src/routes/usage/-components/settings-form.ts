import type { Identity, NewPerson } from "@scry/api/model";

// The Usage and cost settings' form rules, checked before a request is sent; the API checks them
// again and answers a 422 with each field's error, which `problemFieldErrors` (#/lib/problem)
// places.

/** A person as the form holds them: their name and identities, untrimmed. */
export interface PersonDraft {
  readonly name: string;
  readonly identities: readonly Identity[];
}

/**
 * A field of the person form: the name, the identity being added, one listed identity by its
 * 422 pointer (`identities/0/identity`), or `form` for an error no one field owns.
 */
export type PersonField = "name" | "identity" | "form" | `identities/${number}/identity`;

/** The person form's request, or each field's error. */
export type PersonRequest =
  | { readonly outcome: "valid"; readonly request: NewPerson }
  | { readonly outcome: "invalid"; readonly errors: ReadonlyMap<PersonField, string> };

/** The request that saves `draft`: a name is required; identities may be none. */
export function personRequest(draft: PersonDraft): PersonRequest {
  const name = draft.name.trim();
  if (name === "") {
    return { outcome: "invalid", errors: new Map([["name", "Enter the person's name"]]) };
  }
  return { outcome: "valid", request: { name, identities: [...draft.identities] } };
}

// A host id's five groups of hex digits, in each form the API reads one: 32 digits, hyphenated,
// braced, or a `urn:uuid:` URN, as the `uuid` crate parses them.
const HYPHENATED_UUID = "([0-9a-f]{8})-([0-9a-f]{4})-([0-9a-f]{4})-([0-9a-f]{4})-([0-9a-f]{12})";
const HOST_ID_FORMS = [
  /^([0-9a-f]{8})([0-9a-f]{4})([0-9a-f]{4})([0-9a-f]{4})([0-9a-f]{12})$/iu,
  new RegExp(`^${HYPHENATED_UUID}$`, "iu"),
  new RegExp(`^\\{${HYPHENATED_UUID}\\}$`, "iu"),
  new RegExp(`^urn:uuid:${HYPHENATED_UUID}$`, "iu"),
];

/**
 * A host id as the API stores it, lower-case and hyphenated, so the form matches the identity a
 * person holds however it was typed; text that is no host id stays as it is, for the API to refuse.
 */
function hostIdText(text: string): string {
  for (const form of HOST_ID_FORMS) {
    const groups = form.exec(text);
    if (groups !== null) return groups.slice(1).join("-").toLowerCase();
  }
  return text;
}

/**
 * `identities` with `identity` added once, its value trimmed and a host id in the API's form
 * (`hostIdText`); or why it can't be: an empty value. One already listed leaves them as they are.
 */
export function withIdentity(
  identities: readonly Identity[],
  identity: Identity,
):
  | { readonly outcome: "valid"; readonly identities: readonly Identity[] }
  | { readonly outcome: "invalid"; readonly message: string } {
  const trimmed = identity.identity.trim();
  if (trimmed === "") return { outcome: "invalid", message: "Enter the identity to add" };
  const value = identity.identity_kind === "host" ? hostIdText(trimmed) : trimmed;
  const isListed = identities.some(
    (listed) => listed.identity_kind === identity.identity_kind && listed.identity === value,
  );
  return {
    outcome: "valid",
    identities: isListed ? identities : [...identities, { ...identity, identity: value }],
  };
}
