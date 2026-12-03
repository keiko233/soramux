import StyleDictionary from "style-dictionary";

/**
 * The raw DTCG value lives under `$value` before transforms run; after
 * normalization Style Dictionary exposes it as `value`. Read whichever exists
 * so this works with no transforms configured.
 */
function rawValue(token) {
  return token.$value !== undefined ? token.$value : token.value;
}

function tokenType(token) {
  return token.$type ?? token.type;
}

function toCssValue(type, value) {
  if (type === "color") {
    if (value && typeof value === "object" && value.colorSpace === "oklch") {
      const components = Array.isArray(value.components) ? value.components : [];
      const alpha = value.alpha === undefined ? "" : ` / ${value.alpha}`;
      return `oklch(${components.join(" ")}${alpha})`;
    }
    if (value && typeof value === "object" && value.colorSpace === "srgb") {
      const components = Array.isArray(value.components) ? value.components : [];
      const alpha = value.alpha === undefined ? "" : ` / ${value.alpha}`;
      return `rgb(${components.join(" ")}${alpha})`;
    }
    return String(value);
  }
  if (type === "dimension") {
    if (value && typeof value === "object" && "value" in value) {
      return `${value.value}${value.unit ?? "px"}`;
    }
    return String(value);
  }
  if (Array.isArray(value)) {
    return value.join(", ");
  }
  return String(value);
}

function cssVarName(path) {
  const [group, ...rest] = path;
  const kebab = (part) => part.replace(/([a-z0-9])([A-Z])/g, "$1-$2").toLowerCase();
  if (group === "font") {
    return `--font-${rest
      .filter((part) => part !== "family")
      .map(kebab)
      .join("-")}`;
  }
  return `--${group}-${rest.map(kebab).join("-")}`;
}

function shadcnVarName(path) {
  const kebab = (part) => part.replace(/([a-z0-9])([A-Z])/g, "$1-$2").toLowerCase();
  const rest = path[0] === "color" ? path.slice(1) : path;
  const name = rest.map(kebab).join("-");
  return name === "surface-base" ? "--background" : `--${name}`;
}

StyleDictionary.registerFormat({
  name: "soramux/theme-css",
  format({ dictionary }) {
    const colorTokens = [];
    const otherTokens = [];
    for (const token of dictionary.allTokens) {
      if (tokenType(token) === "color") {
        colorTokens.push(token);
      } else {
        otherTokens.push(token);
      }
    }
    const rootLines = [":root {"];
    for (const token of colorTokens) {
      rootLines.push(
        `  ${shadcnVarName(token.path)}: ${toCssValue(tokenType(token), rawValue(token))};`,
      );
    }
    rootLines.push("}", "");
    const themeLines = ["@theme inline {"];
    for (const token of colorTokens) {
      const name = shadcnVarName(token.path);
      themeLines.push(`  --color${name.slice(1)}: var(${name});`);
    }
    themeLines.push("}", "");
    const lines = ["@theme {"];
    for (const token of otherTokens) {
      lines.push(`  ${cssVarName(token.path)}: ${toCssValue(tokenType(token), rawValue(token))};`);
    }
    lines.push("}", "");
    return [...rootLines, ...themeLines, ...lines].join("\n");
  },
});

StyleDictionary.registerFormat({
  name: "soramux/flat-json",
  format({ dictionary }) {
    const flat = {};
    for (const token of dictionary.allTokens) {
      flat[token.path.join(".")] = toCssValue(tokenType(token), rawValue(token));
    }
    return `${JSON.stringify(flat, null, 2)}\n`;
  },
});

const styleDictionary = new StyleDictionary({
  source: ["tokens.json"],
  log: { verbosity: "silent" },
  platforms: {
    theme: {
      transforms: [],
      buildPath: "dist/",
      files: [{ destination: "theme.css", format: "soramux/theme-css" }],
    },
    flat: {
      transforms: [],
      buildPath: "dist/",
      files: [{ destination: "tokens-flat.json", format: "soramux/flat-json" }],
    },
  },
});

await styleDictionary.buildAllPlatforms();
