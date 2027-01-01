/** A single comma-separated Pages line names whole pages. Session covers every tab. */
export function namesPage(body: string, page: string): boolean {
  const names = /^Pages:[ \t]*(.*)$/imu.exec(body)?.[1];
  return (
    names?.split(",").some((name) => name.trim().toLowerCase() === page.toLowerCase()) ?? false
  );
}
