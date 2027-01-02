import { GFM, parser } from "@lezer/markdown";
import { cn } from "cn";
import { Fragment } from "react";
import type { ReactNode } from "react";
import { SecretCode } from "#/components/tool-content/secret-code";
import { SecretText, textParts } from "#/components/tool-content/secret-text";
import type { RevealSource } from "#/components/tool-content/secret-text";
import { Checkbox } from "#/components/ui/checkbox";
import { LinkHost } from "#/components/ui/link-host";
import { outsideLink } from "#/lib/outside-link";

// Unclosed links and emphasis take the parser time quadratic in their paragraph, so a paragraph of
// more characters than this, longer than any written to be read, keeps its text as written.
const INLINE_LENGTH_MAX = 5000;

// Elements drawn inside one another past this, about eight lists, show as written: each level
// indents the text, which a deeper one would push out of the reading width. The parser stops there
// too, as it reads a line again for every level the line opens.
const DEPTH_MAX = 16;

// Drawing takes time in proportion to the pieces of syntax, a code block as much as this many
// others. A reply at the limit, nearly 400 KB of ordinary Markdown, holds the page for half a second
// to a second; one past it shows as written.
const CODE_BLOCK_COST = 40;
const COST_MAX = 100_000;

const markdownParser = parser.configure([
  GFM,
  {
    // The parser reads a definition that never ends again from its start at every line, and a run of
    // spaces from each space in it. Without these two a definition is a paragraph like any other,
    // and a line still breaks, as every line of a paragraph does.
    remove: ["LinkReference", "HardBreak"],
    parseBlock: [
      {
        name: "DeepText",
        before: "Blockquote",
        parse: (context, line) => {
          // The document counts as a level here.
          if (context.depth <= DEPTH_MAX) return false;
          const start = context.lineStart;
          context.addElement(context.elt("Paragraph", start + line.pos, start + line.text.length));
          context.nextLine();
          return true;
        },
      },
    ],
    parseInline: [
      {
        name: "LongText",
        before: "Escape",
        parse: ({ offset, end }) => (end - offset > INLINE_LENGTH_MAX ? end : -1),
      },
    ],
  },
]);

type SyntaxTree = ReturnType<typeof markdownParser.parse>;

/** A piece of the parsed text, as the range it covers. */
type SyntaxNode = SyntaxTree["topNode"];

/** What every element of a reply is drawn from, and where it sits. */
interface Drawing {
  /** The reply as stored, which the syntax tree's ranges index. */
  readonly text: string;
  readonly source: RevealSource;
  readonly isWrappedAtFirst: boolean;
  /** How many elements this one sits inside. */
  readonly depth: number;
  /** Inside a link's label, where no other link may be. */
  readonly isInLink: boolean;
  /** Inside a table, where `\|` is a bar that ends no cell, even in code. */
  readonly isInTable: boolean;
}

interface MarkdownTextProps {
  /** A model's reply, which may hold secret placeholders. */
  text: string;
  /** The reply's content row, whose secrets a reveal reads. */
  source: RevealSource;
  /** Opens code with its lines wrapped, for a narrow column such as a side panel. */
  isWrappedAtFirst: boolean;
}

/**
 * A model's reply, formatted from its Markdown (CommonMark with GitHub's tables, task lists,
 * strikethrough and bare links) as the app's own elements. The reply is untrusted: raw HTML shows
 * as text, an image as its alt text and address, never loaded, and only web and mail addresses
 * open, in a new tab. Syntax that isn't drawn, such as a reference link, shows as written, and so
 * does what a reader would otherwise miss: a link's title, and the line that opens a code block.
 */
export function MarkdownText({ text, source, isWrappedAtFirst }: MarkdownTextProps) {
  // A placeholder's brackets would read as a link, so the parser sees a word of the same length in
  // its place. The letter is outside ASCII, so no address or entity takes the word in.
  const parsed = textParts(text)
    .map((part) => (part.kind === "text" ? part.text : "é".repeat(part.text.length)))
    .join("");
  const tree = markdownParser.parse(parsed);
  if (drawingCost(tree) > COST_MAX) {
    return (
      <p className="max-w-reading-measure text-sm/5 wrap-break-word whitespace-pre-wrap">
        <SecretText text={text} source={source} />
      </p>
    );
  }
  return (
    <div className="max-w-reading-measure min-w-0 space-y-2 text-sm/5 wrap-break-word">
      {blocks(tree.topNode, {
        text,
        source,
        isWrappedAtFirst,
        depth: 0,
        isInLink: false,
        isInTable: false,
      })}
    </div>
  );
}

function drawingCost(tree: SyntaxTree): number {
  let cost = 0;
  tree.iterate({
    enter: ({ name }) => {
      cost += name === "FencedCode" || name === "CodeBlock" ? CODE_BLOCK_COST : 1;
    },
  });
  return cost;
}

function childrenOf(node: SyntaxNode): SyntaxNode[] {
  const children: SyntaxNode[] = [];
  for (let child = node.firstChild; child !== null; child = child.nextSibling) children.push(child);
  return children;
}

/** The blocks `node` holds, without the space between them. */
function blocks(node: SyntaxNode, drawing: Drawing): ReactNode[] {
  return childrenOf(node).map((child) => (
    <Fragment key={child.from}>{element(child, drawing)}</Fragment>
  ));
}

/** The text of `node` from `start` to `end`, each piece of syntax in it as its element. */
function inline(node: SyntaxNode, start: number, end: number, drawing: Drawing): ReactNode[] {
  const runs: ReactNode[] = [];
  let at = start;
  for (const child of childrenOf(node)) {
    if (child.from < start || child.to > end) continue;
    if (child.from > at) {
      runs.push(<Fragment key={at}>{written(at, child.from, drawing)}</Fragment>);
    }
    runs.push(<Fragment key={child.from}>{element(child, drawing)}</Fragment>);
    at = child.to;
  }
  if (at < end) runs.push(<Fragment key={at}>{written(at, end, drawing)}</Fragment>);
  return runs;
}

/** The reply's characters from `start` to `end`, as stored but for its secrets' reveals. */
function written(start: number, end: number, { text, source, isInTable }: Drawing): ReactNode {
  const run = text.slice(start, end);
  return <SecretText text={isInTable ? run.replaceAll("\\|", "|") : run} source={source} />;
}

/** `node` as an element; a mark, such as a heading's `#`, as nothing. */
function element(node: SyntaxNode, outer: Drawing): ReactNode {
  if (outer.depth === DEPTH_MAX) {
    return <span className="whitespace-pre-wrap">{written(node.from, node.to, outer)}</span>;
  }
  const drawing = { ...outer, depth: outer.depth + 1 };
  const content = () => inline(node, node.from, node.to, drawing);
  switch (node.name) {
    // A reply's line breaks stay, as they did before it was formatted.
    case "Paragraph":
    case "Task":
      return <p className="whitespace-pre-line">{content()}</p>;
    // Under the turn's `h3`.
    case "ATXHeading1":
    case "SetextHeading1":
      return <h4 className="pt-1 text-prompt font-semibold">{content()}</h4>;
    case "ATXHeading2":
    case "SetextHeading2":
      return <h5 className="pt-1 text-prompt font-semibold">{content()}</h5>;
    case "ATXHeading3":
    case "ATXHeading4":
    case "ATXHeading5":
    case "ATXHeading6":
      return <h6 className="pt-1 font-semibold">{content()}</h6>;
    case "Blockquote":
      return (
        <blockquote className="space-y-2 border-l-2 border-input pl-3 text-muted-foreground">
          {blocks(node, drawing)}
        </blockquote>
      );
    case "BulletList":
      return (
        <ul className="list-disc space-y-1 pl-5 marker:text-muted-foreground">
          {blocks(node, drawing)}
        </ul>
      );
    case "OrderedList": {
      const first = node.getChild("ListItem")?.getChild("ListMark");
      return (
        <ol
          // The mark is digits and a `.` or `)`.
          start={first == null ? undefined : Number.parseInt(sliceOf(first, drawing), 10)}
          className="list-decimal space-y-1 pl-5 marker:text-muted-foreground"
        >
          {blocks(node, drawing)}
        </ol>
      );
    }
    case "ListItem":
      return (
        // A task's checkbox takes its bullet's place.
        <li className={cn("space-y-1", node.getChild("Task") !== null && "-ml-5 list-none")}>
          {blocks(node, drawing)}
        </li>
      );
    case "TaskMarker": {
      const isDone = sliceOf(node, drawing) !== "[ ]";
      return (
        <Checkbox
          checked={isDone}
          disabled
          aria-label={isDone ? "Done" : "To do"}
          className="mr-1.5 inline-grid align-text-bottom"
        />
      );
    }
    case "FencedCode":
    case "CodeBlock": {
      const info = node.getChild("CodeInfo");
      return (
        <div>
          {/* The code's language, or whatever else the reply wrote there, such as its file. */}
          {info !== null && (
            <p className="mb-1 text-xs text-muted-foreground">
              {written(info.from, info.to, drawing)}
            </p>
          )}
          <SecretCode
            // A line of code inside a quote or a list is a node of its own, without the line's indent.
            code={node
              .getChildren("CodeText")
              .map((line) => sliceOf(line, drawing))
              .join("")
              .replace(/\n$/, "")}
            source={drawing.source}
            isWrappedAtFirst={drawing.isWrappedAtFirst}
          />
        </div>
      );
    }
    case "Table":
      return table(node, { ...drawing, isInTable: true });
    case "HorizontalRule":
      return <hr />;
    case "HTMLBlock":
    case "CommentBlock":
    case "ProcessingInstructionBlock":
      return <p className="whitespace-pre-wrap">{content()}</p>;

    case "StrongEmphasis":
      return <strong className="font-semibold">{content()}</strong>;
    case "Emphasis":
      return <em>{content()}</em>;
    case "Strikethrough":
      return <del>{content()}</del>;
    case "InlineCode":
      return inlineCode(node, drawing);
    case "Link":
    case "Image":
      return labelledLink(node, drawing);
    case "Autolink": {
      const address = node.getChild("URL");
      return (address === null ? null : bareLink(address, drawing)) ?? content();
    }
    case "URL":
      return bareLink(node, drawing) ?? written(node.from, node.to, drawing);
    case "Escape":
    case "Entity":
      return decoded(sliceOf(node, drawing));

    case "HeaderMark":
    case "QuoteMark":
    case "ListMark":
    case "EmphasisMark":
    case "StrikethroughMark":
    case "CodeMark":
      return null;
    // A tag, a comment, or a mark of a link that isn't drawn as one.
    default:
      return written(node.from, node.to, drawing);
  }
}

function sliceOf(node: SyntaxNode, { text }: Drawing): string {
  return text.slice(node.from, node.to);
}

/** `text` with its backslash escapes and character references as the characters they stand for. */
function decoded(text: string): string {
  return text.replaceAll(/\\([!-/:-@[-`{-~])|&(?:#\d+|#x[\da-f]+|\w+);/gi, (match, escaped) => {
    if (typeof escaped === "string") return escaped;
    // The browser knows every named character; the match holds nothing that could be a tag.
    const reference = document.createElement("textarea");
    reference.innerHTML = match;
    const { value } = reference;
    // It also takes an old name from the start of a longer word, as `&para` from `&params;`.
    return value.length > 1 && value.endsWith(";") ? match : value;
  });
}

function inlineCode(node: SyntaxNode, drawing: Drawing): ReactNode {
  let start = node.firstChild?.to ?? node.from;
  let end = node.lastChild?.from ?? node.to;
  // One space inside each mark sets a code's own backtick apart from it.
  if (end - start > 2 && drawing.text[start] === " " && drawing.text[end - 1] === " ") {
    start += 1;
    end -= 1;
  }
  return (
    <code className="rounded-sm bg-muted px-1 font-mono text-xs whitespace-pre-wrap">
      {inline(node, start, end, drawing)}
    </code>
  );
}

/**
 * `label` as a link to `address`, and the host it leads to unless `label` names it; null
 * where the page may not open it: inside another link, an address that is neither mail nor an
 * {@link outsideLink}, or one that a masked secret leaves incomplete.
 */
function link(address: string, label: ReactNode, drawing: Drawing): ReactNode {
  if (drawing.isInLink || hasSecret(address)) return null;
  const opened = mailLink(address) ?? outsideLink(address);
  if (opened === null) return null;
  return (
    <>
      <a
        href={opened.href}
        target="_blank"
        rel="noreferrer"
        className="text-primary underline underline-offset-2"
      >
        {label}
      </a>
      {!namesHost(label, opened.host) && <LinkHost host={opened.host} />}
    </>
  );
}

/**
 * Whether `label` is an address that says where it leads, as one written on its own does:
 * `https://github.com@other.example` is one that doesn't.
 */
function namesHost(label: ReactNode, host: string): boolean {
  if (typeof label !== "string") return false;
  const afterScheme = label.toLowerCase().replace(/^(?:https?:\/\/|mailto:)/, "");
  return afterScheme.startsWith(host) && /^(?:[/:?#]|$)/.test(afterScheme.slice(host.length));
}

/** A `mailto:` address as a link, its mailbox for the host; null for any other. */
function mailLink(address: string): ReturnType<typeof outsideLink> {
  if (!URL.canParse(address)) return null;
  const { protocol, href, pathname } = new URL(address);
  return protocol === "mailto:" ? { href, host: pathname } : null;
}

function hasSecret(text: string): boolean {
  return textParts(text).some((part) => part.kind === "secret");
}

/** An address written on its own as a link; null where it opens nothing. */
function bareLink(node: SyntaxNode, drawing: Drawing): ReactNode {
  const address = sliceOf(node, drawing);
  let scheme = "";
  if (/^www\./i.test(address)) scheme = "https://";
  else if (!/^[a-z][\w+.-]*:/i.test(address)) scheme = "mailto:";
  return link(scheme + address, address, drawing);
}

/**
 * `[label](address)` as a link. An image, a link that can't open, one with a title, which could pass
 * for its address, and one that holds a secret, whose reveal can't sit inside a link, show their
 * label and then their address.
 */
function labelledLink(node: SyntaxNode, drawing: Drawing): ReactNode {
  const url = node.getChildren("URL").at(-1);
  const open = url?.prevSibling;
  const close = open?.prevSibling;
  // `[label]` and `[label][name]` hold no address of their own; a label's own address follows no `(`.
  if (url === undefined || open == null || close == null || sliceOf(open, drawing) !== "(") {
    return inline(node, node.from, node.to, drawing);
  }
  const labelStart = node.firstChild?.to ?? node.from;
  const label = inline(node, labelStart, close.from, { ...drawing, isInLink: true });
  const address = decoded(sliceOf(url, drawing).replace(/^<(.*)>$/, "$1"));
  if (
    node.name === "Link" &&
    node.getChild("LinkTitle") === null &&
    drawing.text.slice(labelStart, close.from).trim() !== "" &&
    !hasSecret(sliceOf(node, drawing))
  ) {
    const opened = link(address, label, drawing);
    if (opened !== null) return opened;
  }
  return (
    <>
      {label} ({link(address, address, drawing) ?? written(url.from, url.to, drawing)}
      {/* The title, if any, and the closing `)`. */}
      {written(url.to, node.to, drawing)}
    </>
  );
}

/** A table that scrolls sideways inside itself, its columns aligned as its second line says. */
function table(node: SyntaxNode, drawing: Drawing): ReactNode {
  const header = node.getChild("TableHeader");
  const rule = node.getChild("TableDelimiter");
  const alignments =
    rule === null
      ? []
      : sliceOf(rule, drawing)
          .split("|")
          .map((dashes) => dashes.trim())
          .filter((dashes) => dashes !== "")
          .map(alignment);
  return (
    <div className="focus-frame">
      <section
        // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a scrolling region must take focus to scroll by keyboard
        tabIndex={0}
        aria-label="Table"
        data-scroll-frame
        className="overflow-x-auto"
      >
        {/* Marked as a table with widths of its own, so the data tables' column rules (styles.css) leave it. */}
        <table data-resized="">
          <thead>
            <tr>
              {header !== null &&
                rowCells(header).map(({ at, cell }, column) => (
                  <th
                    key={at}
                    scope="col"
                    className={cn(
                      "head-rule px-3 py-1.5 align-top font-medium first:pl-0 last:pr-0",
                      alignments[column],
                    )}
                  >
                    {cell !== null && inline(cell, cell.from, cell.to, drawing)}
                  </th>
                ))}
            </tr>
          </thead>
          <tbody>
            {node.getChildren("TableRow").map((row) => (
              <tr key={row.from}>
                {rowCells(row).map(({ at, cell }, column) => (
                  <td
                    key={at}
                    className={cn(
                      "cell-rule px-3 py-1.5 align-top first:pl-0 last:pr-0",
                      alignments[column],
                    )}
                  >
                    {cell !== null && inline(cell, cell.from, cell.to, drawing)}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </section>
    </div>
  );
}

/** A column's alignment from its dashes on the line under the header, such as `---:`. */
function alignment(dashes: string): string {
  if (!dashes.endsWith(":")) return "text-left";
  return dashes.startsWith(":") ? "text-center" : "text-right";
}

/** A table row's cell, at its place in the text; `cell` is null for an empty one. */
interface RowCell {
  readonly at: number;
  readonly cell: SyntaxNode | null;
}

function rowCells(row: SyntaxNode): RowCell[] {
  const children = childrenOf(row);
  return children.flatMap((child, index): RowCell[] => {
    if (child.name === "TableCell") return [{ at: child.from, cell: child }];
    // The parser leaves an empty cell out, between its two bars.
    return children[index - 1]?.name === "TableDelimiter" ? [{ at: child.from, cell: null }] : [];
  });
}
