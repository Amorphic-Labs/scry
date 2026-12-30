import CircleDashedIcon from "lucide-react/icons/circle-dashed";
import { Status } from "#/components/ui/status";
import { checkLabel } from "./source-checks";
import type { StreamCheck } from "./source-checks";

interface CheckCellProps {
  check: StreamCheck;
}

/** A stream's check: a loss in red, a quiet stream in amber, listening muted with a dashed icon, working quiet. */
export function CheckCell({ check }: CheckCellProps) {
  switch (check.status) {
    case "losing":
      return <Status level="critical" label={checkLabel(check)} />;
    case "quiet":
      return <Status level="warning" label={checkLabel(check)} />;
    case "listening":
      // Its own dashed icon in the same box, so its label lines up with the others'.
      return <Status level="healthy" icon={CircleDashedIcon} label={checkLabel(check)} />;
    case "working":
      return <Status level="healthy" label={checkLabel(check)} />;
    default: {
      const unknown: never = check;
      throw new Error(`cannot render stream check ${JSON.stringify(unknown)}`);
    }
  }
}
