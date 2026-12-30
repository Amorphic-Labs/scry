import { expectTypeOf, test } from "vite-plus/test";
import type { ComponentProps } from "react";
import type { TreeRow } from "./tree-row";

type TreeRowProps = ComponentProps<typeof TreeRow>;

test("a row's toggle button always has an accessible name", () => {
  expectTypeOf<{ depth: number; isExpanded: boolean; children: null }>().toExtend<TreeRowProps>();
  expectTypeOf<{
    depth: number;
    isExpanded: boolean;
    onToggle: () => void;
    toggleLabel: string;
    children: null;
  }>().toExtend<TreeRowProps>();
  expectTypeOf<{
    depth: number;
    isExpanded: boolean;
    onToggle: () => void;
    children: null;
  }>().not.toExtend<TreeRowProps>();
});
