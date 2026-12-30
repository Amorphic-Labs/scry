import { expectTypeOf, test } from "vite-plus/test";
import type { BILLING_KINDS, BillingKind } from "./billing";

test("the split's order lists every billing kind the API has", () => {
  expectTypeOf<Exclude<BillingKind, (typeof BILLING_KINDS)[number]>>().toEqualTypeOf<never>();
});
