// Pass two built mock directories and an output directory. No desktop IPC,
// installed library, external frames or network services are involved.
import { chromium, webkit } from "@playwright/test";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import postcss from "postcss";
import process from "node:process";

const [before, after, output, mode] = process.argv.slice(2);
mkdirSync(output, { recursive: true });
const cases = {
  browser: "", simple: "", artwork: "", narrow: "", grid: "", dual: "", info: "", device: "", analysis: "", updates: "",
  missing: "&missing=7", loading: "&slow", unavailable: "&libraryunavailable", empty: "&nolibrary",
  jog: "#preferences/djSystem", preferences: "#preferences/analysis", backups: "#preferences/backups", translated: "#preferences/advanced",
  sync: "#sync", report: "#report", log: "#log",
};

async function capture(browser, dir, name, forced) {
  const page = await browser.newPage({ viewport: { width: 1600, height: 980 }, reducedMotion: "reduce" });
  page.setDefaultTimeout(12000);
  await page.clock.setFixedTime(new Date("2026-10-15T12:00:00Z"));
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  await page.route("**/*", route => {
    const url = new URL(route.request().url());
    if (url.origin !== "http://localhost") return route.abort();
    const path = join(dir, url.pathname === "/" ? "index.html" : url.pathname);
    if (forced && path.endsWith(".css")) {
      const css = postcss.parse(readFileSync(path, "utf8"));
      css.walkAtRules("layer", rule => { rule.remove(); });
      css.walkAtRules("supports", rule => {
        if (rule.params.includes("revert-layer")) rule.replaceWith(...rule.nodes);
      });
      css.walkDecls(decl => {
        if (["aspect-ratio", "accent-color", "contain"].includes(decl.prop) || decl.value.includes("color-mix(")) decl.remove();
      });
      return route.fulfill({ body: css.toString(), contentType: "text/css" });
    }
    return route.fulfill({ path });
  });
  try {
    await page.addInitScript(({ name, forced }) => {
      if (window !== window.top) return;
      localStorage.setItem("rbl.preferences", JSON.stringify({
        advanced: { protectLibrary: false }, view: { locale: name === "translated" ? "de" : "en" },
      }));
      if (forced) {
        delete window.ResizeObserver;
        delete Array.prototype.at;
        delete Object.hasOwn;
        delete Crypto.prototype.randomUUID;
        delete HTMLDialogElement.prototype.showModal;
        document.addEventListener("DOMContentLoaded", () => {
          document.documentElement.dataset.noFlexGap = "";
        });
      }
    }, { name, forced });
    await page.goto("http://localhost/?writable=1" + cases[name]);
    await page.locator("#root > *").first().waitFor({ state: "attached" });
    const role = (role, name) => page.getByRole(role, { name, exact: true });
    const title = page.locator('[role="gridcell"][data-col="title"]').nth(3);
    if (["browser", "simple", "artwork", "narrow", "grid", "dual", "info", "device", "analysis", "updates", "missing"].includes(name)) await title.waitFor();
    if (name === "grid") {
      await title.dblclick();
      await role("tab", "GRID").click();
      await page.getByTestId("grid-bpm").waitFor();
    }
    if (name === "narrow") {
      await page.locator('[data-browser-side="main"][data-browser-pane="list"]').evaluate(pane => { pane.style.width = "265px"; });
    }
    if (name === "artwork") await page.getByTestId("artwork-mode-full").click();
    if (name === "dual" || name === "simple") {
      await role("button", "Layout").click();
      await role("menuitemradio", name === "dual" ? "2 PLAYER" : "SIMPLE PLAYER").click();
    }
    if (name === "device") {
      await role("tab", "Devices").click();
      await page.getByRole("treeitem", { name: /TEST/ }).first().click();
      await role("region", "Device TEST").waitFor();
    }
    if (["info", "missing", "updates"].includes(name)) {
      await title.click();
      await page.waitForFunction(() => "__menu" in window);
      await page.evaluate(id => window.__menu(id), name);
      await page.getByRole(name === "info" ? "complementary" : "dialog").first().waitFor();
    }
    if (name === "analysis") {
      await title.click();
      await page.keyboard.press("Shift+Meta+A");
      await role("dialog", "Analysis Setting").waitFor();
    }
    if (name === "backups") await role("tab", "Backups").click();
    if (cases[name].startsWith("#")) await page.getByRole("dialog").first().waitFor();
    await page.mouse.move(0, 0);

    await page.waitForTimeout(name === "updates" ? 3500 : 850);
    // Stabilize only the live FPS readout, preserving the layout and all chrome.
    await page.evaluate(force => {
      const fps = document.querySelector('[data-testid="app-cost"] span:last-child');
      if (fps) fps.textContent = "FPS 60";
      if (force) for (const el of document.querySelectorAll("*")) {
        if (getComputedStyle(el).display.endsWith("flex")) el.style.gap = "0";
      }
    }, forced);
    if (errors.length) throw new Error(errors.join(", "));
    if (!(await page.locator("body").innerText()).trim()) throw new Error("Blank window");
    if (process.env.UI_METRICS) {
      const metrics = await page.evaluate(() => Array.from(document.querySelectorAll("body *")).filter(e => e instanceof HTMLElement && e.offsetWidth).map(e => {
        const { x, y, width, height } = e.getBoundingClientRect();
        const style = getComputedStyle(e);
        return [e.className.split("_")[1] ?? e.tagName, x, y, width, height, style.marginLeft, style.marginTop, style.marginRight, style.display];
      }));
      writeFileSync(join(output, browser.browserType().name() + "-" + name + "-" + (dir === before ? "before" : "after") + ".json"), JSON.stringify(metrics));
    }
    return await page.screenshot({ animations: "disabled", caret: "hide" });
  } finally {
    await page.close();
  }
}

for (const engine of [webkit, chromium]) {
  const browser = await engine.launch();
  const diff = await browser.newPage();
  try {
    for (const name of Object.keys(cases)) {
      if (process.env.UI_CASES && !process.env.UI_CASES.split(",").includes(name)) continue;
      const id = engine.name() + "-" + name;
      try {
        for (const [label, dir] of [["before", before], ["after", after]]) {
          const png = await capture(browser, dir, name, mode === "--fallback" && label === "after");
          writeFileSync(join(output, id + "-" + label + ".png"), png);
        }
        const pixels = await diff.evaluate(async urls => {
          const canvas = document.createElement("canvas");
          canvas.width = 1600;
          canvas.height = 980;
          const ctx = canvas.getContext("2d");
          const [a,b] = await Promise.all(urls.map(async url => {
            const img = new Image();
            img.src = url;
            await img.decode();
            ctx.drawImage(img, 0, 0);
            return new Uint32Array(ctx.getImageData(0, 0, canvas.width, canvas.height).data.buffer);
          }));
          let changed = 0;
          let maxChannelDelta = 0;
          for (let i = 0; i < a.length; i++) {
            if (a[i] === b[i]) continue;
            changed++;
            for (let k = 0; k < 32; k += 8) {
              maxChannelDelta = Math.max(maxChannelDelta, Math.abs(((a[i] >>> k) & 255) - ((b[i] >>> k) & 255)));
            }
          }
          return { changed, maxChannelDelta };
        }, ["before", "after"].map(label => "data:image/png;base64," + readFileSync(join(output, id + "-" + label + ".png")).toString("base64")));
        console.log(id, pixels.changed, "pixels differ, maximum channel delta", pixels.maxChannelDelta);
        if (pixels.changed) process.exitCode = 1;
      } catch (e) {
        console.error(id, e.message);
        process.exitCode = 1;
      }
    }
  } finally {
    await browser.close();
  }
}
