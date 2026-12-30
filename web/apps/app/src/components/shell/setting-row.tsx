import type { ReactNode } from "react";

interface SettingRowProps {
  title: string;
  /** One muted line under the title. */
  description: string;
  /** The control, labelled with `title`. */
  children: ReactNode;
}

/**
 * A setting and its control share a row up to 720px wide. Below 448px the widest choice
 * leaves too little room for a description, so put controls under their descriptions.
 */
export function SettingRow({ title, description, children }: SettingRowProps) {
  return (
    <div className="@container/setting px-5 py-3 not-first:border-t not-first:border-line">
      <div className="grid max-w-180 grid-cols-1 items-center gap-x-8 gap-y-0.5 @md/setting:grid-cols-setting-row">
        <p className="font-medium">{title}</p>
        <p className="col-start-1 text-xs/5 text-muted-foreground">{description}</p>
        <div className="w-fit max-w-full @max-md/setting:mt-2.5 @md/setting:col-start-2 @md/setting:row-span-2 @md/setting:row-start-1">
          {children}
        </div>
      </div>
    </div>
  );
}
