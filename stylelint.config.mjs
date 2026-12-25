import { readFileSync } from "node:fs";

const policy = JSON.parse(readFileSync(new URL("./config/compatibility.json", import.meta.url)));
export default {
  rules: {
    "selector-pseudo-class-disallowed-list": policy.unsupportedSelectors,
    "property-disallowed-list": ["rotate", "scale"],
    "at-rule-disallowed-list": ["layer", "container", "scope"],
  },
  overrides: [{
    // The reset has a separate preflight for engines without layers.
    files: ["src/styles/reset.css"],
    rules: { "at-rule-disallowed-list": null, "selector-pseudo-class-disallowed-list": ["has"] },
  }],
};
