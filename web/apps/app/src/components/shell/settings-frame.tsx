import { Link, useLocation } from "@tanstack/react-router";
import { cn } from "cn";
import PaletteIcon from "lucide-react/icons/palette";
import { Suspense } from "react";
import { SkeletonRows } from "#/components/ui/skeleton";
import { SettingRow } from "./setting-row";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import type { TimeSeriesData } from "#/components/charts/options";
import { Panel } from "#/components/ui/panel";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import type { ChartStyle, LINE_STYLES } from "#/lib/appearance";
import {
  CHART_STYLE_PRESET_NAMES,
  CHART_STYLE_PRESETS,
  GRIDLINES,
  LEGENDS,
  THEMES,
  chartStylePreset,
  setAppearance,
  useAppearance,
} from "#/lib/appearance";
import type { Feature } from "#/lib/slots";

// The sidebar's muted 14px icon turns cobalt on the current section.
const SECTION_LINK =
  "group/row flex min-h-7 items-center gap-2 rounded-sm px-2 text-fg-1 hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11";
const SECTION_ICON =
  "size-3.5 shrink-0 text-muted-foreground group-aria-[current=page]/row:text-cursor";

interface SettingsFrameProps {
  features: readonly Feature[];
}

/**
 * The settings page's body: a list of sections beside the one chosen, Appearance first, then every
 * feature's `settingsSections`, then links to its `settingsPages`. The address's fragment names
 * the chosen section, so a link or a reload opens it.
 */
export function SettingsFrame({ features }: SettingsFrameProps) {
  const sections = [
    { id: "appearance", title: "Appearance", icon: PaletteIcon, body: <AppearanceSection /> },
    ...features.flatMap((feature) =>
      (feature.settingsSections ?? []).map((section) => ({
        id: `${feature.id}-${slug(section.title)}`,
        title: section.title,
        icon: section.icon,
        // Each section in a card of its own, which matte panels drop.
        body: (
          <Panel title={section.title} body="flush" state={{ status: "success" }}>
            <Suspense fallback={<SkeletonRows rows={5} />}>
              <section.component />
            </Suspense>
          </Panel>
        ),
      })),
    ),
  ];
  const currentId = useLocation({ select: (location) => location.hash });
  const current = sections.find((section) => section.id === currentId) ?? sections[0];
  // Appearance's settings and their preview pair up on a wide screen.
  const isPaired = current?.id === "appearance";

  return (
    // The section list and the chosen section are sections of the page, side by side from md up.
    // Settings rows are short, so a wide window caps a section at a readable 64rem and leaves the
    // rest to an empty column on the grid, its seam carrying the width; Appearance instead sets its
    // settings and their preview side by side (`pair-grid`), so it takes the width.
    <div
      className={cn(
        "grid section-gap md:grid-cols-settings-frame",
        !isPaired && "min-[1700px]:grid-cols-settings-frame-wide",
      )}
    >
      {/* Keep the active section in view even on a direct link to the last one. */}
      <nav
        aria-label="Settings sections"
        className="relative grid grid-cols-2 content-start gap-0.5 px-3 py-2 sm:grid-cols-4 md:grid-cols-1"
      >
        {sections.map((section) => (
          <Link
            key={section.id}
            to="/settings"
            hash={section.id}
            replace
            aria-current={section === current ? "page" : undefined}
            className={cn(
              SECTION_LINK,
              section === current && "bg-active font-medium text-foreground hover:bg-active",
            )}
          >
            <section.icon aria-hidden="true" className={SECTION_ICON} />
            {section.title}
          </Link>
        ))}
        {/* Pages of their own, such as System health, after the sections. */}
        {features
          .flatMap((feature) => feature.settingsPages ?? [])
          .map(({ label, icon: Icon, to, alert: Alert }) => (
            <Link key={to} to={to} className={SECTION_LINK}>
              <Icon aria-hidden="true" className={SECTION_ICON} />
              {label}
              {Alert !== undefined && <Alert />}
            </Link>
          ))}
      </nav>
      {current !== undefined && (
        <section aria-label={current.title} className="pair-grid flex min-w-0 flex-col section-gap">
          {current.body}
        </section>
      )}
      {!isPaired && <div aria-hidden="true" className="max-[1699px]:hidden" />}
    </div>
  );
}

/** A section title as a fragment id: `Recent runs` → `recent-runs`. */
function slug(title: string): string {
  return title.toLowerCase().replaceAll(/[^a-z0-9]+/g, "-");
}

/** `values` in their order, each with its label from `labels`, which names every one. */
function optionsOf<T extends string>(
  values: readonly T[],
  labels: Record<NoInfer<T>, string>,
): Array<Option<T>> {
  return values.map((value) => ({ value, label: labels[value] }));
}

const THEME_OPTIONS = optionsOf(THEMES, { system: "System", light: "Light", dark: "Dark" });
// Settings' switches can leave the style matching no preset, which shows here unpressable.
const PRESET_OPTIONS: Array<Option<ReturnType<typeof chartStylePreset>>> = [
  ...optionsOf(CHART_STYLE_PRESET_NAMES, {
    default: "Default",
    labelled: "Labelled",
    detailed: "Detailed",
  }),
  { value: "custom", label: "Custom", disabled: true },
];
const LINE_OPTIONS = optionsOf(
  ["straight", "smooth"] satisfies Array<(typeof LINE_STYLES)[number]>,
  {
    smooth: "Smooth",
    straight: "Straight",
  },
);
const AREA_OPTIONS = optionsOf(["none", "fade"], { none: "None", fade: "Fade" });
// Off and On, for every setting that is a switch.
const SWITCH_OPTIONS = optionsOf(["off", "on"], { off: "Off", on: "On" });
const GRIDLINE_OPTIONS = optionsOf(GRIDLINES, { horizontal: "Horizontal", both: "Both" });
const LEGEND_OPTIONS = optionsOf(LEGENDS, {
  key: "Key",
  table: "Table",
  list: "List",
  labels: "Labels",
});

function AppearanceSection() {
  const { theme, chartStyle, hasSingleKeyShortcuts } = useAppearance();
  const preset = chartStylePreset(chartStyle);
  const setChartStyle = (change: Partial<ChartStyle>) =>
    setAppearance({ chartStyle: { ...chartStyle, ...change } });

  return (
    <>
      {/* The settings beside the preview they change (web/DESIGN.md "Page layout"). */}
      <div data-width="half" className="flex min-w-0 flex-col">
        <Panel title="Appearance" body="flush" state={{ status: "success" }}>
          <SettingRow
            title="Theme"
            description="Dark unless you pick another. System follows your device."
          >
            <Segmented
              label="Theme"
              options={THEME_OPTIONS}
              value={theme}
              onChange={(value) => setAppearance({ theme: value })}
            />
          </SettingRow>
          <SettingRow
            title="Single-key shortcuts"
            description="Keys without Ctrl or ⌘, such as ?, / and J."
          >
            <Segmented
              label="Single-key shortcuts"
              options={SWITCH_OPTIONS}
              value={hasSingleKeyShortcuts ? "on" : "off"}
              onChange={(value) => setAppearance({ hasSingleKeyShortcuts: value === "on" })}
            />
          </SettingRow>
          <SettingRow
            title="Chart style"
            description={
              preset === "custom"
                ? "Matches no preset; pick one to reset the switches."
                : "Sets every switch below, for every chart."
            }
          >
            <Segmented
              label="Chart style"
              options={PRESET_OPTIONS}
              value={preset}
              onChange={(value) => {
                if (value !== "custom") setAppearance({ chartStyle: CHART_STYLE_PRESETS[value] });
              }}
            />
          </SettingRow>
          <SettingRow title="Lines" description="Curves or straight segments.">
            <Segmented
              label="Lines"
              options={LINE_OPTIONS}
              value={chartStyle.lines}
              onChange={(lines) => setChartStyle({ lines })}
            />
          </SettingRow>
          <SettingRow title="Area fill" description="A light fill under each line.">
            <Segmented
              label="Area fill"
              options={AREA_OPTIONS}
              value={chartStyle.area ? "fade" : "none"}
              onChange={(area) => setChartStyle({ area: area === "fade" })}
            />
          </SettingRow>
          <SettingRow title="Points" description="A dot on every data point.">
            <Segmented
              label="Points"
              options={SWITCH_OPTIONS}
              value={chartStyle.points ? "on" : "off"}
              onChange={(points) => setChartStyle({ points: points === "on" })}
            />
          </SettingRow>
          <SettingRow title="Gridlines" description="Horizontal only, or both directions.">
            <Segmented
              label="Gridlines"
              options={GRIDLINE_OPTIONS}
              value={chartStyle.gridlines}
              onChange={(gridlines) => setChartStyle({ gridlines })}
            />
          </SettingRow>
          <SettingRow title="Legend" description="A key, a table, a list or end-of-line labels.">
            <Segmented
              label="Legend"
              options={LEGEND_OPTIONS}
              value={chartStyle.legend}
              onChange={(legend) => setChartStyle({ legend })}
            />
          </SettingRow>
        </Panel>
      </div>
      <div data-width="half" className="flex min-w-0 flex-col">
        <Panel title="Preview" state={{ status: "success" }} body="padded" layout="fill">
          <TimeSeriesChart
            state={{ status: "success", data: PREVIEW }}
            label="Chart style preview"
            emptyMessage=""
            unit="usd"
            colorBy="harness"
            yTitle="USD per hour"
            size="fill"
          />
        </Panel>
      </div>
    </>
  );
}

const HOUR_MS = 3_600_000;
// Two harnesses' spend over 48 hours, drawn only to show the chart style; it reads no data.
const PREVIEW_START_MS = Date.UTC(2026, 0, 5);
const PREVIEW: TimeSeriesData = {
  bucket: { count: 1, unit: "hour", time_zone: "UTC" },
  times: Array.from({ length: 48 }, (_, hour) => PREVIEW_START_MS + hour * HOUR_MS),
  series: [
    { id: "claude-code", name: "Claude Code", values: previewValues(6, 0) },
    { id: "codex", name: "Codex", values: previewValues(2.5, 2) },
  ],
};

/** A smooth daily rhythm around `level` dollars an hour, shifted by `phase` hours. */
function previewValues(level: number, phase: number): number[] {
  return Array.from({ length: 48 }, (_, hour) => {
    const day = Math.sin(((hour + phase - 8) / 24) * 2 * Math.PI);
    return Math.round(level * (1 + 0.8 * day + 0.15 * Math.sin(hour)) * 100) / 100;
  });
}

interface Option<T extends string> {
  readonly value: T;
  readonly label: string;
  readonly disabled?: boolean;
}

/** A segmented control over `options`; pressing the selected segment keeps it selected. */
function Segmented<T extends string>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: ReadonlyArray<Option<T>>;
  value: T;
  onChange: (value: T) => void;
}) {
  return (
    <ToggleGroup
      variant="segmented"
      aria-label={label}
      value={[value]}
      onValueChange={([pressed]) => {
        const option = options.find((candidate) => candidate.value === pressed);
        if (option !== undefined) onChange(option.value);
      }}
    >
      {options.map((option) => (
        <ToggleGroupItem
          key={option.value}
          value={option.value}
          disabled={option.disabled === true}
          className="pointer-coarse:relative pointer-coarse:min-w-11 pointer-coarse:after:absolute pointer-coarse:after:inset-x-0 pointer-coarse:after:-inset-y-2.5"
        >
          {option.label}
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  );
}
