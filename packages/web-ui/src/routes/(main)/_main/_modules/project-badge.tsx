// SPDX-License-Identifier: AGPL-3.0-or-later

import { cn } from "../../../../components/ui/cn";

const BADGE_HUES = [285, 150, 30, 48, 205, 255, 165, 350] as const;

export function projectInitials(name: string): string {
  const letters = name.replace(/[^\p{L}\p{N}]/gu, "");
  return (letters.length > 0 ? letters.slice(0, 2) : "?").toUpperCase();
}

function hueFor(key: string): number {
  let hash = 0;
  for (const char of key) {
    hash = (hash * 31 + (char.codePointAt(0) ?? 0)) >>> 0;
  }
  return BADGE_HUES[hash % BADGE_HUES.length] ?? 285;
}

/** Two-letter project mark whose color is derived stably from the project id. */
export function ProjectBadge({
  name,
  colorKey,
  className,
}: {
  readonly name: string;
  readonly colorKey: string;
  readonly className?: string;
}) {
  const hue = hueFor(colorKey || name);
  return (
    <span
      aria-hidden="true"
      className={cn(
        "flex h-5 min-w-5 shrink-0 items-center justify-center px-0.5 text-[9px] leading-none font-bold",
        className,
      )}
      style={{
        color: `hsl(${hue} 80% 68%)`,
        backgroundColor: `hsl(${hue} 45% 22% / 0.7)`,
      }}
    >
      {projectInitials(name)}
    </span>
  );
}
