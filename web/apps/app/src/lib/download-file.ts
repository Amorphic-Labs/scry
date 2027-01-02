/**
 * Saves the export at `url`, a path of scry's own API, under the name its answer gives. The
 * browser shows the progress, and a refused export as a failed download.
 */
export function downloadFile(url: string) {
  const link = document.createElement("a");
  link.href = url;
  // The attribute keeps the page open when the server answers a problem instead of a file.
  link.download = "";
  link.click();
}
