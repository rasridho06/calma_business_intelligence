// Usage (from calma/web): node ../../docs/design/query-console/shoot.mjs
// Set CHROME_PATH to use an installed browser instead of the one from Playwright.
import { createRequire } from "node:module";
const require = createRequire(process.cwd() + "/package.json");
const { chromium } = require("@playwright/test");
const names = ["01-write-and-run","02-running-selection","03-error-position","04-large-result","05-history","06-saved-queries","07-save-dialog"];
const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH });
const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
await page.goto(new URL("mockup.html", import.meta.url).href);
for (const [i, name] of names.entries()) {
  await page.locator(`#s${i + 1}`).screenshot({ path: new URL(`${name}.png`, import.meta.url).pathname });
}
await browser.close();
