import { Link } from "@tanstack/react-router";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { useState } from "react";
import BellPlusIcon from "lucide-react/icons/bell-plus";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import DownloadIcon from "lucide-react/icons/download";
import EllipsisVerticalIcon from "lucide-react/icons/ellipsis-vertical";
import EraserIcon from "lucide-react/icons/eraser";
import KeyboardIcon from "lucide-react/icons/keyboard";
import LinkIcon from "lucide-react/icons/link";
import PlayIcon from "lucide-react/icons/play";
import SquareIcon from "lucide-react/icons/square";
import { Button } from "#/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "#/components/ui/dialog";
import { Kbd } from "#/components/ui/kbd";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import type { QueryResultOutput } from "@scry/api/model";

interface QueryToolbarProps {
  isRunning: boolean;
  canRun: boolean;
  canMonitor: boolean;
  canCopy: boolean;
  hasRequest: boolean;
  sql: string;
  rangeSeconds: number | undefined;
  answer: QueryResultOutput | null;
  onRun: () => void;
  onCancel: () => void;
  onClear: () => void;
  onCopyLink: (range: "current" | "absolute") => void;
  onExport: (format: "csv" | "json") => void;
}

/**
 * The editor's actions, in the header bar with Run last beside the time button that sets its range;
 * they use the exact current query or returned bounded answer.
 */
export function QueryToolbar(props: QueryToolbarProps) {
  const [isShortcutsOpen, setIsShortcutsOpen] = useState(false);
  const action = props.isRunning ? "Cancel request" : "Run";
  const ActionIcon = props.isRunning ? SquareIcon : PlayIcon;
  const monitorLink = (kind: "threshold" | "match") => (
    <Link
      from="/query/"
      to="/monitors/new"
      search={{ kind, sql: props.sql, queryRangeSeconds: props.rangeSeconds }}
    />
  );
  const copyItems = (
    <>
      <DropdownMenuItem disabled={!props.canCopy} onClick={() => props.onCopyLink("current")}>
        Copy link, relative time
      </DropdownMenuItem>
      <DropdownMenuItem disabled={!props.hasRequest} onClick={() => props.onCopyLink("absolute")}>
        Copy absolute time
      </DropdownMenuItem>
    </>
  );
  const exportItems = (
    <>
      <DropdownMenuItem disabled={props.answer === null} onClick={() => props.onExport("csv")}>
        Download CSV
      </DropdownMenuItem>
      <DropdownMenuItem disabled={props.answer === null} onClick={() => props.onExport("json")}>
        Download JSON
      </DropdownMenuItem>
    </>
  );
  const monitorItems = (
    <>
      <DropdownMenuItem
        disabled={!props.canMonitor}
        nativeButton={false}
        render={monitorLink("threshold")}
      >
        Threshold monitor
      </DropdownMenuItem>
      <DropdownMenuItem
        disabled={!props.canMonitor}
        nativeButton={false}
        render={monitorLink("match")}
      >
        Match monitor
      </DropdownMenuItem>
    </>
  );
  return (
    <>
      <div role="toolbar" aria-label="Query" className="flex shrink-0 items-center gap-2">
        <div className="flex items-center gap-2 max-[1200px]:hidden">
          <DropdownMenu>
            <DropdownMenuTrigger
              render={<Button disabled={!props.canCopy} aria-label="Copy link" />}
            >
              <LinkIcon aria-hidden="true" data-icon="inline-start" />
              Copy link
              <ChevronDownIcon aria-hidden="true" data-icon="inline-end" />
            </DropdownMenuTrigger>
            <DropdownMenuContent>{copyItems}</DropdownMenuContent>
          </DropdownMenu>
          <DropdownMenu>
            <DropdownMenuTrigger
              render={<Button disabled={props.answer === null} aria-label="Export" />}
            >
              <DownloadIcon aria-hidden="true" data-icon="inline-start" />
              Export
              <ChevronDownIcon aria-hidden="true" data-icon="inline-end" />
            </DropdownMenuTrigger>
            <DropdownMenuContent>{exportItems}</DropdownMenuContent>
          </DropdownMenu>
          <span className="mx-1 h-5 w-px bg-line" />
          <Tooltip disabled={props.canMonitor}>
            {/* Disabled buttons take no pointer, so the pair's box is the tip's trigger. */}
            <TooltipTrigger render={<div className="split-buttons" />}>
              <Button
                nativeButton={false}
                disabled={!props.canMonitor}
                render={monitorLink("threshold")}
              >
                <BellPlusIcon aria-hidden="true" data-icon="inline-start" />
                Create monitor
              </Button>
              <DropdownMenu>
                <DropdownMenuTrigger
                  render={
                    <Button
                      size="icon"
                      className="w-6.5"
                      disabled={!props.canMonitor}
                      aria-label="Choose the monitor’s kind"
                    />
                  }
                >
                  <ChevronDownIcon aria-hidden="true" />
                </DropdownMenuTrigger>
                <DropdownMenuContent>{monitorItems}</DropdownMenuContent>
              </DropdownMenu>
            </TooltipTrigger>
            <TooltipContent>
              Create monitor currently accepts queries without bindings.
            </TooltipContent>
          </Tooltip>
        </div>
        <DropdownMenu>
          <DropdownMenuTrigger
            render={<Button variant="ghost" size="icon" aria-label="More query actions" />}
          >
            <EllipsisVerticalIcon aria-hidden="true" />
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            <div className="min-[1200px]:hidden">
              {copyItems}
              <DropdownMenuSeparator />
              {exportItems}
              <DropdownMenuSeparator />
              {monitorItems}
              <DropdownMenuSeparator />
            </div>
            <DropdownMenuItem disabled={props.sql === ""} onClick={props.onClear}>
              <EraserIcon aria-hidden="true" />
              Clear the editor
            </DropdownMenuItem>
            <DropdownMenuItem onClick={() => setIsShortcutsOpen(true)}>
              <KeyboardIcon aria-hidden="true" />
              Keyboard shortcuts
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
        <Tooltip>
          <TooltipTrigger
            render={
              <Button
                size="icon-phone"
                className="sm:min-w-20"
                aria-label={action}
                variant={props.isRunning ? "default" : "primary"}
                onClick={props.isRunning ? props.onCancel : props.onRun}
                disabled={!props.isRunning && !props.canRun}
              />
            }
          >
            <ActionIcon aria-hidden="true" data-icon="inline-start" />
            <span className="max-sm:sr-only">{props.isRunning ? "Cancel" : "Run"}</span>
          </TooltipTrigger>
          <TooltipContent>
            {props.isRunning ? action : "Run query (⌘↵ or Ctrl+Enter)"}
          </TooltipContent>
        </Tooltip>
      </div>
      <Dialog open={isShortcutsOpen} onOpenChange={setIsShortcutsOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Query keyboard shortcuts</DialogTitle>
            <DialogDescription>
              The SQL editor keeps its standard editing and undo shortcuts.
            </DialogDescription>
          </DialogHeader>
          <p className="flex items-center justify-between gap-4 text-sm">
            Run query
            <span>
              <Kbd>⌘</Kbd> <Kbd>↵</Kbd> or <Kbd>Ctrl</Kbd> <Kbd>Enter</Kbd>
            </span>
          </p>
        </DialogContent>
      </Dialog>
    </>
  );
}
