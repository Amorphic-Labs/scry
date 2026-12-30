import { createFileRoute } from "@tanstack/react-router";
import { SettingsFrame } from "#/components/shell/settings-frame";
import { features } from "#/shell";

export const Route = createFileRoute("/settings/")({
  staticData: { time: "none" },
  head: () => ({ meta: [{ title: "Settings · scry" }] }),
  component: SettingsPage,
});

function SettingsPage() {
  return (
    <main className="flex min-w-0 flex-col section-gap page-grid">
      {/* The top bar's Settings button names the page, as the active tab names every other. */}
      <h1 className="sr-only">Settings</h1>
      <SettingsFrame features={features} />
    </main>
  );
}
