import type { LucideIcon } from "lucide-react";
import type { ComponentType } from "react";
import type { FileRouteTypes } from "#/routeTree.gen";

/**
 * What a feature adds to the shell; `src/shell.ts` lists them. The `routes` slot isn't a value
 * here: a feature's pages are ordinary file routes under `src/routes/<id>/`, so links into them are
 * type-checked like the shell's own.
 */
export interface Feature {
  /**
   * Its name, and the folder of its pages under `src/routes/` when it has any: `<id>/`, or
   * `settings/<id>/` for pages under Settings.
   */
  readonly id: string;
  readonly nav?: readonly NavItem[];
  readonly entityTabs?: readonly EntityTab[];
  readonly settingsSections?: readonly SettingsSection[];
  readonly settingsPages?: readonly SettingsPage[];
  readonly paletteActions?: readonly PaletteAction[];
}

interface NavItem {
  readonly label: string;
  readonly to: FileRouteTypes["to"];
  /**
   * The item's count after its label, such as the Monitors tab's firing alerts; omitted for
   * an item with nothing to count. It reads its own data, so the top bar renders it only in the
   * browser, and it renders nothing while it has no count to show.
   */
  readonly count?: ComponentType;
}

/** A tab on an entity's page, which passes the tab the id it shows. */
interface EntityTab {
  readonly entity: "session";
  readonly label: string;
  readonly component: ComponentType<{ id: string }>;
}

interface SettingsSection {
  readonly title: string;
  /** The section's icon in the settings list. */
  readonly icon: LucideIcon;
  readonly component: ComponentType;
}

/**
 * A page of its own under Settings, such as System health: Settings' section list and the top
 * bar's menu link to it.
 */
interface SettingsPage {
  readonly label: string;
  readonly icon: LucideIcon;
  readonly to: FileRouteTypes["to"];
  /**
   * A dot while the page has something to look at, with a screen-reader label, which the top bar
   * also shows on its menu button; it reads its own data, so it renders only in the browser, and
   * renders nothing while all is well.
   */
  readonly alert?: ComponentType;
}

interface PaletteAction {
  readonly label: string;
  readonly run: () => void;
}
