// SPDX-License-Identifier: AGPL-3.0-or-later

export function cn(...values: Array<string | false | null | undefined>): string {
  return values.filter((value): value is string => Boolean(value)).join(" ");
}
