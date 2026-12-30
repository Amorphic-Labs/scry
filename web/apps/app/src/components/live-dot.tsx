/**
 * The 7px accent dot of something running, its ring pinging unless motion is reduced. It sits
 * centred in the same 14px box as a status icon, so a running row's label lines up with the rest.
 */
export function LiveDot() {
  return (
    <span aria-hidden="true" className="grid size-3.5 shrink-0 place-items-center">
      <span className="relative size-1.75 rounded-full bg-primary after:absolute after:-inset-0.75 after:hidden after:rounded-full after:border after:border-primary motion-safe:after:block motion-safe:after:animate-live-ping" />
    </span>
  );
}
