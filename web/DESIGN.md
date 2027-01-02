---
name: scry
description: Self-hosted observability for coding-agent sessions. A calm operations tool on one neutral surface, sections meeting edge to edge on 1px seams, grey type carrying the hierarchy, colour only for status, harness marks, chart series and a cobalt accent.
colors:
  # Dark, the primary theme.
  ground: "#121212"
  card: "#121212"
  shell: "#121212"
  well: "#222222"
  title-row: "#1a1a1a"
  hover: "#1e1e1e"
  pop: "#222222"
  pop-hover: "#2c2c2c"
  active: "#2c2c2c"
  row-selected: "#202020"
  prompt-band: "#1e1e1e"
  border: "#2e2e2e"
  axis: "#2a2a2a"
  title-rule: "#262626"
  grid: "#202020"
  line: "#232323"
  input: "#393939"
  line-3: "#7a7a7a"
  fg-0: "#ededed"
  fg-1: "#bdbdbd"
  fg-2: "#a6a6a6"
  fg-3: "#999999"
  cobalt: "#4563e6"
  accent: "#8ea3f5"
  primary-tint: "#18203a"
  ok: "#5ac38b"
  warning: "#e5b04f"
  critical: "#f0675f"
  ok-tint: "#182a21"
  warning-tint: "#241e10"
  critical-tint: "#2a1615"
  claude: "#e4815b"
  codex: "#d9dce2"
  model-opus: "#e4815b"
  model-sonnet: "#e3a68c"
  model-haiku: "#9c5a42"
  model-codex: "#ededed"
  model-gpt: "#a3a7b0"
  model-openai-3: "#71757e"
  series-1: "#a3bd4f"
  series-2: "#48ab9f"
  series-3: "#d4a24c"
  series-4: "#cf7b9c"
  neutral-1: "#d5d9e0"
  neutral-2: "#a8afbb"
  neutral-3: "#7e8593"
  neutral-4: "#666d7b"
  kind-1: "#06b3b8"
  kind-2: "#be73db"
  kind-3: "#c43a82"
  kind-4: "#108cbf"
  span-turn: "#5c6371"
  span-llm: "#7189ec"
  span-tool: "#48ab9f"
  span-hook: "#a48be6"
  heat-1: "#283152"
  heat-2: "#2f3d6f"
  heat-3: "#354a8e"
  heat-4: "#3d58ad"
  heat-5: "#5470c8"
  heat-6: "#7088da"
  heat-7: "#92a5e8"
  heat-8: "#b9c6f3"
  map-1: "#232a3f"
  map-2: "#29345a"
  map-3: "#2f3f74"
  map-4: "#384c90"
  map-5: "#455cab"
  map-6: "#647dcb"
  map-7: "#8096dc"
  map-ink-light: "#eef1f8"
  map-ink-dark: "#10141f"
  # Light: the same tokens, suffixed -light.
  ground-light: "#f4f4f4"
  card-light: "#f4f4f4"
  shell-light: "#f4f4f4"
  well-light: "#f7f7f7"
  title-row-light: "#f6f6f6"
  hover-light: "#f6f6f6"
  pop-light: "#ffffff"
  pop-hover-light: "#ededed"
  active-light: "#efefef"
  row-selected-light: "#fafafa"
  prompt-band-light: "#ecedf2"
  border-light: "#d4d4d4"
  axis-light: "#d9d9d9"
  title-rule-light: "#dedede"
  grid-light: "#e3e3e3"
  line-light: "#efefef"
  input-light: "#e0e0e0"
  line-3-light: "#8a8a8a"
  fg-0-light: "#111111"
  fg-1-light: "#4f4f4f"
  fg-2-light: "#6b6b6b"
  fg-3-light: "#707070"
  cobalt-light: "#2343c8"
  accent-light: "#2343c8"
  primary-tint-light: "#e6ebfa"
  ok-light: "#18703f"
  warning-light: "#8a5800"
  critical-light: "#b5332c"
  ok-tint-light: "#ddf0e5"
  warning-tint-light: "#fdf5e7"
  critical-tint-light: "#fff0ee"
  claude-light: "#cc663f"
  codex-light: "#1f1f1f"
  model-opus-light: "#cc663f"
  model-sonnet-light: "#a84b2d"
  model-haiku-light: "#793e2c"
  model-codex-light: "#181818"
  model-gpt-light: "#51545a"
  model-openai-3-light: "#898c94"
  series-1-light: "#6f8a25"
  series-2-light: "#23867c"
  series-3-light: "#b07a1c"
  series-4-light: "#b4557a"
  neutral-1-light: "#2c3038"
  neutral-2-light: "#565d69"
  neutral-3-light: "#6d7480"
  neutral-4-light: "#868c97"
  kind-1-light: "#007d84"
  kind-2-light: "#8e4fb5"
  kind-3-light: "#a8336f"
  kind-4-light: "#0b6a9c"
  span-turn-light: "#858c9b"
  span-llm-light: "#3f5bd0"
  span-tool-light: "#23867c"
  span-hook-light: "#8063c9"
  heat-1-light: "#d3daf3"
  heat-2-light: "#b4c1ee"
  heat-3-light: "#95a8e8"
  heat-4-light: "#768fe1"
  heat-5-light: "#5876d9"
  heat-6-light: "#3e5ece"
  heat-7-light: "#2a47b8"
  heat-8-light: "#1d3594"
  map-1-light: "#dbe1f5"
  map-2-light: "#c3cdf0"
  map-3-light: "#a3b3e9"
  map-4-light: "#7e95df"
  map-5-light: "#5170ce"
  map-6-light: "#3c5bc4"
  map-7-light: "#26419f"
  map-ink-light-light: "#ffffff"
  map-ink-dark-light: "#131826"
---

# scry web design system

scry's web design. Thesis: an intentional, focused interface with actionable insight. Each panel answers a question the reader would act on; the best chart needs no sentence to explain it. The frontmatter holds both themes from `web/apps/app/src/styles.css`: dark, the primary one, under each key, and light under the same key suffixed `-light`. A few older keys differ from their CSS names: `ground` is `background`, `shell` `rail`, `well` `muted`, `hover` `accent`, `pop` `popover`, `fg-0` `foreground`, `fg-2` `muted-foreground` and `accent` `primary`.

## Shell

- **Sidebar** (240px, folds to a 56px icon rail; the state is kept in this browser): the logo at the top, the page links (Home, Sessions, Usage, Tools, Latency, Monitors with its firing count, Query) with Lucide icons in muted grey and the current page's icon in the accent, and System health and Settings pinned at the foot. The collapse toggle is a 28px icon button at the logo row's top right, its glyph on the rail's 20px edge; folded, it holds the rail's top slot, so toggling shifts nothing (Ctrl/⌘+B). No explorer tree.
- **Page filters in the sidebar** between the page links and the pinned settings (`SidebarFacets`, `components/shell/sidebar-facets.tsx`): Sessions, Tools and Monitors render their facets with counts there; the region scrolls and fades at its foot. Folded, the rail shows a Filters button that opens the same facets in a flyout. Pages without filters hide the region. The whole filter row toggles its value. A logo or rounded square identifies the series at the left and a check appears at the right when selected.
- **Sidebar spacing:** one rhythm for every sidebar section: 12px sides and 12px top and bottom, 28px rows 2px apart, 12px between filter groups, and 20px to every row's icon and every filter group's label (one left edge for logo, links, filters and settings). The collapsed icon column keeps the same 12px sides.
- **Sidebar sections:** the logo row (as tall as the top bar, so its line meets the top bar's), the page links, the page's filters filling the rest and scrolling inside, and the pinned foot, one line between neighbours. A page without filters hides their section and its line, so links and foot need no box between them.
- **Top bar** (44px), the page's header bar: the page name, then its breadcrumb (`HeaderCrumbs`: "› f7ca3437 copy" on a session, "› Bash" on a tool); at the right, the page's controls and primary action (`HeaderActions`: Monitors' New monitor, a session's previous and next, Copy link and Export Markdown, the Query toolbar), then, on a page that shows money, the cost basis button ("Total ▾", whose menu "Show costs as" offers Total (API prices), Spent and Plan value, each with a line saying what it counts), then the time button (wide enough for a custom range), Search (⌘K) and the notification bell. The bell opens Needs action on any page. Settings stays at the foot of the sidebar and in Pages on phones. `components/shell/header-slots.tsx` portals both slots into the bar. When the bar is full, the crumbs slot gives way first, then from 640px the time button (at most 320px wide for a custom range) truncates its label so the page name stays readable and the bell keeps its place on the bar's edge. Latency's measure and filter are the widest controls, 331px with Time to first token and a harness picked, so below 1,024px they leave the bar for a row that leads the page, its last hour's reading after them from 640px. From 1,024px the reading sits in the crumbs slot, so it truncates first.
- **Shell surface:** the sidebar and top bar sit on the page's own surface, bounded by a hairline on their inner edges, so the shell never melts into the page.
- Tab titles read "PAGE · scry".
- The skip link ("Skip to content") comes first in the tab order, before the sidebar.

## Page layout

Every page is the header bar, then a grid of sections, with no lone row of controls between them, except Latency's below 1,024px ("Top bar"). On wide screens (a viewport of 1,680px or more, a 1,440px content area with the sidebar open), a section that reads well at about 700px of content (a short table, a legend, a key-value list, a small chart) declares `data-width="half"`, and two such neighbours sit side by side on the page's seams (`page-grid`, or `pair-grid` for a group inside a section); below that width every section stacks, and wide time series and wide tables always span the page. Halves pair in source order, so a page orders them by meaning (the two things a reader compares, a breakdown beside its total), and a half without a partner spans the page rather than leaving a hole. Inside every section no label reads across a gap: legends and key-value lists cap their width near 56ch, as a table's text column does. A section's own toolbar sits in its title row: Sessions is one full data table whose title row holds the search, Group by, Columns 9/14, the sort and the count ("333 sessions · 3 running", never repeating the picker's range), with the range histogram inside the section. On a phone (below 640px) its rows show Status as its mark alone and hide Model, Project and the chips, so the title leads. Counts and summaries go in the title row of the section they describe, as Monitors' "1 firing, 22 of 26 monitors on".

## Colour

The page, sidebar, top bar and sections share one neutral ground (`card` equals `background`). Dark mode uses equal red, green and blue values for surfaces, text and rules. Section and table headers sit halfway between the ground and the muted control fill. Lighter greys distinguish hover, selection and popovers. The selected page keeps its cobalt icon and the selected row its cobalt edge. Colour also identifies actions, status, harnesses and chart series.

| Role              | Tokens                                                                                                                                           | Use                                                                                |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------- |
| Surface           | `background`, `card`, `rail` (one value)                                                                                                         | page, sections, sidebar, top bar                                                   |
| Second tone       | `accent`/`rail-hover`, `active`/`rail-active`, `popover`, `pop-hover`, `muted`, `prompt-band`                                                    | hover, selected, popovers, segmented-control wells, a person's prompt              |
| Rules             | `border`, `axis`, `title-rule`, `grid`, `row-rule` and `line` (row rules), `input` (control outlines), `line-3` (marks at 3:1)                   | see "Line hierarchy"                                                               |
| Text              | `foreground`, `fg-1`, `muted-foreground`, `fg-3`                                                                                                 | the hierarchy, all at 4.5:1 or more on card and ground                             |
| Accent            | `cobalt` (fills: primary buttons, checkboxes, switches), `primary` and `cursor` (text, focus rings, the time cursor, selected tab and row marks) | the only accent                                                                    |
| State             | `ok`, `warning`, `critical`                                                                                                                      | always with an icon and a word                                                     |
| Series            | `series-1..4`, `neutral-1..4`                                                                                                                    | chart series; repositories in the sessions chart; `neutral-*` also the money split |
| Harness and model | `claude` (Anthropic clay), `codex` (OpenAI monochrome), `model-*`                                                                                | harness marks and model series, logos beside names                                 |
| Magnitude         | `heat-1..8`, `map-1..7`                                                                                                                          | one cobalt ramp, low to high                                                       |

### Line hierarchy

The lines below run from strongest to quietest. Ratios compare each line to the page ground (#f4f4f4 in light mode and #121212 in dark mode).

| Role                             | Token        | Light           | Dark            |
| -------------------------------- | ------------ | --------------- | --------------- |
| Section borders and seams        | `border`     | #d4d4d4, 1.35:1 | #2e2e2e, 1.38:1 |
| Chart axis baseline              | `axis`       | #d9d9d9, 1.28:1 | #2a2a2a, 1.31:1 |
| Title-row and table-header rules | `title-rule` | #dedede, 1.22:1 | #262626, 1.24:1 |
| Gridlines and tree guides        | `grid`       | #e3e3e3, 1.17:1 | #202020, 1.15:1 |

Row rules (`line`) are never stronger than the title-row rules (1.19 to 1 for #232323 in dark mode and 1.05 to 1 for #efefef in light mode). A tree guide is 1px on a whole pixel, the same token in every tree, visible only when looked for. `line-3` is the one line at 3:1, for marks rather than chrome: a checkbox's border, an input's hover and focus outline, and the waiting hatch's stripes and ring.

### Hover cards

Every tooltip and detail card is one component (`hover-card.tsx`) with the chart tooltips' anatomy: square like every surface, the `popover` surface with the elevation shadow, 8px by 10px padding, 12px type on 20px lines; an optional muted 11px title (the bucket, the step, the period); rows of a name and a right-aligned tabular value (`CardRow`, with a swatch for a series); footer rows and compared periods under a hairline (`CardDivider`); caveats as muted notes (`CardNote`). Money inside is the shared money figure (`$`, `≈$`, `?$`) with the kind's name as the row label (`MoneySplit`); zero rows are left out unless the zero is the point. Canvas charts build the same classes (`HOVER_CARD`); hand-drawn charts use `PointerCard`.

- Plain tips (an icon button's name, a truncated name) use `Tooltip`; a cut text's tip opens on hover, on keyboard focus, or after a long press on touch. Detail cards open on hover and on keyboard focus after the 400ms delay and close on leave or blur. An info icon or a small pin trigger (`InfoTip`) also opens on a tap or a press and closes on a tap outside or Escape.
- Inside a clickable row a click navigates and never opens a card: a row's cards open on hover, or while `j` and `k` hold the row's keyboard focus, never on a mouse press.
- Pickers and menus (time range, appearance, the sidebar's filters) are popover panels on the same surface and shadow, with their own padding.

## Colour in charts and tables

- One chart colour system: cobalt for the measure (a total, a figure's sparkline, a chart of one measure), muted grey dashes for a comparison (the previous period), creator colours on whatever is drawn per harness or per model (a "by harness" or "by model" split, a small multiple per model, a model row's bar), never on a total. A model's name needs no swatch where its own chart or bar already wears its colour.
- Tiny money: an amount that rounds to nothing reads `<$0.01`, with its kind's prefix in the money figure's fixed slot like any other amount (` <$0.01`, `≈<$0.01`, `?<$0.01`), so a column's tiny amounts line up with its others; every money cell uses the shared money figure.
- Tinted cells: in the few table columns where comparing size is the point (cost and calls per harness or model, a session's cost), the cell's background scales with its value within the column, cobalt from 6% to 34%, so text keeps AA contrast; failure counts use the semantic red the same way. Never decoration. Only plain-number cells take a tint: a cell that draws (an in-row bar, sparkline, range or dot plot, `TableCell variant="chart"`) never does, since its marks already show the size. At most one tinted column per table, unless two are each the point (Accounting's two loss columns).
- Attention rows: a row that needs action (a critical or firing alert, a failed session, a quota used up or ahead of pace, a tool failing often) carries the semantic red or amber tint (`TableRow level`) across the whole row, chart cells included, and a 2px leading edge in the same colour, keeping the 32px grid, the seams, the selected bar and hover. Every whole-row state (attention, selected `row-selected`, hover, and hover over attention, an overlay that lightens in light and darkens in dark) keeps every mark at 3:1 and every text at 4.5:1 in both themes (the light tints sit at or above the ground's luminance, since the creator colours are tuned to 3:1 on it). Marks use the chart accent (`primary`), never `cobalt`, which is a fill.
- Hover lands on the row under the pointer: rows are positioned, so a row link's stretched box covers its own row only.
- One meaning per colour: cobalt is the accent, the measure and magnitude; red and amber only status.
- The money split (Own and Subagents, Person and Harness, the "By agent" ribbon) takes the neutral ramp, never series colours: its largest part `neutral-2`, then `neutral-3` and `neutral-4`, and the strongest step, `neutral-1`, only past the third part, so a split never reads as the monochrome harness mark.
- Model and harness colours by creator: Artificial Analysis's creator colours, read from artificialanalysis.ai on 2026-11-15: Anthropic #cc785c, OpenAI #1f1f1f (its light-grey inverse #d9dce2 in dark), Google #34A853, Meta / Muse #0089f4, DeepSeek #2243e6, Alibaba / Qwen #ff7018, Mistral #f32e02, xAI #736cd3, Kimi #047AFE, Z AI #1c7ff8, MiniMax #EB3568, NVIDIA #76b900. One map in the chart palette, keyed by the model's creator; an unknown creator draws neutral grey; a creator's models share its hue in steps (Opus, Sonnet and Haiku in clay). Claude Code and Codex follow their makers. Antigravity and Google models use the blue from [Google’s Antigravity icon](https://antigravity.google/favicon.svg) (#3186ff). A creator colour that sits next to cobalt (DeepSeek, Kimi, Z AI, Meta) takes a lighter tint of its own hue, so it never reads as the accent; in light mode a colour short of 3:1 against the ground is darkened in its own hue until it reaches it. Cobalt is on no category palette: GPT is never violet, timeline model calls take their model's creator colour, and series-1 is an olive.

## Interactions

- Focus and selected frames draw above a container's children (`focus-frame`: an inset 2px ring on `::after`, a scrolling child marked `data-scroll-frame` framed by its still parent), so full-bleed rows, code blocks and charts never cut the frame and its toggling moves nothing.
- Every hover, selected or tinted box keeps the row inset around its content: at least 12px left and right, 4px top and bottom (a list or legend row is a table row, with the same `pl-5`/`pr-5` edges, 32px height and states).
- A figure is readable at rest: its key or labels show without hovering, and hover only adds exact values. A figure and the rows that key or break it down are one section under one title: no column header or rule between them.
- No layout shift and no scroll reset: tabs, switches, toggles and previews move nothing else (reserved heights, previews overlay or take a fixed slot; the page keeps a stable scrollbar gutter), each tab keeps its scroll (a session's tabs keep their own folds, filter, selection and scroll while another tab shows, and `[` and `]`, the previous and next session, keep the current tab), and a list keeps its scroll and selection when you come back to it.
- Charts (shared in `ChartFrame` and the engine): a hover crosshair or highlight with exact values; hovering a legend entry highlights its series and clicking it, or pressing it from the keyboard, hides or shows it; keyboard focus, the arrow keys stepping the tooltip; click-through to the filtered page where one exists. Hover is one state per linked group: a leave waits a frame so the gap between charts never clears it, and it clears on blur, scroll, resize, a hidden tab, a route change and Escape, every linked chart dropping its pointer and tooltip together. Selection (a brush, a locked point, a selected row) is separate, visibly marked, cleared by Escape or a second click. An interactive chart is a group (`role="group"` on SVG charts, a focusable figure on canvas ones), never an image; only a static spark is an image.
- Shortcuts: Settings → Appearance has a "Single-key shortcuts" Off/On setting. Off stops single-key and chord shortcuts (`j`, `k`, `[`, `]`) and hides their key hints; modifier shortcuts (⌘K, Ctrl/⌘+B) keep working.
- Hit areas: every button's hit area is at least 24px, and 44px under a coarse pointer, centred on it without changing its drawn size.
- Tables (one shared `Table`): sortable headers, column resizing, a sticky header on the title-row step, numbers right-aligned, hover, a row opening by click or keyboard, column visibility where a table has many columns, filters only on large tables whose rows grow with the data.
- Column widths: every column is as wide as its content, header label included; one column, the name or title (`TableHead isFill`, else the first), takes the rest. A column that draws (a bar, sparkline or range) has a fixed rem width; a text column keeps a truncating `max-w` cap. The fill column's content is as wide as it needs up to about 56ch (plus room for its badges), so a long title truncates with an ellipsis and its badges sit right after it, never pushed to the far edge; every other column keeps its content width at 1440, 1920 and 2560, nothing scrolls sideways at the default widths, and a column a reader widened keeps its width. Nothing in a cell reaches past its cell or row (a spark keeps its height bound; a flush spark is only for a headline tile).
- Resizing: every column but the last has an 8px handle at its right edge, with no line at rest, a 1px divider while the header row is hovered (stronger under the pointer), and a 1px cobalt line down the table while it drags. The first drag fixes every column at its width, so only the dragged column changes and the ones after it move; a double click fits the column to its content; every column keeps at least its header's width. Every handle narrows its column as well as widens it, down to its header's width; the fill column keeps no fixed width (its width is saved only when its own handle moves), so restored widths wider than the container scroll sideways and narrower ones give the fill the slack. At its default columns a table never scrolls sideways: Sessions picks its default columns by its own width (a ResizeObserver), adding Branch, Turns, When, Tokens and Context peak while each fits beside a capped title, whose column keeps a 160px minimum. From 640 to 1,280px it sheds default columns in order (Model, Project, Errors, Duration, then Started), so nothing scrolls sideways at tablet widths. Widths persist per table, and Reset view clears them.
- Whole rows open: a row that opens something is one stretched link (`ROW_LINK`: the row's main link or button covers the row with its `::after`, a real anchor, so Cmd-click, middle click and copy link work); the row's own controls and tooltip triggers sit above it and keep their action, a click elsewhere passes to the link, a drag that selects text doesn't navigate, and the pointer shows across the row. Keyboard focus lands on the one link, its frame drawn around the row.
- Code blocks: Wrap and Copy are icon buttons inside the block at its top right, muted and always shown, each with the shared tooltip; Wrap shows a pressed state, Copy turns into a check for 1.5 s. The block's padding is the same in every state, so toggling moves no text: unwrapped, the controls float on a chip in the block's background with a short fade over a long line; wrapped, only the lines beside them stop short. Blocks in details panels and narrow columns open wrapped. A title row sits directly on its block, with no strip between.
- Stream rows: log-like streams (the live tail, the waterfall's spans) use one 28px row (`StreamRow`) with tabular figures and the pointer and selection backgrounds; tables stay at 32px.
- Turn headers, tool-call groups, "Read N results" lines and harness notices use the title-row tone. A person's prompt sits on `prompt-band`, neutral grey in dark mode and a faint cobalt tint in light mode. Muted text keeps 4.5:1 contrast on both. Replies have full contrast on the ground. Thinking and timestamps use muted text.
- The timeline opens with no step selected and gives the trace its full width; the 460px inspector column opens beside it only for a step the reader picks, and its close button, Escape or a second click on the step closes it again. Its label gutter is 420px (192px in the flame view), or 60% of the pane under 1,100px.
- Every money figure, chart, ranking and table shows the top bar's one cost basis: Total (every kind at API prices, `≈`, the default), Spent (bare) or Plan value (`≈`). A bare `$` means money spent only: every money figure, key, ribbon and tile carries the basis's prefix, except that a split by billing kind marks each kind with its own (`$`, `≈$`, `?$`). No panel carries a basis switch of its own. A Cost column shows the basis's amount per cell and tints and sorts by it (the Sessions list's sorts on the server, through `GET /sessions?basis=`); its hover card splits every kind, with a "Total (API prices)" foot row when two or more kinds make it up.
- Responsiveness budget, per route in typical and rough data: hover-to-paint and crosshair move-to-paint one frame (16ms) at p95, interaction to next paint under 100ms for clicks, tab switches, sort and filter, and no long task over 50ms during a pointer sweep. Hover feedback is CSS (`:hover`, `:focus-visible`) or a data attribute set through a ref, never React state per row; it has no transition. Rows and chart marks are memoised, so a hover re-renders only the hovered element or the readout; lists past about 100 rows are virtualised.
- Reset view: a 28px icon button (`ResetView`) at the right of a section’s title row, just before any grouping controls in a chart header, shown while a chart's hidden series, or a large table's sort, filters, widths, columns or scroll differ from their default; its slot is kept, so nothing shifts when it shows.

## Development-only data menu

In development a popover at the sidebar's foot (one row, so it takes no room from the filters) picks the data set the dev server answers from (the synthetic typical week, new install or rough data, or live) and how `/api` answers (Network: Normal, Loading, Slow, Failing, or Partial, which fails a fixed quarter of the endpoints and slows another), so every page's states can be seen. Production bundles never include it.

## Sections

Every page renders its sections from the same tokens and shared utilities: `section-gap` lays sections out edge to edge on 1px seams of the border colour, `page-grid` runs a page's main to the shell's borders and closes its last row with a rule, and the row classes (`cell-rule`, `head-rule`, `row-rule`) draw table and list rules. Layout, sections and chart marks are square; interactive controls keep 4px.

- A section that pairs a figure with its table is two halves with no divider: the figure and its key one group centred in the left half, the table edge to edge in the right half with its header flush under the title row, as a standalone table sits (Tools' call map, Usage's Activity by hour, whose busiest hours sit beside their values with a bar taking the spare width). Narrow, the halves stack, figure first.
- A panel's sections (a span's facts, Tokens by kind, Arguments, Result, Attributes; any drawer or detail pane) take one title class (`panel-title`) and one bottom padding (`panel-section`), so the space above a section's first line equals the space below its last, within 2px. A value in a label-value list starts at its column's left edge: money there sets its `≈`/`?` prefix inline (`MoneyCell prefix="inline"`); the fixed prefix slot is only for a right-aligned number column.
- A page scrolls only to its last section: nothing out of the flow (a chart's tooltip box, a popover, a measuring node) adds height or shows while closed.
- Sections run to the shell's borders and stretch so neighbours end level; a column's last section grows to its foot. Side-by-side sections keep one column split down a page so seams line up.
- A section's title sits in a 44px title row, as tall as the header bar, with a rule under it (`section-head`); its controls are 28px, so every control has 8px above and below. Content starts 12px under the rule (`--section-head-gap`). A section that is only its title row closes on the seam instead.
- No thin strips with controls: controls live in the header bar or a section's title row. Latency below 1,024px is the one exception ("Top bar" above). A form's controls sit in its rows, each with room.
- Tables and row lists span their panel: the last column ends on the right content edge, extra width going to the column that can use it (a bar, a title), never to a gap between two columns. A numeric column's header ends on that edge too: its sort arrow leads the label. A section's link to its full list sits at the title row's right ("All sessions"); on a phone, where the words don't fit, it becomes an arrow icon, its words kept for screen readers.
- One-line rule: no two horizontal lines ever sit closer than one 32px row. Where a section's content starts with a table, the title's rule is the only line above the table's header row: the table draws no top line of its own (`Table`'s `ruled` variant, which opens with one, is only for a table that follows other content in a section), and its header keeps its bottom rule. A list's first row draws no rule under its title; group rows are 32px like every other row.
- Table row and header rules reach both edges of their section.

## Alignment

Every section has one content edge, 20px in from each side. Titles, a table's first-column text, chart plot-left and legends start on the left one; numbers and the title row's controls end on the right one. Bordered or filled controls (outlined buttons, inputs, search boxes, selects, a segmented control's well, chips) put their box on the edge; borderless ones (ghost and `menu` buttons, tabs, icon buttons) put their glyphs on it, their hover box hanging outside. Near-misses are made equal or deliberately different (an indent step of 12px or more). Icons and text share one vertical centre; status and brand marks sit in one 14px icon box. Spacing comes from the Tailwind scale, inner gaps smaller than outer ones.

Measure this on the rendered pages: glyph edges against each section's content edge, table columns, title rows and rows across side-by-side sections, lines closer than a row, icon centres, rows outside the grid, and every control's computed look by role and place.

## Controls

One look per role and place, from the shared components:

| Place                  | Height                              | Components                                                                                                                                                                                                                     |
| ---------------------- | ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Header bar             | 28px                                | `Button` `default` or `icon-phone` (`primary` for the page's main action, outlined for the rest), `ghost` `icon` for icon-only; the time button, Search and the bell                                                           |
| Section title row      | 28px                                | `Button` `default` (`menu` for a dropdown such as Group by or Duration ▾, borderless, its glyphs on the edge with `-ml-2.5`; `ghost` for an action; `icon`), the segmented `ToggleGroup`, `InputGroup` search and filter chips |
| Section body and forms | 28px                                | inputs, selects and buttons at their default sizes                                                                                                                                                                             |
| Tabs                   | 40px page tabs; 44px in a title row | `Tabs`                                                                                                                                                                                                                         |

Dropdowns and segmented choices that set what a section shows sit at the title row's right; a title made of menus ("Spent ▾ by harness ▾") sits in the title's place at the left. The breadcrumb's inline copy-id button is the one control smaller than its place.

## Type

IBM Plex Sans with tabular numerals on by default; IBM Plex Mono only for ids, code, SQL, commands and paths. Model names are words in Plex Sans through one formatter (`lib/model-name.ts`): `claude-opus-5-5` reads "Opus 5.5", `gpt-6.1-sol` "GPT 6.1 Sol", `gemini-helium-high` "Gemini Helium High" and `grok-4.1-fast` "Grok 4.1 Fast". Unrecognised ids stay as recorded. The raw id stays in titles and wherever an id is copied or filtered. Letter-spacing 0. 11px is the floor: ticks, badges and chips; 12px labels and secondary lines, 13px body and table text, 12px table numbers (`data-variant=numeric` cells, so a figure column stays compact beside its label), 13px semibold section titles (`section-title`), 24px headline figures; one weight of emphasis (`font-medium`). Sentence case. One duration format everywhere, spaced (`8 m 54 s`, `1.2 s`, `340 ms`); relative times in prose read "in 1 h 44 min".

## Spacing and density

- Rows and table headers 32px, group rows too. Table cells `px-3`, 20px on the first and last.
- Sections use a 44px title row (`section-head`) with 20px on each side. Inline controls align with the content's right edge. Padded bodies have 12px above and below their content. Side-by-side title rows share one height across the seam. Sections meet on 1px seams with no page edge.
- Gestalt as the test: space inside a group is smaller than between groups; one grey (`muted-foreground`) for secondary text and one weight (`font-medium`) for emphasis; a section's header and space form its region with no lines splitting it; columns, numbers and icons share x positions down the page; data stands forward, chrome recedes; hovering a legend item dims the other series; any element whose job another already does goes.
- Size to content: a panel, tile or column is as big as its information needs. Align: numbers, labels, icons and sparklines in sibling tiles, rows and legends share baselines and x positions; every status mark sits in one fixed 14px icon box. Scale: list-like panels are designed for 5 to 10 items.
- Subtext earns its place: explanations live in info tips beside the title or value they explain; visible captions are only units, a time range that differs from the page's, and warnings.
- In-row visuals stay when readable at their size and faster to scan than the number beside them (a magnitude bar by a cost, a context gauge by its percentage, a failure bar by its rate); a sub-pixel tick, a flat line or a duplicate goes.

## States

Loading, empty and error are designed states of every panel, table, chart, tab and popover, held to the loaded state's alignment and spacing.

- **Loading:** a skeleton at the loaded layout's exact size and position (32px rows with their rules, `SkeletonRows`; a chart's axes frame; tile baselines), so arriving content shifts nothing; a quiet pulse, no spinner inside a panel; section titles and controls stay real. Skeletons are for a first load: a control that swaps a panel's data (a filter, a split, a span) keeps the last data on screen while the new data loads.
- **Error:** the one error row (`PanelError`): at the panel's padding, a 44px row with the icon, a short plain message and Retry on one centre line (no Retry when the same request can only be refused again, such as a span past a backtest's budget); the raw problem waits in its tooltip (`describeError` maps the server's problems: busy, internal, not found, invalid, no response, timeout). A failed panel keeps its title and its place in the grid; a page that fails as a whole shows one section with that row and a way home.
- **Partial:** pages don't wait for the install's time zones; each zone-keyed panel waits, or fails, in its place, so one slow or failed read never holds the page. If the zone list itself fails, panels read in the reader's or the browser's zone and show their own state.
- **Empty:** a panel's empty message starts on its 20px content edge, like every other text in it; a chart names its gap in the plot's centre.
- **Caveats:** a condition that qualifies a figure, column or section while it holds (unpriced calls, a sample of the newest rows, billing unknown, stale or lagging data, partial results, truncation, a permission reason) never shows as text or a row of its own. An amber warning icon (`WarningTip`, lucide triangle-alert, in the info icon's 24px box) appears right after the info icon, one icon gap away, or after the label or title where there is none; its hover card holds only the caveat in plain words, saying what it means for the figures ("1,200 GPT 5.6 Terra calls have no price, so Spent leaves them out"), then its action where one exists. Keyboard focus opens it; the message is its accessible name. Where something follows the icons, `WarningSlot` keeps its room so its appearing moves nothing. A panel's caveat (a failed refresh with data still shown) appears even when its title is hidden, its title row then holding the icon. Errors that block a panel keep the error row; empty states keep theirs.
- **History import:** the one caveat with a row of its own, because it qualifies every total on the page: while old sessions are still being imported, `HistoryImportNotice` leads each page whose totals leave them out (Home, Sessions, Usage, Tools, Latency and System health) with one line that names the import and how many sessions are ready. A screen reader hears it once, never each new count. Home's and Sessions' empty states name the import too, never a wider range or fewer filters. A few sessions waiting is ordinary and shows nothing.
- **A monitor that is off:** its editor leads with one line saying that a save leaves it off, since the form doesn't show the switch.
- **Sidebar:** while a page's filter counts load, their places hold skeletons; if they fail, one quiet line says so and each count reads "–", never a false zero.

## Charts

- A chart in a paired half takes the `fill` size (the default height as its minimum, growing to the section), so a pair ends level.
- Charts fill their section: no gutter before the plot, axis labels hug it, compact one-line legends, Plex Sans tabular figures, thin gridlines, square marks.
- Padded sections leave 12px above and below the content. Allow for the line height of the last legend row when balancing it against a bar. Leave headroom over the highest mark and room below the axis labels.
- The shared time cursor (`lib/time-cursor.ts`): hovering any time chart or track lights the same moment on every time chart on the page. It carries the pointer's exact time, updated once a frame; the lines and the ruler's flag move themselves (`translateX`) and never re-render React. In a linked group the crosshair stays on the pointer, and each chart snaps only its own readout (its dots, its values, its highlighted bar) to its own bucket, so a coarse chart never limits what a finer neighbour shows; a lone chart's line may sit on the bucket its readout shows. Where a section stacks time tracks, one cursor line runs unbroken through all of them (`TimeCursorColumn`), and its time label sits in the axis row on the tick labels' line, hiding any tick label it would cover.
- A chart's key line always shows, naming its one series where there is only one, and an empty or loading chart holds the line, so every chart in a panel keeps one height and switching figures moves nothing; a legend arrives new with each chart rather than sliding from the last one's.
- A selected figure tab's bolder label keeps its width when unselected; a headline tile never cuts its value or its change.
- Tokens by kind is one figure everywhere (`TokenMix`): a 20-cell waffle, each kind's share rounded by largest remainder, every kind with tokens at least one cell, in the token-kind colours (never cobalt); its hover card reads each kind's tokens and share.
- A model's or harness's key is a square in its series colour, then the maker's logo when there is one (`SeriesMark`, `ModelMark`). A logo keeps its maker's own colours, or the text colour when the mark has none, and is never tinted. Other keys use `Swatch`. Keep the series name alongside the mark.
- Mini-charts explain themselves: every in-row bar, capsule, strip, sparkline and waffle reads its own value and label on hover in the shared card, and a figure whose shades carry meaning has a key (Turn by turn's context: slate at the turn's start, model colour for growth, an outlined box where it shrank, a hairline for no change).
- Bar sparks run edge to edge, 1px apart, from the box's floor; in a tile they sit flush on its bottom border, each bar reading its own label ("Turn 3 · $2.10").
- Details panels (span, tool call, step, error) keep compact metadata and an attributes list, every section under the same title row as Attributes. A span's tokens are one "Tokens by kind" section: the total in its title row, the waffle on its own full-width row (20 equal cells, 2px gaps), then one row per kind in the waffle's order as its key (swatch, name sized to the longest, count and share together at the right), cache write's 5 m and 1 h split on one muted line that never wraps; hovering a row lights its cells and the reverse.
- Missing data has one mark: a stretch a source didn't report, or a range a capped read didn't reach (Home's and Sessions' sessions charts before the oldest session drawn), takes the coverage band's faint shade (`coverage-shade`), never a hatch: the waiting hatch (`hatch-waiting`) means waiting on the user, and the `fg-3` hatch (`hatch-indefinite`) a span with no end, such as a mute until it is lifted; the caveat itself sits in the title row's warning icon.
- Gaps: a line bridges an empty bucket with a straight segment (no invented point; the tooltip names the bucket as empty), so a sparse series never breaks into dots and fragments; a stretch a source didn't report is shaded by the coverage bands, the one deliberate mark for missing data. A series' only value draws as a point. The one exception is a line whose empty bucket means it doesn't apply there, such as a quota window's dashed even pace between two periods: it breaks at the gap.
- Buckets: a time chart reads the finest calendar bucket that keeps its range within 48 buckets for bars or about 180 points for a line (`chartBucket(range, now, mark)`). On phones the Usage figures and Home’s money chart aim for 60 points, so a week reads in four-hour intervals there and hourly on larger screens. Each bucket’s point sits at its centre. Bars stop at 48 buckets: past that, an hourly series draws as a line with a faint fill.
- Plots and y-axis labels start on the section's 20px text line: the labels are left-aligned at the chart's edge, the plot after a 30px label gutter with room for wider readings, so stacked time charts on a page share the plot's x and the synced cursor lands on one moment in each. A time axis keeps its first and last labels inside the plot. On a phone a chart keeps its time axis and y labels, on the 20px content edge. Side-by-side charts share their top, bottom and baseline.
- Usage, Tools and Latency use one tile for headline metrics (`MetricTile`, `metric-tile.tsx`): a 24px label row with the info icon right after the label (then a caveat's warning icon), never pinned to an edge, then its value with the change on one line, then its sparkline under the value, 24px tall, flush to the tile's bottom and sides at every width; a bar trend draws as the flush bar spark. A clickable sparkline shows its fill only on hover, focus or while open, inside the plot, with its focus ring inset so neither covers a neighbouring tile. On Usage, Tools and Latency the tiles are tabs that drive the big chart below ("large graph"). A trend of fewer than two points draws no sparkline. The controls that set what the tiles show sit in the header bar (a page-wide measure or filter) or the big chart's own title row (a split), never in a strip above the tiles, except Latency's below 1,024px ("Top bar").
- Sibling tiles (headline figures, figure tabs) share one row (`MetricTileRow`): equal columns at least as wide as the widest reading, with a 14rem minimum when the whole row fits and 16rem when it wraps (on a phone, two a row where their readings fit, at least 150px each), wrapping to fewer tiles a row (evened out, 3 + 3 rather than 4 + 2) when they don't fit, never shrinking or cutting text; they share their labels' tops and their numbers' baseline, and only a long note ends in an ellipsis.
- Home opens on cost by model. The top bar switches between Cost and Tokens. The leading figure, trend and breakdowns follow that choice. While the cost basis is Total, Spent has a tile of its own beside it, so the two are read together. Total tokens include cache reads and appear alongside new tokens. The chart title row holds the grouping menu and Inspect peak. New tokens exclude cache reads. Sparklines below the totals open larger previews with a link to Usage. Running sessions stay in the supporting text, alongside the cost basis picker on phones.
- Each series has its own line with a translucent fill down to zero. Inspect peak finds the highest visible point. The interval readout includes the total until the reader isolates a series. The rows under the trend double as its key. Each shows its share and amount over the selected range. A session can appear under more than one model. Keep the first four models and fold the rest into Other until expanded. Selecting a row rescales its series without changing the shares. Press feedback changes contrast without resizing the control. Hover, tap, arrow keys and Inspect peak show one interval while the rows keep their order.
- Keep the breakdowns by token type, speed, agent and starter together above quota. Align each legend’s amounts and percentages close to the labels. Show estimated cache savings at API prices beside the cache read share only when the cache lines are priced. Quota groups windows by account. Expanding a window separates the last quota reading for previous periods from model costs in the current window. Recent and costliest sessions share a row height and count. Costliest sessions show the root and its children together.
- Session activity follows the breakdowns and stays visible above the session lists. A link beside the headline session count jumps to the chart. Running sessions sit beside quota where space allows, and diagnostics follow the lists. Over the range, a stacked step chart of how many sessions ran at once, one band for each of the top four repositories and a fifth for the rest (named when only one remains), its peak labelled, the repositories keyed in the gutter with counts that follow the cursor; clicking zooms to the day around the moment. At a day or less, lanes per repository with one bar per session in one neutral tone, failures solid red, running in the accent, each bar opening its trace.
- Smooth trends keep each reading at its bucket and round the line between adjacent points. Stacked fills share the same curve at each boundary. Keep steps, reset boundaries and sparse sparklines straight.
- Chart style: Settings → Appearance picks one of three presets: Default (smooth lines, horizontal gridlines, a key), Labelled (straight lines, horizontal gridlines, labels for a legend) and Detailed (straight lines with points, gridlines both ways, a list legend).
- Latency: each model's p50 as a dot and p95 as a tick on one shared log scale. No heatmaps anywhere.
- Usage opens cost and tokens by model. Up to five models and an Other band sit under the total. The Sessions chart opens by harness. Calls and cache hit each start with a single trend. An explicit grouping, including No split, takes precedence for every figure that supports it. The Models section pairs small charts of the top three models with a sortable table of calls, new tokens, cache hit, price per million new tokens on a log scale and cost on the selected basis. Below it are harness share, token flow, a cost treemap by repository and session, and hourly and daily activity as bars or, past 48 buckets, as lines.
- Tools: one failure bar per tool on a shared scale, split by outcome (failed, refused, cancelled).
- Tools' call map: a zoomable sunburst of every call, kind on the inner ring, then tool, then each shell tool's lead program (`tools.calls` by `lead_program`, so every shell call counts once and the programs sum to their tool), then outcome; its legend is the shared table (every tool under its kind by calls, at most 12 rows on the page, each kind naming its largest tool before any names a second and the rest of a kind behind a "+N more" row that opens the map and every row in a dialog, so the panel never grows; one column template at every depth, the share as a bar to the content edge) and an outcome key under the map at rest, wrapping where the map is narrow. Kinds take their own categorical hues (`--kind-1..4`, far from the state colours and cobalt), tools and programs steps of them toward the text colour, every arc 3:1 on the card; hovering a row lights its arc and the reverse. On wide screens it pairs with "Programs inside shell calls".

## Motion

Intensity 2 of 10. Hover changes colour at once, with no transition; a hover card fades in after its delay and closes at once; a running span breathes in opacity; the live dot pings unless reduced motion is set. Nothing animates on load.
