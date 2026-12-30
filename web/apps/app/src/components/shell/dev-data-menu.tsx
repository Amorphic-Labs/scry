import { useQueryClient } from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import { useState } from "react";
import { z } from "zod";
import FlaskConicalIcon from "lucide-react/icons/flask-conical";
import { Popover, PopoverContent, PopoverTrigger } from "#/components/ui/popover";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "#/components/ui/select";
import { DEV_NETWORK_KEY } from "#/lib/dev-network";
import { readStored, writeStored } from "#/lib/stored";
import {
  DATASETS,
  DATASET_COOKIE,
  DEFAULT_DATASET,
  parseDataset,
} from "../../../dev-data/datasets";
import type { Dataset } from "../../../dev-data/datasets";

const ITEMS = DATASETS.map(({ name, label }) => ({ value: name, label }));

// How `/api` answers, for seeing each page's loading, slow, error and partial states; `__root.tsx`
// applies it before the first request, so a change reloads the page.
const NETWORK = [
  { value: "normal", label: "Normal" },
  { value: "loading", label: "Loading" },
  { value: "slow", label: "Slow" },
  { value: "failing", label: "Failing" },
  { value: "partial", label: "Partial" },
] as const;
type Network = (typeof NETWORK)[number]["value"];

/**
 * Picks the data set the dev server answers `/api` from; `__root.tsx` loads it only in development.
 */
export function DevDataMenu() {
  const queryClient = useQueryClient();
  const router = useRouter();
  const [dataset, setDataset] = useState<Dataset>(() => cookieDataset() ?? DEFAULT_DATASET);
  const [network] = useState<Network>(() =>
    readStored(DEV_NETWORK_KEY, z.literal(NETWORK.map((item) => item.value)), "normal"),
  );

  const handleChange = (value: Dataset | null) => {
    if (value === null) return;
    document.cookie = `${DATASET_COOKIE}=${value}; Path=/; SameSite=Lax`;
    setDataset(value);
    // A `?dataset=` left in the address would switch back on the next reload.
    const url = new URL(globalThis.location.href);
    if (url.searchParams.has("dataset")) {
      url.searchParams.delete("dataset");
      router.history.replace(`${url.pathname}${url.search}${url.hash}`);
    }
    // Every cached read came from the old data set; a failed refetch shows in its own panel.
    void queryClient.resetQueries();
    void router.invalidate();
  };

  // One footer row, so the dev menu takes no room from the page's filters above it.
  return (
    <Popover>
      <PopoverTrigger variant="rail-menu" className="mt-1 flex h-7 w-full min-w-0 items-center">
        <FlaskConicalIcon aria-hidden="true" className="size-3.5 shrink-0" />
        <span className="truncate">
          {ITEMS.find((item) => item.value === dataset)?.label ?? dataset}
          {network !== "normal" && ` · ${NETWORK.find((item) => item.value === network)?.label}`}
        </span>
      </PopoverTrigger>
      <PopoverContent side="right" align="end" sideOffset={8} variant="compact" className="w-64">
        <p className="text-xs font-medium text-foreground">Development only</p>
        <div className="grid grid-cols-key-value items-center gap-x-3 gap-y-2 text-xs text-muted-foreground">
          <span>Data</span>
          <DevSelect label="Dev data set" items={ITEMS} value={dataset} onChange={handleChange} />
          <span>Network</span>
          <DevSelect
            label="Dev network"
            items={NETWORK}
            value={network}
            onChange={(next) => {
              writeStored(DEV_NETWORK_KEY, next);
              globalThis.location.reload();
            }}
          />
        </div>
      </PopoverContent>
    </Popover>
  );
}

function DevSelect<T extends string>({
  label,
  items,
  value,
  onChange,
}: {
  label: string;
  items: ReadonlyArray<{ value: T; label: string }>;
  value: T;
  onChange: (value: T) => void;
}) {
  return (
    <Select
      items={items}
      value={value}
      onValueChange={(next) => {
        const picked = items.find((item) => item.value === next);
        if (picked !== undefined) onChange(picked.value);
      }}
    >
      <SelectTrigger aria-label={label} size="sm" className="w-full">
        <SelectValue />
      </SelectTrigger>
      <SelectContent align="start" alignItemWithTrigger={false}>
        {items.map((item) => (
          <SelectItem key={item.value} value={item.value}>
            {item.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

/** The label of the data set the dev server answers `/api` from, such as "Typical week". */
export function devDatasetLabel(): string {
  const dataset = cookieDataset() ?? DEFAULT_DATASET;
  return ITEMS.find((item) => item.value === dataset)?.label ?? dataset;
}

function cookieDataset(): Dataset | undefined {
  const cookie = document.cookie
    .split("; ")
    .find((entry) => entry.startsWith(`${DATASET_COOKIE}=`));
  return parseDataset(cookie?.slice(DATASET_COOKIE.length + 1));
}
