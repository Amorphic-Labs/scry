import { expectTypeOf, test } from "vite-plus/test";
import type { ComponentProps } from "react";
import type { InfoTip } from "./info-tip";

type InfoTipProps = ComponentProps<typeof InfoTip>;

test("a tip takes a tone for its icon, but no tone beside its own trigger", () => {
  expectTypeOf<{ label: string; tone: "warning"; children: null }>().toExtend<InfoTipProps>();
  expectTypeOf<{ label: string; trigger: string; children: null }>().toExtend<InfoTipProps>();
  expectTypeOf<{
    label: string;
    trigger: string;
    tone: "warning";
    children: null;
  }>().not.toExtend<InfoTipProps>();
});
