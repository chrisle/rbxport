// Refresh the source inventory separately from the post-minification audit.
// TypeScript resolves array.at and useHotCues().at to different declarations.
import { readFileSync, readdirSync } from "node:fs";
import { relative } from "node:path";
import process from "node:process";
import postcss from "postcss";
import ts from "typescript";

const { options, fileNames } = ts.parseJsonConfigFileContent(
  ts.readConfigFile("tsconfig.json", ts.sys.readFile).config, ts.sys, process.cwd(),
);
const production = file => !/(?:\.test\.|\/fixtures\/|\/(?:mock-|backend-mock\.))/.test(file);
const program = ts.createProgram(fileNames.filter(f => f.includes("/src/") && production(f)), options);
const types = program.getTypeChecker();
const inventory = {};
const record = (key, location) => (inventory[key] ??= []).push(location);
const methods = new Set([
  "at", "hasOwn", "replaceAll", "randomUUID", "getRandomValues", "showModal", "writeText",
  "ResizeObserver", "AbortController", "createImageBitmap", "TextEncoder", "TextDecoder",
  "DateTimeFormat", "NumberFormat", "allSettled", "URL", "DataTransfer", "getContext",
]);
for (const source of program.getSourceFiles()) {
  const path = relative(process.cwd(), source.fileName).replaceAll("\\", "/");
  if (!path.startsWith("src/") || source.isDeclarationFile || !production(path)) continue;
  function visit(node) {
    if (ts.isCallExpression(node) || ts.isNewExpression(node)) {
      const expr = node.expression;
      const name = ts.isPropertyAccessExpression(expr) ? expr.name.text : ts.isIdentifier(expr) ? expr.text : "";
      if (methods.has(name)) {
        const declaration = types.getResolvedSignature(node)?.getDeclaration()?.getSourceFile();
        const kind = !declaration ? "unknown" : program.isSourceFileDefaultLibrary(declaration) ? "platform" : "local";
        record(`${kind}.${name}`, `${path}:${source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1}`);
      }
    }
    ts.forEachChild(node, visit);
  }
  visit(source);
}
for (const path of readdirSync("src", { recursive: true }).filter(file => file.endsWith(".css") && production(file))) {
  const sheet = postcss.parse(readFileSync("src/" + path, "utf8"));
  const at = node => `src/${path}:${node.source.start.line}`;
  sheet.walkAtRules(/^(layer|container|scope)$/, rule => { record("css.@" + rule.name, at(rule)); });
  sheet.walkRules(rule => {
    for (const [, name] of rule.selector.matchAll(/:(focus-visible|where|has|is|backdrop)\b/g)) record("css.:" + name, at(rule));
  });
  sheet.walkDecls(decl => {
    if (/^(gap|translate|rotate|scale|inset|aspect-ratio|accent-color|contain)$/.test(decl.prop)) record("css." + decl.prop, at(decl));
    if (decl.value.includes("color-mix(")) record("css.color-mix", at(decl));
  });
}
console.log(JSON.stringify(inventory, null, 2));
