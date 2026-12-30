import type { MetricUnitOutput } from "@scry/api/model";
import { moneyText } from "#/lib/billing";
import { formatInUnit, kitValue } from "#/lib/metric-units";

/**
 * A monitor's value or threshold as text in its metric's unit; money as the shared money figure's
 * text (web/DESIGN.md "Colour"), since a monitor reads money spent: `$120.00`, `<$0.01`.
 */
export function valueText(value: number | null, unit: MetricUnitOutput | null): string {
  if (value !== null && unit === "nano_usd") return moneyText("spent", kitValue(value, unit));
  return formatInUnit(value, unit);
}
