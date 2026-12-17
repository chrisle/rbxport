import type { CatalogInspection } from "@/ipc/types";

const CATALOG_STATUS: Record<CatalogInspection["state"], string> = {
  empty: "No device catalogs found",
  beforeSyncCore: "Device catalogs without SyncCore",
  inSync: "Device catalog check passed",
  pendingDifferences: "Device catalogs have pending differences",
  unreadable: "Device catalogs could not be read",
  busy: "Device catalogs are busy. Wait for the current operation and check again.",
};

export function deviceCatalogStatus(state: CatalogInspection["state"], hasDifferences = false): string {
  return CATALOG_STATUS[state === "beforeSyncCore" && hasDifferences ? "pendingDifferences" : state];
}
