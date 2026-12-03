// SPDX-License-Identifier: AGPL-3.0-or-later

import { defineConfig } from "@inlang/paraglide-js";

export default defineConfig({
  outdir: "./src/paraglide",
  strategy: ["localStorage", "globalVariable", "preferredLanguage", "baseLocale"],
  localStorageKey: "soramux.locale",
  emitTsDeclarations: true,
  emitGitIgnore: true,
  emitPrettierIgnore: true,
  emitReadme: false,
  outputStructure: "locale-modules",
});
