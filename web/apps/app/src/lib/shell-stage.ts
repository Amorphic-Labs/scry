import type { ShellStageOutput } from "@scry/api/model";

/** One shell stage as its program and subcommand: `git status`, or `head` without one. */
export function shellStageText(stage: ShellStageOutput): string {
  return stage.subcommand === null ? stage.program : `${stage.program} ${stage.subcommand}`;
}
