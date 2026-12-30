/** The name of a session whose harness reported no network remote; nothing is inferred from folders. */
export const NO_PROJECT_LABEL = "No repository reported";

/** A canonical repository identity's name, without its host or owner path. */
export function projectName(project: string): string {
  return project.slice(project.lastIndexOf("/") + 1);
}
