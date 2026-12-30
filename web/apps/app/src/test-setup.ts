// happy-dom has no `rows` on <thead>, <tbody> or <tfoot>, which browsers have (HTML "tables"), and
// the shared table reads it.
if (
  typeof HTMLTableSectionElement !== "undefined" &&
  !("rows" in HTMLTableSectionElement.prototype)
) {
  Object.defineProperty(HTMLTableSectionElement.prototype, "rows", {
    get(this: HTMLTableSectionElement) {
      return this.querySelectorAll(":scope > tr");
    },
  });
}
