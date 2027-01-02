/** Where a link out of the app leads. */
interface OutsideLink {
  readonly href: string;
  /** The host the browser goes to, with its port when the address names one. */
  readonly host: string;
}

/**
 * `address`, which a session's records hold, as a link the app may open; null for any other. One
 * opens over https, or over http to this computer, where a session's own server runs. Its host is
 * the one the browser goes to, so `https://github.com@other.example` reads as `other.example`, and
 * the user and password before it are left out.
 */
export function outsideLink(address: string): OutsideLink | null {
  if (!URL.canParse(address)) return null;
  const url = new URL(address);
  const isOpenable =
    url.protocol === "https:" || (url.protocol === "http:" && isThisComputer(url.hostname));
  if (!isOpenable) return null;
  url.username = "";
  url.password = "";
  return { href: url.href, host: url.host };
}

function isThisComputer(hostname: string): boolean {
  return (
    hostname === "localhost" ||
    hostname.endsWith(".localhost") ||
    hostname === "[::1]" ||
    // The URL parser writes every spelling of an IPv4 address as four decimal numbers.
    /^127\.\d+\.\d+\.\d+$/.test(hostname)
  );
}
