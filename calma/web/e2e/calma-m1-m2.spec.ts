import { spawn } from "node:child_process";
import type { ChildProcess } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DEFAULT_CALMA_BIN = path.resolve(__dirname, "../../target/debug/calma");

const CUSTOMERS_CSV = [
  "customer_id,name,city,tier",
  "1,Siti Rahma,Jakarta,gold",
  "2,Budi Santoso,Bandung,silver",
  "3,Ayu Lestari,Surabaya,gold",
  "4,Raka Pratama,Yogyakarta,bronze",
  "5,Dewi Kartika,Jakarta,silver",
  "",
].join("\n");

const ORDERS_CSV = [
  "order_id,customer_id,order_date,amount,status",
  "101,1,2026-12-01,250000,paid",
  "102,2,2026-12-02,120000,paid",
  "103,1,2026-12-05,410000,paid",
  "104,3,2026-12-06,890000,paid",
  "105,4,2026-12-07,75000,cancelled",
  "106,5,2026-12-10,330000,paid",
  "107,3,2026-12-12,540000,pending",
  "",
].join("\n");

interface RunningServer {
  baseUrl: string;
  bootstrapToken: string;
  dataDir: string;
  samplesDir: string;
  child: ChildProcess;
  stop: () => Promise<void>;
}

async function allocateFreePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      if (!addr || typeof addr === "string") {
        server.close(() => reject(new Error("failed to allocate free TCP port")));
        return;
      }
      const { port } = addr;
      server.close((err) => {
        if (err) {
          reject(err);
        } else {
          resolve(port);
        }
      });
    });
  });
}

/** A listener that rejects every password, with the message of PostgreSQL. */
async function rejectingPostgres(): Promise<net.Server> {
  const postgres = net.createServer((socket) => {
    socket.on("error", () => {});
    socket.on("data", (data) => {
      if (data.length === 8 && data.readUInt32BE(4) === 80877103) {
        socket.write("N"); // no TLS
        return;
      }
      const fields = Buffer.from(
        'SFATAL\0VFATAL\0C28P01\0Mpassword authentication failed for user "calma"\0\0',
      );
      const head = Buffer.from("E\0\0\0\0");
      head.writeUInt32BE(fields.length + 4, 1);
      socket.end(Buffer.concat([head, fields]));
    });
  });
  await new Promise<void>((resolve) => postgres.listen(0, "127.0.0.1", resolve));
  return postgres;
}

async function startCalmaServer(): Promise<RunningServer> {
  const calmaBin = process.env.CALMA_BIN ?? DEFAULT_CALMA_BIN;
  if (!fs.existsSync(calmaBin)) {
    throw new Error(
      `Calma binary not found at ${calmaBin}. Build it first with: cargo build -p calma-cli`,
    );
  }

  const rootDir = fs.mkdtempSync(path.join(os.tmpdir(), "calma-e2e-"));
  const dataDir = path.join(rootDir, "data");
  const samplesDir = path.join(rootDir, "samples");
  fs.mkdirSync(dataDir, { recursive: true });
  fs.mkdirSync(samplesDir, { recursive: true });
  fs.writeFileSync(path.join(samplesDir, "customers.csv"), CUSTOMERS_CSV, "utf8");
  fs.writeFileSync(path.join(samplesDir, "orders.csv"), ORDERS_CSV, "utf8");

  const port = await allocateFreePort();
  const baseUrl = `http://127.0.0.1:${port}`;

  const child = spawn(calmaBin, ["serve", "--port", String(port)], {
    env: {
      ...process.env,
      CALMA_DATA_DIR: dataDir,
      CALMA_ENV: "development",
      CALMA_LOG: "info",
      CALMA_ALERT_HOST_ALLOWLIST: "127.0.0.1",
      // Spec 04 AC-7 pages through 50,000 rows.
      CALMA_QUERY_MAX_ROWS: "50000",
      CALMA_QUERY_MAX_BYTES: "20971520",
    },
    stdio: ["ignore", "pipe", "pipe"],
  });

  let combinedOutput = "";
  const tokenRegex = /first-run bootstrap token \(printed once\):\s*([0-9a-f]+)/i;
  let bootstrapToken = "";

  const capture = (chunk: Buffer): void => {
    const text = chunk.toString("utf8");
    combinedOutput += text;
    if (!bootstrapToken) {
      const match = combinedOutput.match(tokenRegex);
      if (match?.[1]) {
        bootstrapToken = match[1];
      }
    }
  };
  child.stdout?.on("data", capture);
  child.stderr?.on("data", capture);

  const deadline = Date.now() + 20_000;
  let healthy = false;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(
        `calma serve exited prematurely with code ${child.exitCode}:\n${combinedOutput}`,
      );
    }
    try {
      const res = await fetch(`${baseUrl}/api/v1/health`);
      if (res.ok && bootstrapToken) {
        healthy = true;
        break;
      }
    } catch {
      // Server not listening yet.
    }
    await new Promise((r) => setTimeout(r, 150));
  }

  if (!healthy || !bootstrapToken) {
    child.kill("SIGKILL");
    throw new Error(`Timed out waiting for calma serve on ${baseUrl}:\n${combinedOutput}`);
  }

  const stop = async (): Promise<void> => {
    if (child.exitCode === null) {
      await new Promise<void>((resolve) => {
        const killTimer = setTimeout(() => {
          child.kill("SIGKILL");
          resolve();
        }, 5_000);
        child.once("exit", () => {
          clearTimeout(killTimer);
          resolve();
        });
        child.kill("SIGTERM");
      });
    }
    fs.rmSync(rootDir, { recursive: true, force: true });
  };

  return { baseUrl, bootstrapToken, dataDir, samplesDir, child, stop };
}

async function assertNoHorizontalOverflow(page: Page): Promise<void> {
  const { scrollWidth, clientWidth } = await page.evaluate(() => ({
    scrollWidth: document.documentElement.scrollWidth,
    clientWidth: document.documentElement.clientWidth,
  }));
  expect(scrollWidth, "viewport must not overflow horizontally (NFR-8)").toBeLessThanOrEqual(
    clientWidth,
  );
}

async function openConsole(page: Page, baseUrl: string, email: string, password: string) {
  await page.goto(baseUrl);
  await page.getByLabel("Email").fill(email);
  await page.getByLabel("Password").fill(password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("button", { name: "Query Console" }).click();
  return page.getByLabel("SQL query");
}

/** The SQL of the next request that Ctrl+Enter or a Run button sends. */
async function sentSql(page: Page, trigger: () => Promise<void>): Promise<string> {
  const request = page.waitForRequest("**/api/v1/query/execute");
  await trigger();
  return ((await request).postDataJSON() as { sql: string }).sql;
}

test.describe.serial("Calma Spec 01 M1–M2 Browser E2E QA", () => {
  let server: RunningServer;
  const adminEmail = "qa-admin@calma.local";
  const adminPassword = "QaAdminPass!2026";
  const editorEmail = "qa-editor@calma.local";
  const editorPassword = "QaEditorPass!2026";

  test.beforeAll(async () => {
    server = await startCalmaServer();
  });

  test.afterAll(async () => {
    if (server) {
      await server.stop();
    }
  });

  test("AC-3 & NFR-8: first-run bootstrap auto-signs in with persistent session cookie", async ({
    page,
  }) => {
    const consoleErrors: string[] = [];
    const pageErrors: string[] = [];
    page.on("console", (msg) => {
      if (msg.type() === "error") {
        consoleErrors.push(msg.text());
      }
    });
    page.on("pageerror", (err) => pageErrors.push(err.message));

    await page.goto(server.baseUrl);
    await expect(page.getByText(/healthy · v0\.1\.0/i)).toBeVisible();
    await expect(page.getByRole("heading", { name: "Sign in to Calma" })).toBeVisible();
    await assertNoHorizontalOverflow(page);

    // Switch to bootstrap form and verify wrong token is rejected.
    await page.getByRole("button", { name: "First-run admin bootstrap" }).click();
    await expect(page.getByRole("heading", { name: "First-run admin bootstrap" })).toBeVisible();
    await page.getByLabel("Bootstrap token").fill("wrong-token");
    await page.getByLabel("Display name").fill("QA Admin");
    await page.getByLabel("Email").fill(adminEmail);
    await page.getByLabel("Password").fill(adminPassword);
    await page.getByRole("button", { name: "Create the administrator" }).click();
    await expect(page.getByRole("alert")).toContainText(/invalid bootstrap token/i);

    // Submit real token -> must auto-login and load connectors with NO 401 error.
    await page.getByLabel("Bootstrap token").fill(server.bootstrapToken);
    await page.getByRole("button", { name: "Create the administrator" }).click();

    await expect(page.getByRole("heading", { name: "Welcome, QA Admin" })).toBeVisible();
    await expect(page.getByRole("heading", { name: "Configured connectors (0)" })).toBeVisible();
    await expect(page.getByText(/authentication required/i)).toHaveCount(0);
    await assertNoHorizontalOverflow(page);
    // Menu follows the data flow (load, explore, model, show), then operations, then admin.
    await expect(
      page.getByRole("navigation", { name: "Workspace sections" }).getByRole("button"),
    ).toHaveText([
      "Connectors",
      "Sync Pipelines",
      "dbt",
      "Query Console",
      "BI Studio",
      "Dashboards",
      "Schedules",
      "Lineage",
      "Activity",
      "Alerts",
      "Users",
    ]);

    // Reload verifies the real HttpOnly session cookie persists across navigations.
    await page.reload();
    await expect(page.getByRole("heading", { name: "Welcome, QA Admin" })).toBeVisible();
    await expect(page.getByRole("heading", { name: "Configured connectors (0)" })).toBeVisible();

    expect(pageErrors).toEqual([]);
    // Ignore expected 401 console resource logs from the initial unauthenticated `/auth/me`
    // and the intentional wrong-token bootstrap negative test.
    const unexpectedConsoleErrors = consoleErrors.filter((e) => !e.includes("401"));
    expect(unexpectedConsoleErrors).toEqual([]);
  });

  test("AC-6, AC-7, AC-13 & EC-5: multi-table CSV upload, JOIN, truncation, and SQL guard", async ({
    page,
  }) => {
    const pageErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));

    await page.goto(server.baseUrl);
    await page.getByLabel("Email").fill(adminEmail);
    await page.getByLabel("Password").fill(adminPassword);
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Welcome, QA Admin" })).toBeVisible();

    // 1. Upload customers.csv into a new local_file connector.
    const uploadSection = page.locator("section", { hasText: "Upload CSV / Parquet dataset" });
    await uploadSection.getByLabel("Connector name").fill("qa_sales");
    await uploadSection.getByLabel("Table name (SQL identifier)").fill("customers");
    await uploadSection
      .getByLabel("File (.csv or .parquet)")
      .setInputFiles(path.join(server.samplesDir, "customers.csv"));
    await uploadSection.getByRole("button", { name: "Upload file" }).click();

    await expect(page.getByRole("status")).toContainText('Uploaded table to "qa_sales"');
    await expect(page.getByRole("heading", { name: "Configured connectors (1)" })).toBeVisible();

    const connectorCard = page.locator("section", { hasText: "Configured connectors" });
    await expect(connectorCard).toContainText("qa_sales");
    await expect(connectorCard).toContainText(/connected/i);
    await expect(connectorCard).toContainText("customers");

    // 2. Attach orders.csv to the same local_file connector (multi-table).
    await uploadSection
      .getByLabel("Attach to existing local_file connector (optional)")
      .selectOption({ label: "qa_sales" });
    await uploadSection.getByLabel("Table name (SQL identifier)").fill("orders");
    await uploadSection
      .getByLabel("File (.csv or .parquet)")
      .setInputFiles(path.join(server.samplesDir, "orders.csv"));
    await uploadSection.getByRole("button", { name: "Upload file" }).click();

    await expect(page.getByRole("status")).toContainText("2 table(s) registered");
    await expect(connectorCard).toContainText("orders");

    // Verify Test & discover reports both tables cleanly.
    await connectorCard.getByRole("button", { name: "Test & discover" }).click();
    await expect(page.getByRole("status")).toContainText(
      '"qa_sales" connected — discovered 2 table(s).',
    );
    await assertNoHorizontalOverflow(page);

    // 3. Switch to Query Console and run multi-table JOIN.
    await page.getByRole("button", { name: "Query Console" }).click();
    await expect(page.getByRole("heading", { name: "Read-only SQL Query Console" })).toBeVisible();

    const sqlInput = page.getByLabel("SQL query");
    await sqlInput.fill(
      [
        "SELECT c.city, COUNT(o.order_id) AS orders, SUM(o.amount) AS total_amount",
        "FROM orders o",
        "JOIN customers c ON o.customer_id = c.customer_id",
        "WHERE o.status = 'paid'",
        "GROUP BY c.city",
        "ORDER BY total_amount DESC",
      ].join("\n"),
    );
    await page.getByRole("button", { name: "Run", exact: true }).click();

    const resultTable = page.locator("table");
    await expect(resultTable).toBeVisible();
    await expect(resultTable).toContainText("Jakarta");
    await expect(resultTable).toContainText("990000");
    await expect(resultTable).toContainText("Surabaya");
    await expect(resultTable).toContainText("890000");
    await expect(resultTable).toContainText("Bandung");
    await expect(resultTable).toContainText("120000");
    await assertNoHorizontalOverflow(page);

    // 4. Verify row-cap enforcement & `Truncated at row limit` badge.
    await page.getByLabel("Row limit").selectOption("100");
    await sqlInput.fill("SELECT a.order_id FROM orders a, orders b, orders c");
    await page.getByRole("button", { name: "Run", exact: true }).click();

    await expect(page.getByText("Showing the first 100 rows. More rows exist.")).toBeVisible();
    await expect(page.locator("tbody tr")).toHaveCount(100);

    // 5. Verify fail-closed SQL Guard rejections in UI (AC-7 & AC-13).
    for (const forbiddenSql of [
      "DROP TABLE orders",
      "SELECT 1; SELECT 2",
      "EXPLAIN ANALYZE SELECT COUNT(*) FROM orders",
      "SELEC ??? FROM !!!",
    ]) {
      // Running one statement of several is allowed now, so select everything.
      await sqlInput.fill(forbiddenSql);
      await sqlInput.press("Control+a");
      await page.getByRole("button", { name: "Run selection" }).click();
      await expect(page.getByRole("alert")).toContainText("QUERY_NOT_READ_ONLY");
    }

    expect(pageErrors).toEqual([]);
  });

  test("AC-4 & FR-10a: admin queryable toggle, editor RBAC isolation, Users tab, and sign-out", async ({
    page,
  }) => {
    const pageErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));

    await page.goto(server.baseUrl);
    await page.getByLabel("Email").fill(adminEmail);
    await page.getByLabel("Password").fill(adminPassword);
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Welcome, QA Admin" })).toBeVisible();

    // Provision an editor account using the admin's authenticated session.
    const createUserRes = await page.request.post(`${server.baseUrl}/api/v1/users`, {
      headers: { Origin: server.baseUrl },
      data: {
        email: editorEmail,
        name: "QA Editor",
        password: editorPassword,
        role: "editor",
      },
    });
    expect(createUserRes.status()).toBe(201);

    // Verify Users tab lists both accounts and has no overflow.
    await page.getByRole("button", { name: "Users" }).click();
    await expect(page.getByRole("heading", { name: "Users" })).toBeVisible();
    await expect(page.locator("table")).toContainText(adminEmail);
    await expect(page.locator("table")).toContainText(editorEmail);
    await assertNoHorizontalOverflow(page);

    // Block `orders` table via admin toggle (server-controlled async checkbox).
    await page.getByRole("button", { name: "Connectors" }).click();
    const ordersRow = page.locator("tbody tr", { hasText: "orders" });
    await expect(ordersRow).toContainText("Yes");
    await ordersRow.locator('input[type="checkbox"]').click();
    await expect(ordersRow.locator('input[type="checkbox"]')).not.toBeChecked();
    await expect(ordersRow).toContainText("Blocked");

    // Sign out and sign in as editor.
    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in to Calma" })).toBeVisible();

    await page.getByLabel("Email").fill(editorEmail);
    await page.getByLabel("Password").fill(editorPassword);
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Welcome, QA Editor" })).toBeVisible();

    // Editor must NOT see admin-only Users tab.
    await expect(page.getByRole("button", { name: "Users" })).toHaveCount(0);

    // Editor cannot query blocked `orders` table (403 FORBIDDEN), but can query `customers`.
    await page.getByRole("button", { name: "Query Console" }).click();
    const sqlInput = page.getByLabel("SQL query");
    await sqlInput.fill("SELECT COUNT(*) AS cnt FROM orders");
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.getByRole("alert")).toContainText("FORBIDDEN");

    await sqlInput.fill("SELECT COUNT(*) AS cnt FROM customers");
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.locator("tbody")).toContainText("5");

    // Editor signs out cleanly.
    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in to Calma" })).toBeVisible();

    expect(pageErrors).toEqual([]);
  });

  test("Spec 04 AC-1, AC-2, AC-3, AC-9: schema browser, alias completion, run statement or selection", async ({
    page,
  }) => {
    const pageErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));
    const chunks: string[] = [];
    let queries = 0;
    page.on("request", (request) => {
      if (/QueryConsole-.*\.js/.test(request.url())) chunks.push(request.url());
      if (request.url().endsWith("/api/v1/query/execute")) queries += 1;
    });

    await page.goto(server.baseUrl);
    await page.getByLabel("Email").fill(editorEmail);
    await page.getByLabel("Password").fill(editorPassword);
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Welcome, QA Editor" })).toBeVisible();
    expect(chunks).toEqual([]);
    await page.getByRole("button", { name: "Query Console" }).click();
    const sqlInput = page.getByLabel("SQL query");
    await expect(sqlInput).toBeVisible();
    expect(chunks).toHaveLength(1);

    // AC-1: a click inserts the quoted name; a blocked table offers nothing.
    const schema = page.getByRole("complementary", { name: "Schema" });
    await expect(schema).toContainText("orders");
    await expect(schema).toContainText("not available");
    await expect(schema.getByRole("button", { name: "orders", exact: true })).toHaveCount(0);
    await schema.getByRole("button", { name: "customers", exact: true }).click();
    await expect(sqlInput).toHaveText('"customers"');
    expect(queries).toBe(0);

    const search = schema.getByRole("searchbox");
    await search.fill("tie");
    await expect(schema.getByRole("button", { name: /^tier/ })).toBeVisible();
    await expect(schema.getByRole("button", { name: /^city/ })).toHaveCount(0);
    await search.fill("");

    // AC-2: columns after an alias, with text following the cursor.
    await sqlInput.fill("SELECT o. FROM customers o");
    await sqlInput.press("Home");
    for (let i = 0; i < "SELECT o.".length; i += 1) await sqlInput.press("ArrowRight");
    await sqlInput.press("Control+Space");
    const completions = page.locator(".cm-tooltip-autocomplete");
    await expect(completions).toContainText("customer_id");
    await expect(completions).toContainText("city");
    await sqlInput.press("Escape");

    // AC-3: only the statement at the cursor, or only the selection.
    await sqlInput.fill("SELECT 1 AS one; SELECT ';' AS s -- ; end");
    expect(await sentSql(page, () => sqlInput.press("Control+Enter"))).toBe("SELECT ';' AS s");
    await expect(page.locator("tbody")).toContainText(";");
    await sqlInput.press("Home");
    for (let i = 0; i < "SELECT 1 AS one".length; i += 1) await sqlInput.press("Shift+ArrowRight");
    expect(
      await sentSql(page, () => page.getByRole("button", { name: "Run selection" }).click()),
    ).toBe("SELECT 1 AS one");
    await expect(page.locator("thead")).toContainText("one");

    await assertNoHorizontalOverflow(page);
    expect(pageErrors).toEqual([]);
  });

  test("Spec 04 AC-5, AC-9: the draft survives tabs and reload, not sign-out", async ({ page }) => {
    const sqlInput = await openConsole(page, server.baseUrl, editorEmail, editorPassword);
    await sqlInput.fill("SELECT city FROM customers -- not run");
    await page.getByLabel("Row limit").selectOption("10000");

    await page.getByRole("button", { name: "Connectors" }).click();
    await page.getByRole("button", { name: "Query Console" }).click();
    await expect(sqlInput).toHaveText("SELECT city FROM customers -- not run");

    await page.reload();
    await page.getByRole("button", { name: "Query Console" }).click();
    await expect(sqlInput).toHaveText("SELECT city FROM customers -- not run");
    await expect(page.getByLabel("Row limit")).toHaveValue("10000");

    // Keyboard only: Esc then Tab leaves the editor (WCAG 2.1.2).
    await sqlInput.focus();
    await sqlInput.press("Escape");
    await page.keyboard.press("Tab");
    await expect(sqlInput).not.toBeFocused();

    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in to Calma" })).toBeVisible();
    const again = await openConsole(page, server.baseUrl, editorEmail, editorPassword);
    await expect(page.getByText("Nothing has run yet.")).toBeVisible();
    await expect(again).toHaveText("");
    await expect(page.getByLabel("Row limit")).toHaveValue("1000");
  });

  test("Spec 04 AC-4, AC-6: error position, cancel, network loss and expired session", async ({
    page,
  }) => {
    const sqlInput = await openConsole(page, server.baseUrl, editorEmail, editorPassword);

    // AC-6: the selection starts on line 3 and is wrong on its own second line.
    await sqlInput.fill("SELECT 1;\n\nSELECT *\nFORM customers");
    await sqlInput.press("Control+End");
    await sqlInput.press("Shift+ArrowUp");
    await sqlInput.press("Shift+Home");
    await page.getByRole("button", { name: "Run selection" }).click();
    await expect(page.getByRole("alert")).toContainText("Marked at line 4, column 1.");
    await expect(page.locator(".cm-line").nth(3)).toHaveClass(/cm-errorLine/);
    await sqlInput.press("Control+End");
    await sqlInput.press("x");
    await expect(page.locator(".cm-errorLine")).toHaveCount(0);
    await expect(page.getByRole("alert")).not.toContainText("Marked at");

    // AC-4: the cancelled state shows at once, while the request is still open.
    const pattern = "**/api/v1/query/execute";
    await page.route(pattern, () => {});
    await sqlInput.fill("SELECT 1");
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.getByText(/Running… 00:0/)).toBeVisible();
    await page.getByRole("button", { name: "Cancel" }).click();
    await expect(page.getByText("Calma stopped waiting.")).toBeVisible();
    await page.unroute(pattern);

    await page.getByText("Options").click();
    await page.getByLabel("Timeout (seconds)").selectOption("60");
    const request = page.waitForRequest(pattern);
    await page.getByRole("button", { name: "Run", exact: true }).click();
    expect(((await request).postDataJSON() as { timeoutMs: number }).timeoutMs).toBe(60000);
    await page.getByText("Options").click();

    // EC-9: the byte cap is an error with a way out.
    await page.route(pattern, (route) =>
      route.fulfill({ status: 413, json: { error: { code: "BYTE_LIMIT_EXCEEDED", message: "too large" } } }),
    );
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.getByRole("alert")).toContainText("Select fewer columns");
    await page.unroute(pattern);

    // EC-7: a lost connection offers to run again.
    await page.route(pattern, (route) => route.abort());
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.getByRole("alert")).toContainText("NETWORK_ERROR");
    await page.unroute(pattern);
    await page.getByRole("button", { name: "Run again" }).click();
    await expect(page.locator("tbody")).toContainText("1");

    // A result cut below the chosen limit is blamed on the server, not on it.
    await page.route(pattern, (route) =>
      route.fulfill({
        json: { columns: [{ name: "x", arrowType: "Int64" }], rows: [[1]], rowCount: 1, truncated: true, elapsedMs: 1 },
      }),
    );
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.getByText("A server limit cut this result below the 1,000 you chose.")).toBeVisible();
    await page.unroute(pattern);

    // EC-6: an expired session shows the sign-in screen and keeps the draft.
    await page.route(pattern, (route) =>
      route.fulfill({ status: 401, json: { error: { code: "UNAUTHORIZED", message: "expired" } } }),
    );
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.getByText("Your session expired.")).toBeVisible();
    await page.unroute(pattern);
    await page.getByLabel("Email").fill(editorEmail);
    await page.getByLabel("Password").fill(editorPassword);
    await page.getByRole("button", { name: "Sign in" }).click();
    await page.getByRole("button", { name: "Query Console" }).click();
    await expect(page.getByLabel("SQL query")).toHaveText("SELECT 1");
  });

  test("Spec 04 EC-1, EC-2, EC-5: missing connector, empty catalog, blocked storage", async ({ page }) => {
    const sqlInput = await openConsole(page, server.baseUrl, adminEmail, adminPassword);
    await sqlInput.fill("SELECT 2 AS kept");

    // EC-1 and EC-2: the draft's connector is gone; the other one has no tables.
    await page.route("**/api/v1/connectors", async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as Record<string, unknown>[];
      await route.fulfill({ response, json: body.map((c) => ({ ...c, id: "other", tables: [] })) });
    });
    await page.reload();
    await expect(page.getByRole("heading", { name: "Configured connectors (1)" })).toBeVisible();
    await page.getByRole("button", { name: "Query Console" }).click();
    await expect(page.getByText("is not connected. Choose another connector")).toBeVisible();
    await expect(sqlInput).toHaveText("SELECT 2 AS kept");
    await expect(page.getByRole("button", { name: "Run", exact: true })).toBeDisabled();
    await page.getByLabel("Connector").selectOption("other");
    await expect(sqlInput).toHaveText("SELECT 2 AS kept");
    await expect(page.getByText("No tables discovered yet.")).toBeVisible();

    // EC-5: the console still works when the browser refuses to store.
    await page.addInitScript(() => {
      Storage.prototype.setItem = () => {
        throw new DOMException("full", "QuotaExceededError");
      };
    });
    await page.reload();
    await page.getByRole("button", { name: "Query Console" }).click();
    await expect(page.getByText("Your draft will not be kept")).toBeVisible();
  });

  test("Spec 04 AC-7, AC-8, NFR-4, NFR-7: large result, safe CSV and large catalog", async ({ page }) => {
    const sqlInput = await openConsole(page, server.baseUrl, adminEmail, adminPassword);

    // AC-8
    await sqlInput.fill(
      "SELECT '=1+1' AS t, CONCAT('a,\"b\"', CHR(10), 'c') AS q, CAST(NULL AS VARCHAR) AS n, -5 AS d",
    );
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.locator("tbody tr")).toHaveCount(1);
    const download = page.waitForEvent("download");
    await page.getByRole("button", { name: "Download CSV" }).click();
    const file = await (await download).path();
    expect(fs.readFileSync(file, "utf8")).toBe('t,q,n,d\r\n\'=1+1,"a,""b""\nc",,-5\r\n');
    await page.locator("tbody td").first().press("Enter");
    await expect(page.getByRole("dialog", { name: "Cell value" })).toContainText("=1+1");
    // Over plain HTTP there is no Clipboard API, so the fallback has to work
    // from inside the modal dialog too.
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    await page.evaluate(async () => {
      await navigator.clipboard.writeText("before");
      navigator.clipboard.writeText = () => Promise.reject(new Error("not available"));
    });
    await page.getByRole("button", { name: "Copy value" }).click();
    await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe("=1+1");
    await page.getByRole("button", { name: "Close" }).click();

    // AC-7: 7^6 = 117,649 source rows, 10 columns, limit 50,000.
    await page.getByLabel("Row limit").selectOption("50000");
    const columns = Array.from({ length: 10 }, (_, i) => `a.amount + ${i} AS c${i}`).join(", ");
    await sqlInput.fill(`SELECT ${columns} FROM orders a, orders b, orders c, orders d, orders e, orders f`);
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.getByText("Showing the first 50,000 rows. More rows exist.")).toBeVisible();
    await expect(page.locator("tbody tr")).toHaveCount(100);

    const timed = async (name: string, action: () => Promise<unknown>) => {
      const start = Date.now();
      await action();
      const elapsed = Date.now() - start;
      console.log(`${name}: ${elapsed} ms`);
      return elapsed;
    };
    const paging = await timed("next page", async () => {
      await page.getByRole("button", { name: "Next page" }).click();
      await expect(page.getByText("Rows 101–200 of 50,000")).toBeVisible();
    });
    const sorting = await timed("sort", async () => {
      await page.getByRole("button", { name: /^c0/ }).click();
      await expect(page.getByText("Sorted loaded rows only")).toBeVisible();
      await expect(page.getByText("Rows 1–100 of 50,000")).toBeVisible();
    });
    const typing = await timed("typing 20 characters", async () => {
      await sqlInput.press("Control+End");
      await page.keyboard.type(" -- abcdefghij klmno");
    });
    // Spec 04 budgets hold on a developer machine; shared CI runners get slack.
    const slack = process.env.CI ? 3 : 1;
    expect(paging).toBeLessThan(500 * slack);
    expect(sorting).toBeLessThan(500 * slack);
    expect(typing / 20).toBeLessThan(100 * slack);

    // NFR-7: 500 tables and 5,000 columns.
    const tables = Array.from({ length: 500 }, (_, i) => ({
      id: `t${i}`,
      schemaName: "public",
      name: `table_${i}`,
      tableType: "table",
      isQueryable: true,
      rowCount: null,
      columns: Array.from({ length: 10 }, (_, c) => ({
        name: `column_${c}`,
        dataType: "text",
        nullable: true,
        isPrimaryKey: false,
      })),
    }));
    await page.route("**/api/v1/connectors", async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as { tables: unknown[] }[];
      await route.fulfill({ response, json: body.map((connector) => ({ ...connector, tables })) });
    });
    await page.reload();
    await expect(page.getByRole("heading", { name: "Configured connectors (1)" })).toBeVisible();
    await timed("first open, editor download included", async () => {
      await page.getByRole("button", { name: "Query Console" }).click();
      await expect(page.getByText("500 table(s)")).toBeVisible();
    });
    await page.getByRole("button", { name: "Connectors" }).click();
    // The first visit also downloads the editor; NFR-7 is about the catalog.
    await page.getByRole("button", { name: "Query Console" }).click();
    await expect(page.getByText("500 table(s)")).toBeVisible();
    await page.getByRole("button", { name: "Connectors" }).click();
    const opening = await timed("open schema browser", async () => {
      await page.getByRole("button", { name: "Query Console" }).click();
      await expect(page.getByText("500 table(s)")).toBeVisible();
    });
    expect(opening).toBeLessThan(500 * slack);
  });

  test("FR-11 & NFR-8: Sync Pipelines tab RBAC, hard-delete notice, and structured validation error", async ({
    page,
  }) => {
    const consoleErrors: string[] = [];
    const pageErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));

    const viewerEmail = "qa-viewer@calma.local";
    const viewerPassword = "QaViewerPass!2026";

    await page.goto(server.baseUrl);
    await page.getByLabel("Email").fill(adminEmail);
    await page.getByLabel("Password").fill(adminPassword);
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Welcome, QA Admin" })).toBeVisible();

    // Start collecting console errors after initial unauthenticated `/auth/me`
    // mount check so any unexpected 401/4xx/5xx error after login fails this test.
    page.on("console", (msg) => {
      if (msg.type() === "error") {
        consoleErrors.push(msg.text());
      }
    });

    // Provision a viewer account using the admin's authenticated session.
    const createViewerRes = await page.request.post(`${server.baseUrl}/api/v1/users`, {
      headers: { Origin: server.baseUrl },
      data: {
        email: viewerEmail,
        name: "QA Viewer",
        password: viewerPassword,
        role: "viewer",
      },
    });
    expect(createViewerRes.status()).toBe(201);

    // Admin sees Sync Pipelines tab, renders cleanly at 1280×720 with no overflow.
    await expect(page.getByRole("button", { name: "Sync Pipelines" })).toBeVisible();
    await page.getByRole("button", { name: "Sync Pipelines" }).click();
    await expect(page.getByRole("heading", { name: "Create sync pipeline" })).toBeVisible();
    await expect(page.getByRole("heading", { name: "Sync pipelines (0)" })).toBeVisible();
    await assertNoHorizontalOverflow(page);

    // Incremental mode shows the explicit FR-11 hard-delete limitation notice.
    const modeSelect = page.getByLabel("Mode");
    await expect(modeSelect).toHaveValue("incremental");
    const deleteNotice = page.getByRole("note");
    await expect(deleteNotice).toContainText(/Hard deletes in the source/i);
    await expect(deleteNotice).toContainText(/full_snapshot/i);

    await modeSelect.selectOption("full_snapshot");
    await expect(deleteNotice).toContainText(/EXCHANGE TABLES/i);
    await modeSelect.selectOption("incremental");
    await expect(deleteNotice).toContainText(/Hard deletes in the source/i);

    // Non-integer numeric input must fail visibly instead of silently falling back to defaults.
    await page.getByLabel("Batch size (rows)").fill("10.5");
    await page.getByRole("button", { name: "Create pipeline" }).click();
    const alert = page.getByRole("alert");
    await expect(alert).toBeVisible();
    await expect(alert).toContainText("VALIDATION_ERROR");
    await expect(alert).toContainText(/batchSize must be an integer/i);
    await page.getByLabel("Batch size (rows)").fill("10000");

    // Submitting invalid pipeline input surfaces the structured error alert cleanly.
    await page.getByLabel("Pipeline name").fill("Invalid Pipeline");
    await page.getByLabel("Source PostgreSQL connector").fill("missing-pg");
    await page.getByLabel("Source table").fill("orders; DROP TABLE x");
    await page.getByLabel("Target ClickHouse connector").fill("missing-ch");
    await page.getByLabel("Target table").fill("orders_copy");
    await page.getByLabel("Primary key (comma-separated)").fill("id");
    await page.getByLabel("Cursor column").fill("updated_at");
    await page.getByRole("button", { name: "Create pipeline" }).click();

    await expect(alert).toBeVisible();
    await expect(alert).toContainText("VALIDATION_ERROR");
    await expect(alert).not.toContainText(/batchSize must be an integer/i);
    await assertNoHorizontalOverflow(page);

    // Editor sees Sync Pipelines tab and has zero horizontal overflow.
    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in to Calma" })).toBeVisible();

    await page.getByLabel("Email").fill(editorEmail);
    await page.getByLabel("Password").fill(editorPassword);
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Welcome, QA Editor" })).toBeVisible();

    await expect(page.getByRole("button", { name: "Sync Pipelines" })).toBeVisible();
    await page.getByRole("button", { name: "Sync Pipelines" }).click();
    await expect(page.getByRole("heading", { name: "Create sync pipeline" })).toBeVisible();
    await assertNoHorizontalOverflow(page);

    // Viewer must NOT see Sync Pipelines (or other writer/admin workspace tabs).
    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in to Calma" })).toBeVisible();

    await page.getByLabel("Email").fill(viewerEmail);
    await page.getByLabel("Password").fill(viewerPassword);
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Welcome, QA Viewer" })).toBeVisible();

    await expect(page.getByRole("button", { name: "Dashboards" })).toBeVisible();
    await expect(page.getByRole("button", { name: "BI Studio" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Sync Pipelines" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Connectors" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Query Console" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Users" })).toHaveCount(0);
    await assertNoHorizontalOverflow(page);

    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in to Calma" })).toBeVisible();

    expect(pageErrors).toEqual([]);
    // Allow strictly the single expected HTTP 400 from the intentional invalid-pipeline submit.
    const expected400s = consoleErrors.filter((e) => /\bstatus of 400\b/.test(e));
    const unexpectedConsoleErrors = consoleErrors.filter((e) => !/\bstatus of 400\b/.test(e));
    expect(expected400s).toHaveLength(1);
    expect(unexpectedConsoleErrors).toEqual([]);
  });
});

test.describe.serial("Calma Spec 01B process tracking", () => {
  let server: RunningServer;

  test.beforeAll(async () => {
    server = await startCalmaServer();
  });

  test.afterAll(async () => {
    if (server) {
      await server.stop();
    }
  });

  test("AC-10: activity of a pipeline by keyboard, also after its deletion", async ({ page }) => {
    const pageErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));
    const api = `${server.baseUrl}/api/v1`;
    const headers = { Origin: server.baseUrl };
    const post = async (route: string, data: unknown) => {
      const res = await page.request.post(`${api}${route}`, { headers, data });
      expect(res.ok(), await res.text()).toBe(true);
      return res.json();
    };

    // An editor has two connectors to a port where nothing listens.
    const password = "TrackPass!2026";
    await post("/auth/bootstrap", {
      bootstrapToken: server.bootstrapToken,
      name: "Track Admin",
      email: "track-admin@calma.local",
      password,
    });
    await post("/auth/login", { email: "track-admin@calma.local", password });
    const email = "track-editor@calma.local";
    await post("/users", { email, name: "Track Editor", password, role: "editor" });
    await post("/auth/login", { email, password });
    for (const [name, type] of [
      ["shop", "postgres"],
      ["warehouse", "clickhouse"],
    ]) {
      await post("/connectors", {
        name,
        type,
        host: "127.0.0.1",
        port: 1,
        database: "appdb",
        username: "calma",
        password: "not-used",
      });
    }

    // FR-13: the form offers a description and an owner.
    await page.goto(server.baseUrl);
    await page.getByRole("button", { name: "Sync Pipelines" }).click();
    await page.getByLabel("Pipeline name").fill("orders");
    await page.getByLabel("Source table").fill("orders");
    await page.getByLabel("Target table").fill("orders");
    await page.getByLabel("Description").fill("<b>Orders</b> for finance");
    await page.getByLabel("Owner").selectOption({ label: "Track Admin" });
    await page.getByRole("button", { name: "Create pipeline" }).click();
    await expect(page.getByText("Owner: Track Admin")).toBeVisible();
    // EC-7: text is never read as HTML.
    await expect(page.getByText("<b>Orders</b> for finance")).toBeVisible();

    const [pipeline] = await (await page.request.get(`${api}/sync-pipelines`)).json();
    const edit = await page.request.patch(`${api}/sync-pipelines/${pipeline.id}`, {
      headers,
      data: { batchSize: 5000 },
    });
    expect(edit.ok(), await edit.text()).toBe(true);
    await page.request.post(`${api}/sync-pipelines/${pipeline.id}/run`, { headers });
    await expect
      .poll(
        async () => {
          const runs = await page.request.get(`${api}/activity/runs?status=failed`);
          return (await runs.json()).items.length;
        },
        { timeout: 20_000 },
      )
      .toBe(1);

    const tabTo = async (target: ReturnType<Page["locator"]>) => {
      for (let i = 0; i < 80; i++) {
        if (await target.evaluate((el) => el === document.activeElement)) {
          return;
        }
        await page.keyboard.press("Tab");
      }
      throw new Error("the keyboard does not reach this control");
    };

    // From here on only the keyboard is used.
    const card = page.locator("section", { hasText: "Sync pipelines (1)" });
    await tabTo(card.getByRole("button", { name: "Activity" }));
    await page.keyboard.press("Enter");
    await expect(page.getByRole("heading", { name: "Activity of orders" })).toBeVisible();
    const activity = page.getByRole("region", { name: "Activity of orders" });
    const run = activity.getByRole("listitem");
    await expect(run).toHaveCount(1);
    await expect(run).toContainText("failed");
    await expect(run).toContainText("by Track Editor");
    await tabTo(run.locator("summary"));
    await page.keyboard.press("Enter");
    await expect(run.getByRole("heading", { name: "Error" })).toBeVisible();
    await expect(run.getByText("shop (postgres)")).toBeVisible();
    await expect(run.getByText("warehouse (clickhouse)")).toBeVisible();
    await expect(run.getByText("5000", { exact: true })).toBeVisible();
    await assertNoHorizontalOverflow(page);

    // The filter buttons come before the list, so go backwards.
    const changesButton = activity.getByRole("button", { name: "Changes" });
    for (let i = 0; i < 10; i++) {
      if (await changesButton.evaluate((el) => el === document.activeElement)) {
        break;
      }
      await page.keyboard.press("Shift+Tab");
    }
    await page.keyboard.press("Enter");
    const change = activity.getByRole("listitem").filter({ hasText: "Changed" });
    await expect(change).toHaveCount(1);
    await tabTo(change.locator("summary"));
    await page.keyboard.press("Enter");
    await expect(change.getByRole("row", { name: "Batch size 10000 5000" })).toBeVisible();
    await assertNoHorizontalOverflow(page);

    // After the deletion both the changes and the run remain.
    await tabTo(page.getByRole("button", { name: "Sync Pipelines" }));
    await page.keyboard.press("Enter");
    await tabTo(card.getByRole("button", { name: "Delete" }));
    await page.keyboard.press("Enter");
    await tabTo(card.getByRole("button", { name: "Confirm delete" }));
    await page.keyboard.press("Enter");
    await expect(page.getByText('Deleted sync pipeline "orders".')).toBeVisible();
    await tabTo(page.getByRole("button", { name: "Activity", exact: true }));
    await page.keyboard.press("Enter");
    const all = page.getByRole("region", { name: "Activity" });
    await expect(all.getByRole("listitem")).toHaveCount(1);
    await expect(all.getByRole("listitem")).toContainText("ordersDeletedfailed");
    await tabTo(all.getByRole("button", { name: "Changes" }));
    await page.keyboard.press("Enter");
    const ofPipeline = all.getByRole("listitem").filter({ hasText: "Sync pipeline" });
    await expect(ofPipeline).toHaveCount(3);
    for (const text of await ofPipeline.locator("summary").allTextContents()) {
      expect(text).toMatch(/^ordersDeleted/);
    }

    expect(pageErrors).toEqual([]);
  });

  test("Spec 03 AC-14: a schedule from creation to its failed run", async ({ page }) => {
    const pageErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));
    const api = `${server.baseUrl}/api/v1`;
    const headers = { Origin: server.baseUrl };
    const post = async (route: string, data: unknown) => {
      const res = await page.request.post(`${api}${route}`, { headers, data });
      expect(res.ok(), await res.text()).toBe(true);
      return res.json();
    };

    const postgres = await rejectingPostgres();

    try {
      const email = "track-editor@calma.local";
      await post("/auth/login", { email, password: "TrackPass!2026" });
      const connector = { host: "127.0.0.1", database: "appdb", username: "calma" };
      const source = await post("/connectors", {
        ...connector,
        name: "wrong password",
        type: "postgres",
        port: (postgres.address() as net.AddressInfo).port,
        password: "not-the-password",
      });
      const target = await post("/connectors", {
        ...connector,
        name: "schedule target",
        type: "clickhouse",
        port: 1,
        password: "not-used",
      });
      await post("/sync-pipelines", {
        name: "invoices",
        sourceConnectorId: source.id,
        sourceSchema: "public",
        sourceTable: "invoices",
        targetConnectorId: target.id,
        targetDatabase: "analytics",
        targetTable: "invoices",
        primaryKey: ["id"],
        mode: "full_snapshot",
        schemaPolicy: "pause_and_warn",
      });
      await post("/dbt-projects", {
        name: "finance models",
        sourceMode: "managed_bundle",
        targetConnectorId: target.id,
        targetSchema: "analytics",
      });

      await page.goto(server.baseUrl);
      await page.getByRole("button", { name: "Schedules", exact: true }).click();
      await page.getByLabel("Schedule name").fill("nightly");
      await page.getByLabel("Time zone").fill("Asia/Jakarta");
      await page.getByLabel("Cron expression").fill("0 6 * *");
      await expect(page.getByRole("alert")).toContainText("cron");
      await page.getByLabel("Cron expression").fill("0 6 * * *");
      const upcoming = page.getByRole("table", { name: "Next five times" }).getByRole("row");
      await expect(upcoming).toHaveCount(6);
      await expect(upcoming.nth(1)).toContainText(/ 06:00.* 23:00/);
      await page.getByLabel("invoices").check();
      await page.getByLabel("dbt project").selectOption({ label: "finance models" });
      await page.getByLabel("dbt select (optional)").fill("tag:nightly");
      await page.getByRole("button", { name: "Create schedule" }).click();
      await expect(page.getByText('Created schedule "nightly".')).toBeVisible();

      const card = page.getByRole("listitem", { name: "nightly" });
      await expect(card).toContainText("invoices, dbt build finance models");
      await expect(card).toContainText(/Next run: .* 06:00 \(.* 23:00 UTC\)/);
      await card.getByRole("button", { name: "Pause" }).click();
      await expect(card).toContainText("Next run: none while paused");
      await card.getByRole("button", { name: "Resume" }).click();
      await expect(card).toContainText(/Next run: .* 06:00/);
      await card.getByRole("button", { name: "Edit" }).click();
      await expect(page.getByLabel("invoices")).toBeChecked();
      await expect(page.getByLabel("dbt select (optional)")).toHaveValue("tag:nightly");
      await page.getByLabel("Cron expression").fill("30 7 * * *");
      await page.getByRole("button", { name: "Save changes" }).click();
      await expect(card).toContainText(/Next run: .* 07:30/);
      await assertNoHorizontalOverflow(page);

      await card.getByRole("button", { name: "Run now" }).click();
      await expect(page.getByText('Started schedule "nightly".')).toBeVisible();
      await expect
        .poll(
          async () => {
            const fires = await page.request.get(`${api}/activity/fires`);
            return (await fires.json()).items[0].status;
          },
          { timeout: 20_000 },
        )
        .toBe("failed");
      await card.getByRole("button", { name: "History" }).click();
      const history = page.getByRole("region", { name: "Activity of nightly" });
      const fire = history.locator("details");
      await expect(fire).toHaveCount(1);
      await expect(fire).toContainText("failed");
      await fire.locator("summary").click();
      await expect(fire).toContainText("password authentication failed");
      await assertNoHorizontalOverflow(page);

      // From the fire to its run, and back to the schedule.
      await fire.getByRole("button", { name: "Sync invoices, attempt 1" }).click();
      const run = page
        .getByRole("region", { name: "Activity of invoices while schedule nightly ran" })
        .locator("details");
      await expect(run).toHaveCount(1);
      await expect(run).toContainText("Schedule nightly");
      await run.locator("summary").click();
      await run.getByRole("button", { name: "nightly" }).click();
      await expect(history).toBeVisible();
      await history.getByRole("button", { name: "Changes" }).click();
      await expect(history.locator("details")).toHaveCount(4);

      // The filter of the full list is hidden for one object and must not apply.
      await history.getByRole("button", { name: "Show all activity" }).click();
      const all = page.getByRole("region", { name: "Activity", exact: true });
      await all.getByLabel("Changed object").selectOption({ label: "Connector" });
      await all.getByRole("button", { name: "Runs", exact: true }).click();
      const scheduled = all.locator("details").filter({ hasText: "Schedule nightly" });
      await scheduled.locator("summary").click();
      await scheduled.getByRole("button", { name: "nightly" }).click();
      await history.getByRole("button", { name: "Changes" }).click();
      await expect(history.locator("details")).toHaveCount(4);

      await page.getByRole("button", { name: "Schedules", exact: true }).click();
      await card.getByRole("button", { name: "Delete" }).click();
      await card.getByRole("button", { name: "Confirm delete" }).click();
      await expect(page.getByText('Deleted schedule "nightly".')).toBeVisible();
      await expect(page.getByText("No schedules yet.")).toBeVisible();
      expect(pageErrors).toEqual([]);
    } finally {
      postgres.close();
    }
  });

  test("Spec 03 AC-16: an alert destination from its test to a real alert", async ({ page }) => {
    const pageErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));
    const api = `${server.baseUrl}/api/v1`;
    const headers = { Origin: server.baseUrl };
    const post = async (route: string, data: unknown) => {
      const res = await page.request.post(`${api}${route}`, { headers, data });
      expect(res.ok(), await res.text()).toBe(true);
      return res.json();
    };

    const received: { type: string; data: { scheduleName?: string } }[] = [];
    const receiver = http.createServer((req, res) => {
      let body = "";
      req.on("data", (chunk: Buffer) => (body += chunk.toString()));
      req.on("end", () => {
        received.push(JSON.parse(body));
        res.writeHead(204).end();
      });
    });
    await new Promise<void>((resolve) => receiver.listen(0, "127.0.0.1", resolve));
    const receiverPort = (receiver.address() as net.AddressInfo).port;
    const postgres = await rejectingPostgres();

    try {
      await post("/auth/login", { email: "track-admin@calma.local", password: "TrackPass!2026" });
      await page.goto(server.baseUrl);
      await page.getByRole("button", { name: "Alerts", exact: true }).click();
      await page.getByLabel("Destination name").fill("ops hook");
      await page.getByLabel("URL").fill("https://169.254.169.254/latest");
      await page.getByLabel("Signing secret").fill(Buffer.alloc(32, 7).toString("base64"));
      await page.getByRole("button", { name: "Add destination" }).click();
      await expect(page.getByRole("alert")).toContainText("destination not allowed");
      await page.getByLabel("URL").fill(`http://127.0.0.1:${receiverPort}/hidden-path`);
      await page.getByRole("button", { name: "Add destination" }).click();
      await expect(page.getByText('Added destination "ops hook".')).toBeVisible();

      const card = page.getByRole("listitem", { name: "ops hook" });
      await expect(card).toContainText("Webhook at 127.0.0.1");
      await card.getByRole("button", { name: "Send test" }).click();
      await expect(page.getByText('Sent a test message to "ops hook".')).toBeVisible();
      expect(received.map((message) => message.type)).toEqual(["test"]);

      // Without a URL, an edit keeps the stored one.
      await card.getByRole("button", { name: "Edit" }).click();
      await expect(page.getByLabel("URL")).toHaveValue("");
      await page.getByLabel("Destination name").fill("ops");
      await page.getByRole("button", { name: "Save changes" }).click();
      await expect(page.getByText('Saved destination "ops".')).toBeVisible();

      const connector = { host: "127.0.0.1", database: "appdb", username: "calma" };
      const source = await post("/connectors", {
        ...connector,
        name: "alert source",
        type: "postgres",
        port: (postgres.address() as net.AddressInfo).port,
        password: "not-the-password",
      });
      const target = await post("/connectors", {
        ...connector,
        name: "alert target",
        type: "clickhouse",
        port: 1,
        password: "not-used",
      });
      await post("/sync-pipelines", {
        name: "refunds",
        sourceConnectorId: source.id,
        sourceSchema: "public",
        sourceTable: "refunds",
        targetConnectorId: target.id,
        targetDatabase: "analytics",
        targetTable: "refunds",
        primaryKey: ["id"],
        mode: "full_snapshot",
        schemaPolicy: "pause_and_warn",
      });

      await page.getByRole("button", { name: "Schedules", exact: true }).click();
      await page.getByLabel("Schedule name").fill("refunds nightly");
      await page.getByLabel("refunds", { exact: true }).check();
      await expect(page.getByLabel("Send alerts")).toBeChecked();
      await page.getByLabel(/Also when still running after/).fill("30");
      await page.getByRole("button", { name: "Create schedule" }).click();
      const schedule = page.getByRole("listitem", { name: "refunds nightly" });
      await schedule.getByRole("button", { name: "Edit" }).click();
      await expect(page.getByLabel(/Also when still running after/)).toHaveValue("30");
      await schedule.getByRole("button", { name: "Run now" }).click();
      await expect.poll(() => received.length, { timeout: 20_000 }).toBe(2);
      expect(received[1]).toMatchObject({
        type: "schedule.failed",
        data: { scheduleName: "refunds nightly" },
      });

      await page.getByRole("button", { name: "Alerts", exact: true }).click();
      const deliveries = page.getByRole("table", { name: "Recent deliveries" });
      await expect(async () => {
        await page.getByRole("button", { name: "Refresh" }).click();
        await expect(deliveries.getByRole("row").nth(1)).toContainText(
          /refunds nightly.*Failed.*ops.*sent/,
          { timeout: 500 },
        );
      }).toPass();
      await expect(deliveries.getByRole("row")).toHaveCount(2);
      expect(await page.content()).not.toContain("hidden-path");
      await assertNoHorizontalOverflow(page);

      await page.getByRole("listitem", { name: "ops" }).getByRole("button", { name: "Delete" }).click();
      await page.getByRole("button", { name: "Confirm delete" }).click();
      await expect(page.getByText('Deleted destination "ops".')).toBeVisible();
      await expect(page.getByText("No destinations yet.")).toBeVisible();
      expect(pageErrors).toEqual([]);
    } finally {
      receiver.close();
      postgres.close();
    }
  });

  test("Spec 02 M3a: the lineage map and its impact on a published dashboard", async ({ page }) => {
    const pageErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));
    const api = `${server.baseUrl}/api/v1`;
    const headers = { Origin: server.baseUrl };
    const post = async (route: string, data: unknown) => {
      const res = await page.request.post(`${api}${route}`, { headers, data });
      expect(res.ok(), await res.text()).toBe(true);
      return res.json();
    };
    await post("/auth/login", { email: "track-admin@calma.local", password: "TrackPass!2026" });
    const connector = { host: "127.0.0.1", port: 1, database: "analytics", username: "calma" };
    const source = await post("/connectors", {
      ...connector,
      name: "map source",
      type: "postgres",
      password: "not-used",
    });
    const target = await post("/connectors", {
      ...connector,
      name: "map target",
      type: "clickhouse",
      password: "not-used",
    });
    const mapSync = await post("/sync-pipelines", {
      name: "map sync",
      sourceConnectorId: source.id,
      sourceSchema: "public",
      sourceTable: "map_orders",
      targetConnectorId: target.id,
      targetDatabase: "analytics",
      targetTable: "map_facts",
      primaryKey: ["id"],
      mode: "full_snapshot",
      schemaPolicy: "pause_and_warn",
    });
    const workspace = await (await page.request.get(`${api}/workspace`)).json();
    const create = (assetType: string, assetId: string, payload: unknown) => ({
      assetType,
      assetId,
      action: "create",
      payload,
    });
    const commit = await post("/commits", {
      parentCommitId: workspace.headCommitId,
      message: "map assets",
      mutations: [
        create("dataset", "map-ds", {
          name: "Map dataset",
          connectorId: target.id,
          sql: "SELECT id FROM analytics.map_facts",
        }),
        create("chart", "map-ch", {
          name: "Map chart",
          datasetId: "map-ds",
          chartType: "table",
          metricIds: [],
          dimensionColumns: ["id"],
        }),
        create("dashboard", "map-dash", {
          title: "Map dashboard",
          layout: [{ chartId: "map-ch", x: 0, y: 0, w: 6, h: 4 }],
          filters: [],
        }),
      ],
    });
    await post("/dashboards/map-dash/publish", { commitId: commit.id });

    await page.goto(server.baseUrl);
    await page.getByRole("button", { name: "Lineage", exact: true }).click();
    const map = page.getByRole("group", { name: "Lineage map" });
    await expect(map.getByRole("button", { name: "Map dashboard Dashboard · published" })).toBeVisible();
    await expect(map.locator("path").first()).toBeAttached();

    await map.getByRole("button", { name: "map sync Sync pipeline" }).click();
    const details = page.getByRole("region", { name: "Details of map sync" });
    await expect(details).toContainText("Schedules: none");
    await details.getByRole("button", { name: "Run impact analysis" }).click();
    await expect(details.getByRole("status")).toContainText("affects 1 published dashboard and 3 other");
    const row = details.getByRole("row").filter({ hasText: "Map dashboard" });
    await expect(row).toContainText("critical");
    await expect(row).toContainText(commit.id.slice(0, 8));

    // Refresh updates the open details and drops the older impact result.
    await post("/schedules", {
      name: "map nightly",
      cron: "0 2 * * *",
      timezone: "UTC",
      syncPipelineIds: [mapSync.id],
    });
    await page.getByRole("button", { name: "Refresh" }).click();
    await expect(details).toContainText("Schedules: map nightly");
    await expect(details.getByRole("status")).toHaveCount(0);

    await details.getByRole("button", { name: "Show only connected objects" }).click();
    await expect(map.getByRole("button")).toHaveCount(6);
    await page.getByLabel("Show", { exact: true }).selectOption("upstream");
    await expect(map.getByRole("button")).toHaveCount(2);
    await map.getByRole("button", { name: "map_orders Source table" }).click();
    await expect(page.getByRole("region", { name: "Details of map_orders" })).toContainText(
      "Not in the table list.",
    );
    await assertNoHorizontalOverflow(page);
    await page.getByRole("button", { name: "Show everything" }).click();
    await expect(map.getByRole("button", { name: "Map dataset Dataset" })).toBeVisible();
    await page.screenshot({ path: test.info().outputPath("lineage.png") });
    expect(pageErrors).toEqual([]);
  });

  test("Spec 02 M3b: dbt screen, artifact import, run inspection, and contract check", async ({
    page,
  }) => {
    const pageErrors: string[] = [];
    page.on("pageerror", (error) => pageErrors.push(error.message));
    const login = await page.request.post(`${server.baseUrl}/api/v1/auth/login`, {
      headers: { Origin: server.baseUrl },
      data: { email: "track-admin@calma.local", password: "TrackPass!2026" },
    });
    expect(login.ok(), await login.text()).toBe(true);

    await page.goto(server.baseUrl);
    await page.getByRole("button", { name: "dbt", exact: true }).click();
    const panel = page.getByRole("region", { name: "dbt projects" });
    await expect(panel).toContainText("dbt runtime:");

    // Create a managed_bundle dbt project targeting the existing ClickHouse connector.
    await panel.getByRole("button", { name: "New dbt project" }).click();
    await panel.getByLabel("Name").fill("Shop Transforms");
    await panel.getByLabel("Target connector").selectOption({ label: "map target (clickhouse)" });
    await panel.getByLabel("Target schema").fill("analytics");
    await panel.getByRole("button", { name: "Create project" }).click();
    await expect(panel.getByRole("table", { name: "dbt projects list" })).toContainText(
      "Shop Transforms",
    );

    // Import valid v12 manifest.json and v6 run_results.json (works without Python, FR-8).
    const manifest = JSON.stringify({
      metadata: { dbt_schema_version: "https://schemas.getdbt.com/dbt/manifest/v12.json" },
      sources: {},
      nodes: {
        "model.shop.fct_orders": {
          unique_id: "model.shop.fct_orders",
          resource_type: "model",
          package_name: "shop",
          name: "fct_orders",
          schema: "analytics",
          alias: "fct_orders",
          config: { materialized: "table" },
          columns: {
            order_id: {
              name: "order_id",
              data_type: "Int64",
              constraints: [{ type: "not_null" }, { type: "unique" }],
            },
          },
          compiled_code: "SELECT order_id FROM analytics.raw_orders",
        },
      },
    });
    const runResults = JSON.stringify({
      metadata: { dbt_schema_version: "https://schemas.getdbt.com/dbt/run-results/v6.json" },
      results: [
        {
          unique_id: "model.shop.fct_orders",
          status: "success",
          execution_time: 0.25,
          adapter_response: { rows_affected: 42 },
        },
      ],
    });
    await panel.getByLabel("manifest.json").setInputFiles({
      name: "manifest.json",
      mimeType: "application/json",
      buffer: Buffer.from(manifest),
    });
    await panel.getByLabel("run_results.json (optional)").setInputFiles({
      name: "run_results.json",
      mimeType: "application/json",
      buffer: Buffer.from(runResults),
    });
    await panel.getByRole("button", { name: "Import artifacts" }).click();
    await expect(panel.getByRole("table", { name: "dbt runs" })).toContainText("artifact_import");

    // Inspect the imported run -> shows redacted log output and per-node result.
    await panel.getByRole("table", { name: "dbt runs" }).getByRole("button", { name: "Inspect" }).first().click();
    await expect(panel.getByText("Log output (redacted)")).toBeVisible();
    await expect(panel.getByRole("table", { name: "Run node results" })).toContainText(
      "model.shop.fct_orders",
    );

    // Filter nodes, open model details, verify columns + compiled SQL, trigger real contract check.
    await panel.getByRole("button", { name: "model", exact: true }).click();
    const nodesTable = panel.getByRole("table", { name: "dbt catalog nodes" });
    await nodesTable.getByRole("button", { name: "fct_orders" }).click();
    await expect(panel.getByRole("table", { name: "Node columns" })).toContainText("order_id");
    await expect(panel).toContainText("not_null, unique");
    await expect(panel).toContainText("SELECT order_id FROM analytics.raw_orders");
    await panel.getByRole("button", { name: "Check contract" }).click();
    // Port 1 is unreachable -> Zero Simulation returns an explicit error alert.
    await expect(panel.getByRole("alert")).toBeVisible();
    await assertNoHorizontalOverflow(page);

    // Lineage panel also exposes Check contract for dbt_model nodes.
    await page.getByRole("button", { name: "Lineage", exact: true }).click();
    const map = page.getByRole("group", { name: "Lineage map" });
    await map.getByRole("button", { name: /fct_orders dbt model/ }).click();
    await expect(
      page.getByRole("region", { name: "Details of fct_orders" }).getByRole("button", { name: "Check contract" }),
    ).toBeVisible();

    // Clean up project via inline confirm delete.
    await page.getByRole("button", { name: "dbt", exact: true }).click();
    const projRow = panel.getByRole("table", { name: "dbt projects list" }).getByRole("row").filter({ hasText: "Shop Transforms" });
    await projRow.getByRole("button", { name: "Delete" }).click();
    await projRow.getByRole("button", { name: "Confirm delete" }).click();
    await expect(
      panel.getByRole("table", { name: "dbt projects list" }).getByRole("row").filter({ hasText: "Shop Transforms" }),
    ).toHaveCount(0);
    expect(pageErrors).toEqual([]);
  });
});

test.describe("Calma Spec 04 review fixes", () => {
  let server: RunningServer;
  const admin = { email: "review-admin@calma.local", password: "ReviewPass!2026" };
  const editor = { email: "review-editor@calma.local", password: "ReviewPass!2026" };
  const pattern = "**/api/v1/query/execute";

  test.beforeAll(async ({ browser }) => {
    server = await startCalmaServer();
    const page = await browser.newPage();
    const headers = { Origin: server.baseUrl };
    const post = async (route: string, options: Record<string, unknown>) => {
      const res = await page.request.post(`${server.baseUrl}/api/v1${route}`, { headers, ...options });
      expect(res.ok(), await res.text()).toBe(true);
    };
    await post("/auth/bootstrap", {
      data: { bootstrapToken: server.bootstrapToken, name: "Review Admin", ...admin },
    });
    await post("/auth/login", { data: admin });
    await post("/users", { data: { ...editor, name: "Review Editor", role: "editor" } });
    for (const [name, tableName, csv] of [
      ["qa_big", "BigIds", "id,id_small\n9007199254740993,1\n9007199254740992,2\n"],
      ["qa_other", "things", "thing\nbolt\n"],
    ] as const) {
      await post("/connectors/upload", {
        multipart: { name, tableName, file: { name: "t.csv", mimeType: "text/csv", buffer: Buffer.from(csv) } },
      });
    }
    await page.close();
  });

  test.afterAll(async () => {
    await server?.stop();
  });

  const open = (page: Page, user = admin) => openConsole(page, server.baseUrl, user.email, user.password);
  const runButton = (page: Page) => page.getByRole("button", { name: "Run", exact: true });

  test("review C3: a table with capitals runs when clicked in the schema", async ({ page }) => {
    const sqlInput = await open(page);
    await sqlInput.fill("SELECT * FROM ");
    await sqlInput.press("Control+End");
    await page.getByRole("button", { name: "BigIds", exact: true }).click();
    await expect(sqlInput).toHaveText('SELECT * FROM "bigids"');
    await runButton(page).click();
    await expect(page.locator("tbody tr")).toHaveCount(2);
  });

  test("review C1: integers beyond 2^53 are shown and downloaded exactly", async ({ page }) => {
    const sqlInput = await open(page);
    await sqlInput.fill("SELECT id FROM bigids ORDER BY id_small");
    await runButton(page).click();
    await expect(page.locator("tbody td").first()).toHaveText("9007199254740993");
    const download = page.waitForEvent("download");
    await page.getByRole("button", { name: "Download CSV" }).click();
    const file = await (await download).path();
    expect(fs.readFileSync(file, "utf8")).toBe("id\r\n9007199254740993\r\n9007199254740992\r\n");
    await page.locator("thead").getByRole("button").click();
    await expect(page.locator("tbody td").first()).toHaveText("9007199254740992");
  });

  test("review C5: a double click on Run does not cancel the run", async ({ page }) => {
    const sqlInput = await open(page);
    await page.route(pattern, async (route) => {
      await new Promise((resolve) => setTimeout(resolve, 600));
      await route.continue();
    });
    await sqlInput.fill("SELECT 7 AS once");
    await runButton(page).dblclick();
    await expect(page.locator("tbody")).toContainText("7");
    await expect(page.getByText("Calma stopped waiting.")).toHaveCount(0);
  });

  test("review S1: a new run removes the earlier error mark", async ({ page }) => {
    const sqlInput = await open(page);
    await sqlInput.fill("SELECT 1 2;\nSELECT 2");
    await sqlInput.press("Control+Home");
    await sqlInput.press("Control+Enter");
    await expect(page.locator(".cm-errorLine")).toHaveCount(1);
    await sqlInput.press("Control+End");
    await sqlInput.press("Control+Enter");
    await expect(page.locator("tbody tr")).toHaveCount(1);
    await expect(page.locator(".cm-errorLine")).toHaveCount(0);
  });

  test("review C4: signing out in one tab removes the draft everywhere", async ({ page }) => {
    await open(page);
    const other = await page.context().newPage();
    await other.goto(server.baseUrl);
    await other.getByRole("button", { name: "Query Console" }).click();
    await other.getByLabel("SQL query").fill("SELECT 'secret_in_tab_b'");
    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(other.getByText("You signed out in another tab.")).toBeVisible();
    await expect(other.getByLabel("SQL query")).toHaveCount(0);
    expect(await other.evaluate(() => JSON.stringify(localStorage))).not.toContain("secret_in_tab_b");
  });

  test("review S7: the text of a lost connector moves to the one chosen", async ({ page }) => {
    const sqlInput = await open(page);
    const connector = page.getByLabel("Connector");
    await connector.selectOption({ label: "qa_other (local_file)" });
    await sqlInput.fill("SELECT 'other'");
    await connector.selectOption({ label: "qa_big (local_file)" });
    await sqlInput.fill("SELECT 'lost'");
    await page.route("**/api/v1/connectors", async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as { name: string }[];
      await route.fulfill({ response, json: body.filter((c) => c.name !== "qa_big") });
    });
    await page.reload();
    await page.getByRole("button", { name: "Query Console" }).click();
    await page.getByLabel("Connector").selectOption({ label: "qa_other (local_file)" });
    await expect(sqlInput).toContainText("SELECT 'other'");
    await expect(sqlInput).toContainText("SELECT 'lost'");
  });

  test("review lows: empty statement, unreadable answer and timeout say what happened", async ({ page }) => {
    const sqlInput = await open(page);
    await sqlInput.fill("-- nothing here");
    await sqlInput.press("Control+Enter");
    await expect(page.getByRole("alert")).toContainText("There is no statement to run here.");

    await sqlInput.fill("SELECT 1");
    await page.route(pattern, (route) => route.fulfill({ status: 200, body: "not json" }));
    await runButton(page).click();
    await expect(page.getByRole("alert")).toContainText("UNREADABLE_RESPONSE");
    await page.unroute(pattern);

    await page.route(pattern, (route) =>
      route.fulfill({ status: 408, json: { error: { code: "REQUEST_TIMEOUT", message: "timed out" } } }),
    );
    await runButton(page).click();
    await expect(page.getByRole("button", { name: "Run again" })).toBeVisible();
  });

  test("review C7: an expired session keeps uncommitted BI Studio changes", async ({ page }) => {
    await open(page);
    await page.getByRole("button", { name: "BI Studio" }).click();
    await page.getByRole("button", { name: /^Datasets \(/ }).click();
    await page.getByLabel("New dataset name").fill("Unsaved");
    await page.getByRole("button", { name: "Add dataset" }).click();
    await expect(page.getByTestId("dirty-badge")).toBeVisible();

    await page.getByRole("button", { name: "Query Console" }).click();
    await page.locator(".cm-content").fill("SELECT 1");
    await page.route(pattern, (route) =>
      route.fulfill({ status: 401, json: { error: { code: "UNAUTHORIZED", message: "expired" } } }),
    );
    await runButton(page).click();
    await expect(page.getByRole("alert")).toContainText("Sign in again in a new tab");
    await page.getByRole("button", { name: "BI Studio" }).click();
    await expect(page.getByTestId("dirty-badge")).toBeVisible();
  });

  test("review C9: Ctrl+Enter also runs on a Mac", async ({ page }) => {
    await page.addInitScript(() => Object.defineProperty(navigator, "platform", { get: () => "MacIntel" }));
    const sqlInput = await open(page);
    await sqlInput.fill("SELECT 3");
    for (const key of ["Control+Enter", "Meta+Enter"]) {
      expect(await sentSql(page, () => sqlInput.press(key))).toBe("SELECT 3");
      await expect(runButton(page)).toBeEnabled();
    }
  });

  test("review T4: the running timer is not announced every second", async ({ page }) => {
    const sqlInput = await open(page);
    await page.route(pattern, () => {});
    await sqlInput.fill("SELECT 1");
    await runButton(page).click();
    await expect(page.getByText(/00:0\d/)).toBeVisible();
    await expect(page.getByRole("status").filter({ hasText: /00:0\d/ })).toHaveCount(0);
  });

  test("review lows: menu state, Options, schema search and result names", async ({ page }) => {
    const sqlInput = await open(page);
    const menu = page.getByRole("navigation", { name: "Workspace sections" });
    await expect(menu.getByRole("button", { name: "Query Console" })).toHaveAttribute("aria-current", "page");
    await expect(menu.locator("[aria-current]")).toHaveCount(1);

    await page.getByText("Options").click();
    await page.getByLabel("Timeout (seconds)").press("Escape");
    await expect(page.getByLabel("Timeout (seconds)")).toBeHidden();
    await page.getByText("Options").click();
    await page.getByRole("heading", { name: "Read-only SQL Query Console" }).click();
    await expect(page.getByLabel("Timeout (seconds)")).toBeHidden();

    await page.getByLabel("Search tables and columns").fill("id");
    await expect(page.getByRole("button", { name: "Columns of BigIds" })).toBeDisabled();

    await sqlInput.fill("SELECT id_small FROM bigids");
    await runButton(page).click();
    await expect(page.getByRole("table", { name: /Query result/ })).toBeVisible();
    await page.locator("tbody td").first().press("Enter");
    await page.getByRole("button", { name: "Copy value" }).click();
    await expect(page.getByRole("dialog").getByRole("status")).toHaveText(/Copied|blocked/);
  });

  test("review S5: editor look, example, zero rows, equal column names, restart and users", async ({ page }) => {
    const sqlInput = await open(page);
    await expect(page.locator(".cm-lineNumbers")).toBeVisible();

    await page.getByRole("button", { name: "Use this example" }).click();
    await expect(sqlInput).toContainText('FROM "bigids"');
    // The keyword is highlighted: it does not have the colour of plain text.
    const colour = (text: string) =>
      page.locator(".cm-line span", { hasText: text }).first().evaluate((node) => getComputedStyle(node).color);
    expect(await colour("SELECT")).not.toBe(await page.locator(".cm-content").evaluate((n) => getComputedStyle(n).color));

    await sqlInput.fill("SELECT 1 AS a WHERE false");
    await runButton(page).click();
    await expect(page.getByText("The query ran and returned no rows.")).toBeVisible();

    await page.route(pattern, (route) =>
      route.fulfill({
        json: {
          columns: [
            { name: "x", arrowType: "Int64" },
            { name: "x", arrowType: "Int64" },
          ],
          rows: [[1, 2]],
          rowCount: 1,
          truncated: false,
          elapsedMs: 1,
        },
      }),
    );
    await runButton(page).click();
    await expect(page.locator("tbody td")).toHaveText(["1", "2"]);
    const download = page.waitForEvent("download");
    await page.getByRole("button", { name: "Download CSV" }).click();
    expect(fs.readFileSync(await (await download).path(), "utf8")).toBe("x,x\r\n1,2\r\n");
    await page.unroute(pattern);

    // A selection on one connector must not label the button of the next.
    await sqlInput.press("Control+a");
    await expect(page.getByRole("button", { name: "Run selection" })).toBeVisible();
    await page.getByLabel("Connector").selectOption({ label: "qa_other (local_file)" });
    await expect(runButton(page)).toBeVisible();

    // EC-10: the server goes away during a run.
    await page.route(pattern, (route) => route.abort());
    await sqlInput.fill("SELECT 'kept across restart'");
    await runButton(page).click();
    await expect(page.getByRole("alert")).toContainText("NETWORK_ERROR");
    await page.reload();
    await page.getByRole("button", { name: "Query Console" }).click();
    await expect(sqlInput).toHaveText("SELECT 'kept across restart'");

    // FR-7: drafts are per user.
    await page.getByRole("button", { name: "Sign out" }).click();
    const theirs = await open(page, editor);
    await expect(theirs).toHaveText("");
  });

  test("Spec 04 QC-2: save, reopen without running, history filter, and unsaved draft warning", async ({
    page,
  }) => {
    const sqlInput = await open(page, admin);
    const savedSql = "SELECT 42 AS qc2_answer";
    const otherDraftSql = "SELECT 'keep_me_other'";

    // Ensure qa_big is selected and run one success + one rejected query so filters can distinguish them.
    await page.getByLabel("Connector").selectOption({ label: "qa_big (local_file)" });
    await sqlInput.fill(savedSql);
    await runButton(page).click();
    await expect(page.getByText("Success", { exact: true })).toBeVisible();

    await sqlInput.fill("DROP TABLE bigids");
    await runButton(page).click();
    await expect(page.getByRole("alert")).toContainText("QUERY_NOT_READ_ONLY");

    // Put the SQL back and save via Ctrl+S inside the editor (FR-17).
    await sqlInput.fill(savedSql);
    await sqlInput.press("Control+s");
    const dialog = page.getByRole("dialog", { name: "Save query" });
    await expect(dialog).toBeVisible();
    await dialog.getByLabel("Name").fill("QC2 Answer");
    await dialog.getByLabel("Description (optional)").fill("Smoke check");
    await dialog.getByRole("button", { name: "Save" }).click();
    await expect(dialog).toBeHidden();
    await expect(page.getByRole("status").first()).toContainText("QC2 Answer");

    // Update/rename via Ctrl+S -> v2 (FR-17).
    await sqlInput.press("Control+s");
    await expect(dialog).toBeVisible();
    await dialog.getByLabel("Name").fill("QC2 Answer v2");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(dialog).toBeHidden();
    await expect(page.getByRole("status").first()).toContainText("v2");

    // Save an unsaved draft on qa_big, then switch to qa_other with an empty draft (C2 regression).
    await sqlInput.fill(otherDraftSql);
    await page.getByLabel("Connector").selectOption({ label: "qa_other (local_file)" });
    await sqlInput.fill("");

    let executed = 0;
    page.on("request", (req) => {
      if (req.url().endsWith("/api/v1/query/execute")) executed++;
    });

    // History drawer: filter by status=rejected, then status=success; Escape closes and returns focus (S4).
    const historyBtn = page.getByRole("button", { name: "History" });
    await historyBtn.click();
    const hist = page.getByRole("complementary", { name: "Query history" });
    await expect(hist).toContainText(savedSql);
    await hist.getByLabel("Filter history by status").selectOption("rejected");
    await expect(hist).toContainText("DROP TABLE bigids");
    await expect(hist).not.toContainText(savedSql);
    await hist.getByLabel("Filter history by status").selectOption("success");
    await expect(hist).toContainText(savedSql);

    // Cross-connector draft protection (C2): clicking qa_big entry while on empty qa_other warns!
    await hist.getByRole("button", { name: new RegExp(savedSql) }).first().click();
    await expect(hist.getByRole("alert")).toContainText("Replace your current draft");
    await hist.getByRole("button", { name: "Keep draft" }).click();
    await hist.press("Escape");
    await expect(historyBtn).toBeFocused();

    // Open Saved queries drawer, reopen saved query without executing, confirm replace (FR-15, NFR-1).
    await page.getByRole("button", { name: "Saved queries" }).click();
    const saved = page.getByRole("complementary", { name: "Saved queries" });
    await expect(saved).toContainText("QC2 Answer v2");
    await saved.getByRole("button", { name: "Open" }).first().click();
    await expect(saved.getByRole("alert")).toContainText("Replace your current draft");
    await saved.getByRole("button", { name: "Replace draft" }).click();
    await expect(sqlInput).toHaveText(savedSql);
    expect(executed).toBe(0);

    // Reopen Saved queries drawer and delete cleanly.
    await page.getByRole("button", { name: "Saved queries" }).click();
    await expect(saved).toContainText("QC2 Answer v2");
    await saved.getByRole("button", { name: "Delete" }).first().click();
    await saved.getByRole("button", { name: "Confirm delete" }).click();
    await expect(saved).toContainText("No saved queries yet");
    await assertNoHorizontalOverflow(page);
  });
});
