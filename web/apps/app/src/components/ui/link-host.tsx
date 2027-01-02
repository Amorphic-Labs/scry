/**
 * The host a link out of the app leads to, in brackets after its label, which the session wrote and
 * which may name another. The style sheet draws it, so a copy of the text around it, and a search
 * in it, hold the session's words alone.
 */
export function LinkHost({ host }: { host: string }) {
  return (
    <span
      data-host={` (${host})`}
      className="whitespace-pre opacity-75 after:content-[attr(data-host)]"
    />
  );
}
