/** The Instant Client driver, as the app reads the option (`thick` is its other name; anything else is the thin driver). */
export const isInstantClient = (driver: string | undefined | null) => ["instant_client", "thick"].includes((driver ?? "").trim());

/** The thin driver's go-ora helper (downloaded on first use): chosen, or given go-ora's options (`driver_options`), as the app reads them.
 *  (A server that requires native network encryption also gets it, found when it connects.) */
export const usesGoOraHelper = (driver: string | undefined | null, driverOptions: string | undefined | null) =>
  !isInstantClient(driver) && ((driver ?? "").trim() === "thin_helper" || (driverOptions ?? "").trim() !== "");
