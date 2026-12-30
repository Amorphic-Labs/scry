// @vitest-environment node
import { expect, test, vi } from "vite-plus/test";
import { crosshairGroup } from "./crosshair-group";
import type { GroupedChart } from "./crosshair-group";

/** A chart that remembers whether its tooltip box shows. */
function fakeChart(): GroupedChart & { showsContent: () => boolean } {
  let showsContent = true;
  return {
    setOption: (option) => {
      showsContent = option.tooltip.showContent;
    },
    showsContent: () => showsContent,
  };
}

test("only the hovered chart shows its tooltip box", () => {
  const group = crosshairGroup();
  const [hero, models] = [fakeChart(), fakeChart()];
  group.add(hero);
  group.add(models);

  group.hover(models);
  expect([hero.showsContent(), models.showsContent()]).toEqual([false, true]);

  group.hover(hero);
  expect([hero.showsContent(), models.showsContent()]).toEqual([true, false]);
});

test("crossing charts leaves a third canvas alone until it needs a tooltip", () => {
  const group = crosshairGroup();
  const [hero, models, quota] = [fakeChart(), fakeChart(), fakeChart()];
  group.add(hero);
  group.add(models);
  group.add(quota);
  group.hover(hero);
  const update = vi.spyOn(quota, "setOption");
  group.hover(models);
  group.hoverNone();
  group.hoverNone();
  expect(update).not.toHaveBeenCalled();
  group.hover(quota);
  expect(update).toHaveBeenCalledTimes(1);
  expect([hero.showsContent(), models.showsContent(), quota.showsContent()]).toEqual([
    false,
    false,
    true,
  ]);
});

test("a chart that takes new options, or joins late, keeps its box hidden while another is hovered", () => {
  const group = crosshairGroup();
  const [hero, models] = [fakeChart(), fakeChart()];
  group.add(hero);
  group.add(models);
  group.hover(models);

  // New options reset the engine's tooltip to its default, which shows the box.
  hero.setOption({ tooltip: { showContent: true } });
  group.restore(hero);
  group.restore(models);
  expect([hero.showsContent(), models.showsContent()]).toEqual([false, true]);

  const late = fakeChart();
  group.add(late);
  expect(late.showsContent()).toBe(false);
});
