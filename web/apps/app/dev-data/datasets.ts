/**
 * The data sets the dev server answers `/api` from, in the dev menu's order. `live` proxies to the
 * scry server `just dev` starts; the others are synthetic.
 */
export const DATASETS = [
  { name: "typical", label: "Typical week" },
  { name: "new-install", label: "New install" },
  { name: "rough", label: "Rough week" },
  { name: "live", label: "Live" },
] as const;

export type Dataset = (typeof DATASETS)[number]["name"];

export type MockDataset = Exclude<Dataset, "live">;

/** The cookie that names the data set; `?dataset=` on any request sets it. */
export const DATASET_COOKIE = "scry-dataset";

/** The data set a request without a cookie gets. */
export const DEFAULT_DATASET: Dataset = "typical";

/** The data set `raw` names, or undefined for anything else. */
export function parseDataset(raw: string | null | undefined): Dataset | undefined {
  return DATASETS.find((dataset) => dataset.name === raw)?.name;
}
