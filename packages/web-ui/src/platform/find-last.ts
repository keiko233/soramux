// SPDX-License-Identifier: AGPL-3.0-or-later

/** `Array.prototype.findLast` with a type guard, kept as a tiny named helper. */
export function findLast<T, S extends T>(
  values: readonly T[],
  predicate: (value: T) => value is S,
): S | undefined {
  for (let index = values.length - 1; index >= 0; index -= 1) {
    const value = values[index];
    if (value !== undefined && predicate(value)) {
      return value;
    }
  }
  return undefined;
}
