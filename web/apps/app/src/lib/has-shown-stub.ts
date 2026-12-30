import { vi } from "vite-plus/test";

/**
 * Stubs the global `IntersectionObserver`, which happy-dom never makes report, with one that
 * reports each element `useHasShown` watches on screen: at once when `hasShown`, otherwise once
 * the test calls the returned `show`, inside `act` since it updates the components that watch.
 * For tests only; `vi.unstubAllGlobals` restores happy-dom's.
 */
export function stubHasShown({ hasShown }: { hasShown: boolean }): { show: () => void } {
  let isReportingAtOnce = hasShown;
  // The observers still watching elements that haven't shown, which `show` reports.
  const waiting = new Set<OnScreenObserver>();

  // A class, since the hook constructs its observer with `new`.
  class OnScreenObserver {
    readonly targets: Element[] = [];
    readonly #report: IntersectionObserverCallback;
    constructor(report: IntersectionObserverCallback) {
      this.#report = report;
    }
    observe(target: Element): void {
      this.targets.push(target);
      if (isReportingAtOnce) {
        this.reportShown();
      } else {
        waiting.add(this);
      }
    }
    disconnect(): void {
      waiting.delete(this);
    }
    reportShown(): void {
      const entries = this.targets.map(
        (target): Pick<IntersectionObserverEntry, "isIntersecting" | "target"> => ({
          isIntersecting: true,
          target,
        }),
      );
      // oxlint-disable-next-line typescript/no-unsafe-type-assertion -- the hook reads only isIntersecting, and ignores the observer
      this.#report(entries as IntersectionObserverEntry[], this as unknown as IntersectionObserver);
    }
  }

  vi.stubGlobal("IntersectionObserver", OnScreenObserver);
  return {
    show: () => {
      isReportingAtOnce = true;
      for (const observer of waiting) observer.reportShown();
      waiting.clear();
    },
  };
}
