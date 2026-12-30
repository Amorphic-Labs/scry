import { Link } from "@tanstack/react-router";
import { TruncatedText } from "#/components/ui/truncated-text";
import { toolId } from "./tool-ref";
import type { ToolRow } from "./tool-rows";

/**
 * What a row without a page to open needs on its `TableRow`: a tab stop, since no name link
 * holds the focus the table's keys move by.
 */
export function rowTabStop(row: Pick<ToolRow, "ref">): { tabIndex?: 0 } {
  return row.ref === null ? { tabIndex: 0 } : {};
}

/** A row's name, a link to the tool's page, or plain text where no dimension names a tool. */
export function ToolNameLink({ row }: { row: Pick<ToolRow, "name" | "ref"> }) {
  if (row.ref === null) {
    return <TruncatedText className="max-w-64 font-medium">{row.name}</TruncatedText>;
  }
  return (
    <TruncatedText
      render={<Link to="/tools/$toolId" params={{ toolId: toolId(row.ref) }} />}
      // The name gives way first, before what follows it in the cell, and caps its column so a long
      // hook command never takes the bars' width.
      variant="row-link"
      className="max-w-64 shrink font-medium"
    >
      {row.name}
    </TruncatedText>
  );
}
