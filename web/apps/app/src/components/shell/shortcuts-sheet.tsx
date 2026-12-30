import { HotkeyKeys } from "./hotkey-keys";
import { Kbd } from "#/components/ui/kbd";
import { Sheet, SheetContent, SheetHeader, SheetTitle } from "#/components/ui/sheet";
import { ROW_KEYS } from "#/components/ui/table";
import { useAppearance } from "#/lib/appearance";
import type { Shortcut } from "#/lib/shortcuts";

// Keys every table handles itself, listed here since no shell hotkey runs them; Enter opens a row
// through the row's own link or button.
const TABLE_KEYS = [...ROW_KEYS, { name: "Open the row", key: "Enter" }] as const;

interface ShortcutsSheetProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  shortcuts: readonly Shortcut[];
}

/** The `?` sheet: every shortcut the shell registers, with its keys, then the keys in a table. */
export function ShortcutsSheet({ open, onOpenChange, shortcuts }: ShortcutsSheetProps) {
  const { hasSingleKeyShortcuts } = useAppearance();
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent>
        <SheetHeader>
          <SheetTitle>Keyboard shortcuts</SheetTitle>
        </SheetHeader>
        {!hasSingleKeyShortcuts && (
          <p className="px-4 text-xs text-muted-foreground">
            Single-key shortcuts are off in Settings → Appearance: only the ones with Ctrl or ⌘
            work, and a table's keys only from inside the table.
          </p>
        )}
        {/* Each group under a heading of its own, so the table keys read as their own set. */}
        <h3 className="flex h-8 items-end px-4 pb-1 text-xs text-muted-foreground">Everywhere</h3>
        <dl className="flex flex-col px-4">
          {shortcuts.map((shortcut) => (
            <div key={shortcut.name} className="flex h-8 items-center justify-between text-sm">
              <dt>{shortcut.name}</dt>
              <dd>
                <HotkeyKeys hotkey={shortcut.hotkey} />
              </dd>
            </div>
          ))}
        </dl>
        <h3 className="flex h-12 items-end px-4 pb-1 text-xs text-muted-foreground">In a table</h3>
        <dl className="flex flex-col px-4">
          {TABLE_KEYS.map((shortcut) => (
            <div key={shortcut.name} className="flex h-8 items-center justify-between text-sm">
              <dt>{shortcut.name}</dt>
              <dd>
                <Kbd>{shortcut.key}</Kbd>
              </dd>
            </div>
          ))}
        </dl>
      </SheetContent>
    </Sheet>
  );
}
