import autoprefixer from "autoprefixer";
import postcss from "postcss";
import { readFileSync } from "node:fs";

const compatibility = JSON.parse(readFileSync(new URL("./config/compatibility.json", import.meta.url)));

// Only preflight is layered. Keep native precedence on modern engines.
// On older WebKit put theme before base before unlayered application rules.
// Split unsupported pseudo-elements out of forgiving-looking selector lists:
// a single unknown selector would otherwise discard the entire reset.
function resetFallback(root) {
  const fallback = postcss.atRule({ name: "supports", params: "not (color: revert-layer)" });
  root.walkAtRules("layer", layer => {
    if (!layer.nodes) return;
    if (!["theme", "base"].includes(layer.params)) throw layer.error("Review new layer ordering");
    for (const node of layer.nodes) fallback.append(node.clone());
  });
  fallback.walkRules(rule => {
    rule.selector = rule.selector.replace(", ::backdrop", "").replace(", :host", "")
      .replace("abbr:where([title])", "abbr[title]")
      .replace(":where(select:is([multiple], [size]))", "select")
      .replace('button, input:where([type="button"], [type="reset"], [type="submit"])', "button")
      .replace('[hidden]:where(:not([hidden="until-found"]))', "[hidden]");
  });
  fallback.walkDecls(decl => {
    if (decl.important && decl.parent.selector !== "[hidden]") throw decl.error("Review reversed layer priority");
  });
  if (fallback.nodes?.length) root.prepend(fallback);
}

function expand(decl, names, values) {
  names.forEach((prop, i) => decl.cloneBefore({ prop, value: values[i] ?? values[i % 2] ?? values[0] }));
  decl.remove();
}

const value = (rule, prop) => rule.nodes.find(node => node.prop === prop)?.value;

// CSS.supports(gap) also succeeds on grid-only implementations. Gate the
// generated margins on a measured flex layout, never on the CSS parser.
function flexSpacing(root) {
  const layouts = new Map();
  root.walkRules(rule => {
    if (!value(rule, "display")) return;
    for (const selector of rule.selectors) layouts.set(selector, rule);
  });
  // A gap must not replace the auto margin that pins a control to an edge.
  root.walkDecls(/^margin-(left|top)$/, decl => {
    if (decl.value === "auto") decl.cloneAfter({ prop: decl.prop === "margin-left" ? "--flex-start" : "--flex-top" });
  });
  root.walkDecls("gap", decl => {
    const rule = decl.parent;
    const last = rule.selector.split(" ").pop();
    const layout = layouts.get(rule.selector) ?? layouts.get(last) ?? rule;
    if ((value(rule, "display") ?? value(layout, "display"))?.includes("grid")) return;
    const direction = value(rule, "flex-direction") ?? value(layout, "flex-direction") ?? "row";
    const column = direction.startsWith("column");
    const reverse = direction.endsWith("reverse");
    const [row, col = row] = postcss.list.space(decl.value);
    const edge = column ? (reverse ? "bottom" : "top") : (reverse ? "inline-end" : "inline-start");
    const wrap = value(layout, "flex-wrap") === "wrap";
    const selectors = rule.selectors.map(sel => `[data-no-flex-gap] ${sel}`);
    const spacing = postcss.rule({ selectors: selectors.map(sel =>
      `${sel} > *:not([hidden])${wrap ? "" : " ~ *:not([hidden])"}`) });
    const gap = column ? row : col;
    const override = column ? "--flex-top" : "--flex-start";
    spacing.append({ prop: "margin-" + edge, value: `var(${override}, ${gap})` });
    // A more specific layout can change an inherited row into a column.
    if (value(rule, "flex-direction") && rule.selector.includes(" ")) {
      spacing.append({ prop: column ? "margin-inline-start" : "margin-top", value: "0" });
    }
    if (wrap) {
      spacing.append({ prop: "margin-top", value: row });
      const offset = postcss.rule({ selectors });
      // Keep bordered cards in place by taking the gutter from their
      // existing padding. Unframed rows can extend into the margin.
      if (value(rule, "padding") === row && row === col) {
        offset.append({ prop: "padding-inline-start", value: "0" });
        offset.append({ prop: "padding-top", value: "0" });
      } else {
        offset.append({ prop: "margin-inline-start", value: `calc(-1 * ${col})` });
        offset.append({ prop: "margin-top", value: `calc(${value(rule, "margin-top") ?? "0px"} - ${row})` });
      }
      rule.after(offset);
    }
    rule.after(spacing);
  });
}

export default {
  plugins: [
    {
      postcssPlugin: "rbxport-compatibility",
      Once(root) {
        resetFallback(root);
        root.walkDecls(decl => {
          const parts = postcss.list.space(decl.value);
          if (decl.prop === "inset") expand(decl, ["top", "right", "bottom", "left"], parts);
          if (decl.prop === "padding-inline") expand(decl, ["padding-left", "padding-right"], parts);
          if (decl.prop === "padding-block") expand(decl, ["padding-top", "padding-bottom"], parts);
          if (decl.prop === "translate") {
            if (value(decl.parent, "transform")) throw decl.error("Compose translation before transform");
            decl.prop = "transform";
            decl.value = `translate(${parts.join(", ")})`;
          }
          if (decl.prop === "overflow" && decl.value === "clip") decl.cloneBefore({ value: "hidden" });
        });
        root.walkRules(rule => {
          if (!rule.selector.includes(":focus-visible")) return;
          const supports = postcss.atRule({ name: "supports", params: "not selector(:focus-visible)" });
          supports.append(rule.clone({ selector: rule.selector.replace(/:focus-visible/g, ":focus") }));
          rule.before(supports);
        });
        flexSpacing(root);
        root.walk(node => { node.source ??= node.parent.source; });
      },
    },
    autoprefixer({ overrideBrowserslist: compatibility.browsers }),
  ],
};
