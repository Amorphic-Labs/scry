/**
 * A working folder's last segment, which names its project: `/work/scry` reads `scry`. A folder
 * with no named segment, such as the filesystem root, reads as itself.
 */
export function folderName(cwd: string): string {
  const name = cwd.replace(/\/+$/u, "").split("/").at(-1);
  return name === undefined || name === "" ? cwd : name;
}
