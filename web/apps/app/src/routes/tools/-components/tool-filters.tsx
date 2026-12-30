import type { Ref } from "react";
import type { FacetGroup } from "#/components/ui/facet-rail";
import { TableFilters } from "#/components/shell/table-filters";
import { HARNESSES, harnessName, isHarness } from "#/lib/harness";
import { ROW_KINDS } from "./tool-queries";
import { KINDS } from "./tool-kinds";
import { useToolView } from "./tool-table";
import type { ToolRow } from "./tool-rows";

interface ToolFiltersProps {
  ref: Ref<HTMLElement>;
  rows: readonly ToolRow[];
  countsStatus: "pending" | "success" | "error";
  callsByHarness: ReadonlyMap<string, number>;
}

/** Harness scopes the whole page. Filters stay reachable even if the table read fails. */
export function ToolFilters({ ref, rows, countsStatus, callsByHarness }: ToolFiltersProps) {
  const { search, setView, pickedKinds, isProblemsOnly } = useToolView();
  const facetGroups: FacetGroup[] = [
    {
      id: "harness",
      label: "Harness",
      values: HARNESSES.map((id) => ({
        id,
        label: harnessName(id),
        count: callsByHarness.get(id) ?? 0,
        isSelected: search.harness === id,
        tone: id,
      })),
    },
    {
      id: "kind",
      label: "Kind",
      values: ROW_KINDS.map((rowKind) => ({
        id: rowKind,
        label: KINDS[rowKind].label,
        count: rows.filter(
          (row) => row.kind === rowKind && (!isProblemsOnly || row.problems.length > 0),
        ).length,
        isSelected: pickedKinds.has(rowKind),
      })),
    },
    {
      id: "problems",
      label: "Problems",
      values: [
        {
          id: "with",
          label: "With a problem",
          count: rows.filter(
            (row) =>
              row.problems.length > 0 && (pickedKinds.size === 0 || pickedKinds.has(row.kind)),
          ).length,
          isSelected: isProblemsOnly,
          tone: "critical",
        },
      ],
    },
  ];

  return (
    <div className="flex min-h-11 items-center gap-2 px-5 empty:hidden">
      <TableFilters
        ref={ref}
        label="Filter tools"
        onClearAll={() => setView({ harness: undefined, kind: undefined, problems: undefined })}
        groups={facetGroups}
        countsStatus={countsStatus}
        onToggle={(groupId, valueId) => {
          if (groupId === "problems") setView({ problems: isProblemsOnly ? undefined : true });
          else if (groupId === "kind") {
            const next = new Set(pickedKinds);
            const rowKind = ROW_KINDS.find((candidate) => candidate === valueId);
            if (rowKind === undefined) return;
            if (next.has(rowKind)) next.delete(rowKind);
            else next.add(rowKind);
            setView({ kind: next.size === 0 ? undefined : [...next] });
          } else if (isHarness(valueId))
            setView({ harness: search.harness === valueId ? undefined : valueId });
        }}
        onClear={(groupId) => {
          if (groupId === "problems") setView({ problems: undefined });
          else if (groupId === "kind") setView({ kind: undefined });
          else setView({ harness: undefined });
        }}
      />
    </div>
  );
}
