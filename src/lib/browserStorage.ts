/** The slice of Storage the search window's small caches use. */
export type Store = Pick<Storage, "getItem" | "setItem">;

/** window.localStorage, or null where reading it throws (a private
 * profile, a blocked store). Callers then keep their caches in memory. */
export function browserStorage(): Store | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}
