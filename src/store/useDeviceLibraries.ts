/**
 * The Devices tree's sticks and what their own libraries hold.
 *
 * A stick's libraries are read the first time it is opened and kept; they
 * are read again after an edit to them, and whenever the device list
 * changes (an export, a stick plugged in or out). Reopening the logical tree
 * also reads it again so an externally edited catalog can be reopened.
 * A stick that is gone is forgotten. Nothing is polled.
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";

import { useTranslation } from "@/i18n";
import { getBackend } from "@/ipc/client";
import type { Device, DeviceFormat, DeviceLibrary, DevicePlaylistEdit, DevicePlaylistEditResult, TreeNode } from "@/ipc/types";
import { withDeviceLibraries } from "@/lib/deviceLibrary";
import { errorMessage } from "@/lib/errorMessage";
import { deviceId, deviceNodes, devicePath } from "@/lib/devices";

export interface DeviceLibraries {
  /** The Devices section: each stick, and under an opened one its libraries. */
  nodes: TreeNode[];
  /** Current library-read failures, by device tree node ID. */
  errors: ReadonlyMap<string, string>;
  /** Mounts with a successful read for the current volume, including empty sticks. */
  loadedPaths: ReadonlySet<string>;
  /** Load a stick, or refresh its logical tree when explicitly reopened. */
  expand: (node: TreeNode, retryFailed?: boolean) => void;
  /**
   * Changes one library's playlists on a stick, then reads the stick again.
   * Rejects with the backend's reason, having changed nothing.
   */
  edit: (path: string, format: DeviceFormat, edit: DevicePlaylistEdit, revision?: string) => Promise<DevicePlaylistEditResult>;
  refresh: (path: string) => Promise<void>;
  /** Bumped after every edit, so a view of a stick's library opens again. */
  revision: number;
}

interface DeviceOwner { volumeId: string }
interface LibraryRead { owner: DeviceOwner }
interface LoadedLibraries {
  owner: DeviceOwner;
  libraries: readonly DeviceLibrary[] | null;
  error?: string;
}

export function useDeviceLibraries(devices: readonly Device[], onError: (message: string) => void): DeviceLibraries {
  const t = useTranslation();
  const [loaded, setLoaded] = useState<ReadonlyMap<string, LoadedLibraries>>(() => new Map());
  const [owners, setOwners] = useState<ReadonlyMap<string, DeviceOwner>>(() =>
    new Map(devices.map(device => [device.path, { volumeId: device.volumeId }])));
  const current = useRef<ReadonlyMap<string, DeviceOwner> | null>(null);
  const [revision, setRevision] = useState(0);
  // Sticks asked for and not yet answered, so a double-click on a twisty
  // does not read the same stick twice.
  const pending = useRef(new Map<string, LibraryRead>());
  // Only committed devices own replies. A return to the same mount spelling
  // after removal gets a new owner, even when its volume ID is unchanged.
  useLayoutEffect(() => {
    const previous = current.current ?? owners;
    const next = new Map(devices.map(device => {
      const owner = previous.get(device.path);
      return [device.path, owner?.volumeId === device.volumeId ? owner : { volumeId: device.volumeId }] as const;
    }));
    current.current = next;
    for (const [path, request] of pending.current) {
      if (next.get(path) !== request.owner) pending.current.delete(path);
    }
    if (owners.size !== next.size || [...next].some(([path, owner]) => owners.get(path) !== owner)) setOwners(next);
  }, [devices, owners]);
  useLayoutEffect(() => () => {
    current.current = null;
    pending.current.clear();
  }, []);
  const known = useRef(loaded);
  useLayoutEffect(() => {
    known.current = loaded;
  }, [loaded]);

  const read = useCallback(async (path: string) => {
    const owner = current.current?.get(path);
    if (!owner) return false;
    const request = { owner };
    pending.current.set(path, request);
    const isCurrent = () => current.current?.get(path) === owner && pending.current.get(path) === request;
    let found: readonly DeviceLibrary[] | null = null;
    let failure: string | undefined;
    let published = false;
    try {
      const backend = await getBackend();
      if (!isCurrent()) return false;
      found = await backend.deviceLibraries(path);
    } catch (error) {
      if (isCurrent()) {
        failure = errorMessage(error);
        onError(failure);
      }
    } finally {
      if (isCurrent()) {
        pending.current.delete(path);
        setLoaded(previous => new Map(previous).set(path, {
          owner, libraries: found, ...(failure === undefined ? {} : { error: failure }),
        }));
        published = true;
      }
    }
    return published;
  }, [onError]);

  const refresh = useCallback(async (path: string) => {
    if (await read(path)) setRevision((revision) => revision + 1);
  }, [read]);

  const expand = useCallback(
    (node: TreeNode, openedByUser = false) => {
      const path = devicePath(node.id);
      if (path === null) return;
      const owner = current.current?.get(path);
      if (!owner || pending.current.get(path)?.owner === owner) return;
      const previous = known.current.get(path);
      if (previous?.owner !== owner) {
        void read(path);
      } else if (openedByUser && (previous.libraries === null || previous.libraries.some((library) => library.logical))) {
        void refresh(path);
      }
    },
    [read, refresh],
  );

  // A stick that left is forgotten; one still here is read again, since the
  // list changes when an export has just rewritten it.
  useEffect(() => {
    const present = new Set(devices.map((d) => d.path));
    setLoaded((current) => {
      const kept = new Map([...current].filter(([path]) => present.has(path)));
      return kept.size === current.size ? current : kept;
    });
    let refreshed = false;
    for (const path of known.current.keys()) {
      if (present.has(path) && pending.current.get(path)?.owner !== current.current?.get(path)) {
        refreshed = true;
        void read(path);
      }
    }
    if (refreshed) setRevision(current => current + 1);
  }, [devices, read]);

  const edit = useCallback(
    async (path: string, format: DeviceFormat, change: DevicePlaylistEdit, revision?: string) => {
      const owner = current.current?.get(path);
      const backend = await getBackend();
      if (revision && current.current?.get(path) !== owner) throw new Error(t("That device is no longer connected."));
      const result = revision
        ? await backend.devicePlaylistEdit(path, format, change, revision)
        : await backend.devicePlaylistEdit(path, format, change);
      if (result.changed > 0 && current.current?.get(path) === owner) {
        if (await read(path)) setRevision((r) => r + 1);
      }
      return result;
    },
    [read, t],
  );

  const { nodes, errors, loadedPaths } = useMemo(() => {
    const visible = new Map<string, readonly DeviceLibrary[]>();
    const errors = new Map<string, string>();
    for (const device of devices) {
      const found = loaded.get(device.path);
      if (!found || found.owner !== owners.get(device.path) || found.owner.volumeId !== device.volumeId) continue;
      if (found.libraries !== null) {
        visible.set(device.path, device.busy || device.accessDenied || device.unreadable
          ? found.libraries.map((library) => ({ ...library, editRevision: null }))
          : found.libraries);
      }
      if (found.error !== undefined) errors.set(deviceId(device), found.error);
    }
    return { nodes: withDeviceLibraries(deviceNodes(devices), visible, t), errors, loadedPaths: new Set(visible.keys()) };
  }, [devices, loaded, owners, t]);

  return useMemo(() => ({ nodes, errors, loadedPaths, expand, edit, refresh, revision }), [nodes, errors, loadedPaths, expand, edit, refresh, revision]);
}
