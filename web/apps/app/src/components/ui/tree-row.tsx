import { cn } from "cn";
import type { CSSProperties, ReactNode } from "react";
import ChevronRightIcon from "lucide-react/icons/chevron-right";

/** One depth of a tree: a 16px chevron slot and a 4px gap, so each level indents by one slot. */
const TREE_INDENT_PX = 20;
// The chevron slot's centre, where a node's guide line for its children runs.
const GUIDE_CENTRE_PX = 8;

interface TreeRowBaseProps {
  /** The row's depth: 0 for a root, such as a session, 1 for its children, such as its turns. */
  depth: number;
  /** Whether the node's children show; undefined for a leaf or a lane row, which keeps the slot. */
  isExpanded?: boolean | undefined;
  /** The row's 16px icon, such as a session's or a step's kind mark. */
  icon?: ReactNode;
  /** `medium` sets the label in the one weight of emphasis, such as a turn's row. */
  weight?: "normal" | "medium";
  children: ReactNode;
  className?: string;
}

/**
 * A row with no toggle of its own: a leaf or a lane row, or one whose chevron is drawn only, inside
 * a `<summary>`, which toggles by itself and may hold no other control.
 */
interface DrawnTreeRowProps extends TreeRowBaseProps {
  onToggle?: never;
  toggleLabel?: never;
}

/** A row whose chevron is its own named button, which toggles the node. */
interface ToggleTreeRowProps extends TreeRowBaseProps {
  onToggle: () => void;
  /** The toggle's accessible name, such as "Fold Turn 1". */
  toggleLabel: string;
}

type TreeRowProps = DrawnTreeRowProps | ToggleTreeRowProps;

/** The row's indent, which its `pl-(--indent)` reads. */
interface IndentStyle extends CSSProperties {
  "--indent": string;
}

/** A guide's offset, which its `left-(--guide)` reads. */
interface GuideStyle extends CSSProperties {
  "--guide": string;
}

/**
 * One row of every tree in the app (web/DESIGN.md "Alignment"): a 16px chevron slot, a 16px icon
 * slot, then the label, on fixed columns, each depth indented by one slot and its gap. A leaf or a
 * lane row (such as Context window or Git) keeps the chevron slot, so every icon at a depth sits in
 * one column. Each ancestor draws its 1px guide line through the exact centre of its chevron, so
 * child chevrons and icons hang from it alike.
 */
export function TreeRow({
  depth,
  isExpanded,
  onToggle,
  toggleLabel,
  icon,
  weight = "normal",
  children,
  className,
}: TreeRowProps) {
  const indentStyle: IndentStyle = { "--indent": `${String(depth * TREE_INDENT_PX)}px` };
  return (
    <div
      data-tree-row
      data-depth={depth}
      className={cn(
        "relative flex h-full min-w-0 items-center gap-1 pl-(--indent)",
        weight === "medium" && "font-medium",
        className,
      )}
      style={indentStyle}
    >
      {Array.from({ length: depth }, (_, level) => {
        // On the whole pixel right of the chevron's centre, so it stays one crisp pixel at 1x.
        const guideStyle: GuideStyle = {
          "--guide": `${String(level * TREE_INDENT_PX + GUIDE_CENTRE_PX)}px`,
        };
        return (
          <span
            // A guide is a fixed line per level, never reordered.
            key={level}
            aria-hidden="true"
            data-tree-guide={level}
            className="pointer-events-none absolute inset-y-0 left-(--guide) w-px bg-grid"
            style={guideStyle}
          />
        );
      })}
      <span
        data-tree-chevron
        data-expanded={isExpanded}
        className="flex size-4 shrink-0 items-center justify-center"
      >
        {isExpanded !== undefined && onToggle === undefined && (
          <ChevronRightIcon
            aria-hidden="true"
            className={cn(
              "size-4 text-muted-foreground transition-transform duration-100",
              isExpanded && "rotate-90",
            )}
          />
        )}
        {isExpanded !== undefined && onToggle !== undefined && (
          <button
            type="button"
            aria-expanded={isExpanded}
            aria-label={toggleLabel}
            onClick={(event) => {
              event.stopPropagation();
              onToggle();
            }}
            className="grid size-4 place-items-center rounded-xs text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring"
          >
            <ChevronRightIcon
              aria-hidden="true"
              className={cn("size-4 transition-transform duration-100", isExpanded && "rotate-90")}
            />
          </button>
        )}
      </span>
      <span data-tree-icon className="flex size-4 shrink-0 items-center justify-center">
        {icon}
      </span>
      <span className="min-w-0 flex-1 truncate">{children}</span>
    </div>
  );
}
