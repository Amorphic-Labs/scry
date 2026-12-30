import { formatForDisplay, isHotkeySequence } from "@tanstack/react-hotkeys";
import type { Hotkey } from "@tanstack/react-hotkeys";
import { Kbd, KbdGroup } from "#/components/ui/kbd";

interface HotkeyKeysProps {
  hotkey: Hotkey;
}

/** A hotkey as one key cap per key, in this platform's symbols (`⌘ K` on a Mac, `Ctrl K` elsewhere). */
export function HotkeyKeys({ hotkey }: HotkeyKeysProps) {
  const keys = isHotkeySequence(hotkey)
    ? formatForDisplay(hotkey, { parts: true }).flat()
    : formatForDisplay(hotkey, { parts: true });
  return (
    <KbdGroup>
      {keys.map((key, position) => (
        // oxlint-disable-next-line react/no-array-index-key -- keys never reorder and can repeat (`G G`)
        <Kbd key={position}>{key}</Kbd>
      ))}
    </KbdGroup>
  );
}
