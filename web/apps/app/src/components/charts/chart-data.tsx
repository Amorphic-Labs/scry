import { useState } from "react";
import {
  Table,
  TableBody,
  TableCaption,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import type { ChartDataBucket } from "./options";

interface ChartDataProps {
  label: string;
  descriptionId: string;
  data: () => readonly ChartDataBucket[];
}

/**
 * A native keyboard disclosure that mounts fetched bucket rows only while open. Its summary shows
 * only on keyboard focus or while open, so the chart's tooltip stays the pointer's way in and the
 * panel carries no extra line.
 */
export function ChartData({ label, descriptionId, data }: ChartDataProps) {
  const [isOpen, setIsOpen] = useState(false);
  return (
    <details className="group" onToggle={(event) => setIsOpen(event.currentTarget.open)}>
      <summary className="sr-only cursor-pointer rounded-sm text-xs text-muted-foreground group-open:not-sr-only group-open:my-1.5 group-open:inline-block group-open:px-1 hover:text-foreground focus-visible:not-sr-only focus-visible:my-1.5 focus-visible:inline-block focus-visible:px-1 focus-visible:outline-2 focus-visible:outline-ring">
        View data<span className="sr-only"> for {label}</span>
      </summary>
      <p id={descriptionId} className="sr-only">
        View data for {label} lists the fetched range.
      </p>
      {isOpen && (
        <div className="[&>[data-slot=table-container]]:max-h-80">
          <Table
            aria-label={`${label} data`}
            regionLabel={`${label} data`}
            variant="ruled"
            className="table-fixed"
          >
            <TableCaption className="sr-only">{label}: fetched range</TableCaption>
            <TableHeader>
              <TableRow>
                <TableHead>Bucket / point</TableHead>
                <TableHead>Series</TableHead>
                <TableHead variant="numeric">Value</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {data().flatMap((bucket) =>
                bucket.rows.map((row) => (
                  <TableRow key={JSON.stringify([bucket.id, row.id])}>
                    <TableCell className="wrap-anywhere whitespace-normal">
                      {bucket.title}
                    </TableCell>
                    <TableCell className="wrap-anywhere whitespace-normal">{row.name}</TableCell>
                    <TableCell variant="numeric" className="wrap-anywhere whitespace-normal">
                      {row.value}
                      {row.detail !== undefined && (
                        <div className="text-muted-foreground">{row.detail}</div>
                      )}
                    </TableCell>
                  </TableRow>
                )),
              )}
            </TableBody>
          </Table>
        </div>
      )}
    </details>
  );
}
