/** Check at the time of the download. A laptop can change networks without reloading the page. */
export function isConnectionLimited(): boolean {
  const connection = "connection" in navigator ? navigator.connection : null;
  return (
    connection !== null &&
    typeof connection === "object" &&
    (("saveData" in connection && connection.saveData === true) ||
      ("effectiveType" in connection && connection.effectiveType !== "4g"))
  );
}
