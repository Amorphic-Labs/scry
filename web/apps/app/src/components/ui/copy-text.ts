import { toast } from "./toast";

/** Write text to the clipboard and report success or failure in a toast. */
export async function copyText(text: string, label: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
    toast.add({ title: `${label} copied.`, type: "success", timeout: 1800 });
  } catch {
    toast.add({
      title: "Couldn't copy to the clipboard",
      description: "Check clipboard permissions in your browser.",
      type: "error",
    });
  }
}
