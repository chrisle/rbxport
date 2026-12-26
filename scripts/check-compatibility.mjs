// Audit the delivered code, including vendor and lazy chunks after obfuscation.
// ES2020 parsing is necessary but insufficient (notably regexp lookbehind).
import { parse } from "acorn";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import postcss from "postcss";

const read = path => readFileSync(path, "utf8");
const policy = JSON.parse(read("config/compatibility.json"));
const files = (dir, suffix) => readdirSync(dir, { recursive: true })
  .filter(file => file.endsWith(suffix)).map(file => join(dir, file));
const errors = [];
const uses = new Map();
const protectedNames = new Set(policy.protected);
const tracked = new Set(["at", "hasOwn", "randomUUID", "showModal", "ResizeObserver",
  "AbortController", "createImageBitmap", "writeText", "TextEncoder", "TextDecoder", "allSettled"]);

function checkScript(file, sourceType) {
  const ast = parse(read(file), { ecmaVersion: policy.ecmaVersion, sourceType });
  const work = [ast];
  while (work.length) {
    const node = work.pop();
    if (node.bigint !== undefined) errors.push(`${file}:${node.start}: BigInt literal`);
    if (node.regex && /\(\?<[!=]/.test(node.regex.pattern)) errors.push(`${file}:${node.start}: regexp lookbehind`);
    if (node.type === "CallExpression" || node.type === "NewExpression") {
      const callee = node.callee;
      const name = callee.property?.name ?? callee.property?.value ?? callee.name;
      if (protectedNames.has(name)) errors.push(`${file}:${node.start}: ${name}`);
      if (tracked.has(name)) {
        if (!uses.has(name)) uses.set(name, new Set());
        uses.get(name).add(file);
      }
    }
    for (const child of Object.values(node)) {
      if (Array.isArray(child)) work.push(...child.filter(entry => entry?.type));
      else if (child?.type) work.push(child);
    }
  }
  return ast;
}

const directory = process.argv[2] ?? "dist";
const scripts = files(directory, ".js");
const styles = files(directory, ".css");
const entry = scripts.find(file => /[\\/]index-[^/]+\.js$/.test(file));
if (!entry || !styles.length) throw new Error("Missing production entry or styles");
for (const file of scripts) {
  const ast = checkScript(file, "module");
  if (file === entry && ast.body.some(node => node.type === "ImportDeclaration")) {
    errors.push(`${file}: static dependency evaluates before compatibility setup`);
  }
}
for (const file of styles) {
  const root = postcss.parse(read(file), { from: file });
  root.walkRules(rule => {
    if (rule.selector.includes(":has(")) errors.push(`${file}: ${rule.selector}`);
  });
  root.walkDecls(decl => {
    if (policy.expandCSS.includes(decl.prop)) errors.push(`${file}: unexpanded ${decl.prop}`);
  });
}
console.log(`Checked ${scripts.length} scripts and ${styles.length} styles for ${policy.targets.join(", ")}`);
// Optional locked Tauri source templates, before the shell substitutes values.
if (process.argv[3]) {
  const templates = files(process.argv[3], ".js");
  if (!templates.length) throw new Error("No initialization scripts found");
  for (const file of templates) checkScript(file, "script");
  console.log(`Checked ${templates.length} Tauri templates`);
}
if (process.env.RBXPORT_INVENTORY) console.log(JSON.stringify(Object.fromEntries(
  Array.from(uses, ([name, paths]) => [name, [...paths]])), null, 2));
if (errors.length) throw new Error(errors.join("\n"));
