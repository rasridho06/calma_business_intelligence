import { spawn } from "node:child_process";
import type { ChildProcess } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DEFAULT_CALMA_BIN = path.resolve(__dirname, "../../target/debug/calma");

const ORDERS_CSV = [
  "order_id,city,order_date,amount,status",
  "101,Jakarta,2026-12-01,250,paid",
  "102,Bandung,2026-12-02,150,paid",
  "103,Jakarta,2026-12-05,400,paid",
  "104,Surabaya,2026-12-06,200,paid",
  "",
].join("\n");
// Sum of amount across all rows = 250 + 150 + 400 + 200 = 1,000.

interface RunningServer {
  baseUrl: string;
  bootstrapToken: string;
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

async function startCalmaServer(): Promise<RunningServer> {
  const calmaBin = process.env.CALMA_BIN ?? DEFAULT_CALMA_BIN;
  if (!fs.existsSync(calmaBin)) {
    throw new Error(
      `Calma binary not found at ${calmaBin}. Build it first with: cargo build -p calma-cli`,
    );
  }

  const rootDir = fs.mkdtempSync(path.join(os.tmpdir(), "calma-m4-e2e-"));
  const dataDir = path.join(rootDir, "data");
  const samplesDir = path.join(rootDir, "samples");
  fs.mkdirSync(dataDir, { recursive: true });
  fs.mkdirSync(samplesDir, { recursive: true });
  fs.writeFileSync(path.join(samplesDir, "orders.csv"), ORDERS_CSV, "utf8");

  const port = await allocateFreePort();
  const baseUrl = `http://127.0.0.1:${port}`;

  const child = spawn(calmaBin, ["serve", "--port", String(port)], {
    env: {
      ...process.env,
      CALMA_DATA_DIR: dataDir,
      CALMA_ENV: "development",
      CALMA_LOG: "info",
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

  return { baseUrl, bootstrapToken, samplesDir, child, stop };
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

async function signIn(page: Page, baseUrl: string, email: string, password: string): Promise<void> {
  const signInHeading = page.getByRole("heading", { name: "Sign in to Calma" });
  if (!(await signInHeading.isVisible().catch(() => false))) {
    await page.goto(baseUrl);
  }
  await page.getByLabel("Email").fill(email);
  await page.getByLabel("Password").fill(password);
  await page.getByRole("button", { name: "Sign in" }).click();
}

test.describe.serial("Calma Spec 01 M4 BI Studio & VCS E2E", () => {
  let server: RunningServer;
  const adminEmail = "m4-admin@calma.local";
  const adminPassword = "M4AdminPass!2026";
  const editorEmail = "m4-editor@calma.local";
  const editorPassword = "M4EditorPass!2026";
  const viewerEmail = "m4-viewer@calma.local";
  const viewerPassword = "M4ViewerPass!2026";

  test.beforeAll(async () => {
    server = await startCalmaServer();
  });

  test.afterAll(async () => {
    if (server) {
      await server.stop();
    }
  });

  test("AC-10 & AC-11: BI Studio authoring, commit C1, 3 draft edits, Undo/Redo, and publish", async ({
    page,
  }) => {
    const pageErrors: string[] = [];
    const consoleErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));

    // Bootstrap admin and provision editor + viewer accounts via API.
    await page.goto(server.baseUrl);
    await page.getByRole("button", { name: "First-run admin bootstrap" }).click();
    await page.getByLabel("Bootstrap token").fill(server.bootstrapToken);
    await page.getByLabel("Display name").fill("M4 Admin");
    await page.getByLabel("Email").fill(adminEmail);
    await page.getByLabel("Password").fill(adminPassword);
    await page.getByRole("button", { name: "Create the administrator" }).click();
    await expect(page.getByRole("heading", { name: "Welcome, M4 Admin" })).toBeVisible();

    page.on("console", (msg) => {
      if (msg.type() === "error") {
        consoleErrors.push(msg.text());
      }
    });

    for (const account of [
      { email: editorEmail, name: "M4 Editor", password: editorPassword, role: "editor" },
      { email: viewerEmail, name: "M4 Viewer", password: viewerPassword, role: "viewer" },
    ]) {
      const res = await page.request.post(`${server.baseUrl}/api/v1/users`, {
        headers: { Origin: server.baseUrl },
        data: account,
      });
      expect(res.status()).toBe(201);
    }

    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in to Calma" })).toBeVisible();

    // Sign in as editor and upload orders.csv.
    await signIn(page, server.baseUrl, editorEmail, editorPassword);
    await expect(page.getByRole("heading", { name: "Welcome, M4 Editor" })).toBeVisible();

    const uploadSection = page.locator("section", { hasText: "Upload CSV / Parquet dataset" });
    await uploadSection.getByLabel("Connector name").fill("m4_sales");
    await uploadSection.getByLabel("Table name (SQL identifier)").fill("orders");
    await uploadSection
      .getByLabel("File (.csv or .parquet)")
      .setInputFiles(path.join(server.samplesDir, "orders.csv"));
    await uploadSection.getByRole("button", { name: "Upload file" }).click();
    await expect(page.getByRole("status")).toContainText('Uploaded table to "m4_sales"');

    // Open BI Studio.
    await page.getByRole("button", { name: "BI Studio" }).click();
    await expect(page.getByTestId("commit-count-badge")).toHaveText("0 commits");
    await assertNoHorizontalOverflow(page);

    // 1. Create Dataset "Orders".
    await page.getByRole("button", { name: /^Datasets \(/ }).click();
    await page.getByLabel("New dataset name").fill("Orders");
    await page.getByLabel("New dataset SQL").fill("SELECT * FROM orders");
    await page.getByRole("button", { name: "Add dataset" }).click();
    await expect(page.getByText("dataset:orders")).toBeVisible();

    // 2. Create Metric "GMV" = SUM(amount).
    await page.getByRole("button", { name: /^Metrics \(/ }).click();
    await page.getByLabel("New metric name").fill("GMV");
    await page.getByLabel("New metric expression").fill("SUM(amount)");
    await page.getByRole("button", { name: "Add metric" }).click();
    await expect(page.getByText("metric:gmv")).toBeVisible();

    // 3. Create Chart A (bar by city) and Chart B (kpi).
    await page.getByRole("button", { name: /^Charts \(/ }).click();
    await page.getByLabel("New chart name").fill("Chart A");
    await page.getByLabel("New chart type").selectOption("bar");
    await page.getByRole("button", { name: "Add chart" }).click();
    await expect(page.getByText("chart:chart-a")).toBeVisible();
    await page.getByLabel("Dimensions (comma-separated)").fill("city");

    await page.getByLabel("New chart name").fill("Chart B");
    await page.getByLabel("New chart type").selectOption("kpi");
    await page.getByRole("button", { name: "Add chart" }).click();
    await expect(page.getByText("chart:chart-b")).toBeVisible();

    // 4. Create Dashboard "Sales" and attach Chart A + Chart B.
    await page.getByRole("button", { name: /^Dashboards \(/ }).click();
    await page.getByLabel("New dashboard title").fill("Sales");
    await page.getByRole("button", { name: "Add dashboard" }).click();
    await expect(page.getByText("dashboard:sales")).toBeVisible();

    await page.getByLabel("Chart to add").selectOption("chart-a");
    await page.getByRole("button", { name: "Add to layout" }).click();
    await page.getByLabel("Chart to add").selectOption("chart-b");
    await page.getByRole("button", { name: "Add to layout" }).click();
    await expect(page.getByTestId("studio-widget-chart-a")).toBeVisible();
    await expect(page.getByTestId("studio-widget-chart-b")).toBeVisible();
    await assertNoHorizontalOverflow(page);

    // Commit C1 via Commit modal.
    await page.getByRole("button", { name: "Commit changes…" }).click();
    const modal = page.getByRole("dialog");
    await expect(modal).toBeVisible();
    await modal.getByLabel("Commit message").fill("C1: initial Sales dashboard");
    await modal.getByRole("button", { name: "Commit changes" }).click();
    await expect(modal).toHaveCount(0);
    await expect(page.getByTestId("commit-count-badge")).toHaveText("1 commit");
    await expect(page.getByTestId("dirty-badge")).toHaveCount(0);

    // AC-11: Perform 3 draft edits on Sales:
    //   Edit 1: move Chart A (x: 0 -> 2)
    //   Edit 2: resize Chart B width (6 -> 12)
    //   Edit 3: delete Chart B
    await page.getByLabel("Chart A X").fill("2");
    await page.getByLabel("Chart B width").fill("12");
    await page.getByRole("button", { name: "Remove Chart B" }).click();
    await expect(page.getByTestId("studio-widget-chart-b")).toHaveCount(0);

    // Press Ctrl+Z twice -> Chart B reappears at pre-resize width 6.
    await page.keyboard.press("Control+z");
    await expect(page.getByTestId("studio-widget-chart-b")).toBeVisible();
    await expect(page.getByLabel("Chart B width")).toHaveValue("12");

    await page.keyboard.press("Control+z");
    await expect(page.getByTestId("studio-widget-chart-b")).toBeVisible();
    await expect(page.getByLabel("Chart B width")).toHaveValue("6");

    // Press Ctrl+Y once -> Chart B width becomes 12, commit count STILL 1.
    await page.keyboard.press("Control+y");
    await expect(page.getByLabel("Chart B width")).toHaveValue("12");
    await expect(page.getByTestId("commit-count-badge")).toHaveText("1 commit");

    // Switching App tabs keeps drafts + Undo stack (OS-13); the hidden panel ignores Ctrl+Z.
    await page.getByRole("button", { name: "Connectors" }).click();
    await page.keyboard.press("Control+z");
    await page.getByRole("button", { name: "BI Studio" }).click();
    await expect(page.getByTestId("dirty-badge")).toBeVisible();
    await expect(page.getByLabel("Chart B width")).toHaveValue("12");

    // Publish / Unpublish / Rollback reload HEAD, so they are blocked while drafts exist.
    await expect(page.getByRole("button", { name: "Publish" })).toBeDisabled();
    await page.getByRole("button", { name: "History & VCS" }).click();
    await expect(page.getByLabel("Rollback target commit")).not.toHaveValue("");
    await expect(
      page.getByText("Commit or discard your uncommitted drafts before rolling back"),
    ).toBeVisible();
    await expect(page.getByRole("button", { name: "Full workspace rollback" })).toBeDisabled();
    // Refresh also reloads HEAD (wiping drafts + undo stack), so it is blocked too.
    await expect(
      page.getByText("Commit or discard your uncommitted drafts before refreshing"),
    ).toBeVisible();
    await expect(page.getByRole("button", { name: "Refresh", exact: true })).toBeDisabled();
    await page.getByRole("button", { name: /^Dashboards \(/ }).click();

    // Undo stack survived the tab switch: Ctrl+Z returns to width 6.
    await page.keyboard.press("Control+z");
    await expect(page.getByLabel("Chart B width")).toHaveValue("6");

    // Discard draft edits and publish Sales pinned at C1.
    await page.getByRole("button", { name: "Discard drafts" }).click();
    await expect(page.getByTestId("dirty-badge")).toHaveCount(0);
    await expect(page.getByLabel("Chart B width")).toHaveValue("6");
    await page.getByRole("button", { name: "History & VCS" }).click();
    await expect(page.getByRole("button", { name: "Refresh", exact: true })).toBeEnabled();
    await expect(
      page.getByText("Commit or discard your uncommitted drafts before refreshing"),
    ).toHaveCount(0);
    await page.getByRole("button", { name: /^Dashboards \(/ }).click();

    // FR-16 coalescing: typing "10" keystroke-by-keystroke is ONE undo step.
    const widthInput = page.getByLabel("Chart B width");
    await widthInput.selectText();
    await widthInput.pressSequentially("10");
    await expect(widthInput).toHaveValue("10");
    await page.keyboard.press("Control+z");
    await expect(widthInput).toHaveValue("6");
    await expect(page.getByTestId("dirty-badge")).toHaveCount(0);

    await page.getByRole("button", { name: "Publish" }).click();
    await expect(page.getByRole("status")).toContainText('Published dashboard "Sales"');
    await expect(page.getByTestId("commit-count-badge")).toHaveText("1 commit");
    await assertNoHorizontalOverflow(page);

    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
  });

  test("AC-4 & AC-10: viewer sees published Sales with ECharts & KPI isolated from HEAD rename", async ({
    page,
  }) => {
    const pageErrors: string[] = [];
    const consoleErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));

    // Viewer signs in first and verifies Dashboards tab + rendered charts.
    await signIn(page, server.baseUrl, viewerEmail, viewerPassword);
    await expect(page.getByRole("heading", { name: "Welcome, M4 Viewer" })).toBeVisible();

    page.on("console", (msg) => {
      if (msg.type() === "error") {
        consoleErrors.push(msg.text());
      }
    });

    await expect(page.getByRole("button", { name: "Dashboards" })).toBeVisible();
    await expect(page.getByRole("button", { name: "BI Studio" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Connectors" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Query Console" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Sync Pipelines" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Users" })).toHaveCount(0);

    await expect(page.getByTestId("published-dashboard-title")).toHaveText("Sales");
    const chartAWidget = page.getByTestId("published-widget-chart-a");
    await expect(chartAWidget.locator("canvas")).toBeVisible();
    const chartBWidget = page.getByTestId("published-widget-chart-b");
    await expect(chartBWidget.getByTestId("kpi-value")).toHaveText("1,000");
    await assertNoHorizontalOverflow(page);

    // Reloading chart data must re-render the canvas into the live container
    // (regression: the ECharts instance stayed bound to the unmounted div).
    const chartAReloaded = page.waitForResponse(
      (res) => res.url().includes("/charts/chart-a/data") && res.ok(),
    );
    await page.getByRole("button", { name: "Refresh" }).click();
    await chartAReloaded;
    await expect(chartAWidget.getByText("Loading chart data…")).toHaveCount(0);
    await expect(chartAWidget.locator("canvas")).toHaveCount(1);
    await expect(chartAWidget.locator("canvas")).toBeVisible();

    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in to Calma" })).toBeVisible();

    // Editor renames Sales -> Sales WIP and commits C2 WITHOUT publishing.
    await signIn(page, server.baseUrl, editorEmail, editorPassword);
    await expect(page.getByRole("heading", { name: "Welcome, M4 Editor" })).toBeVisible();
    await page.getByRole("button", { name: "BI Studio" }).click();
    await page.getByLabel("Dashboard title", { exact: true }).fill("Sales WIP");
    await page.getByRole("button", { name: "Commit changes…" }).click();
    const modal = page.getByRole("dialog");
    await modal.getByLabel("Commit message").fill("C2: rename dashboard to Sales WIP");
    await modal.getByRole("button", { name: "Commit changes" }).click();
    await expect(modal).toHaveCount(0);
    await expect(page.getByTestId("commit-count-badge")).toHaveText("2 commits");
    await expect(page.getByLabel("Dashboard title", { exact: true })).toHaveValue("Sales WIP");

    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in to Calma" })).toBeVisible();

    // Viewer signs back in -> still sees pinned "Sales", NOT "Sales WIP".
    await signIn(page, server.baseUrl, viewerEmail, viewerPassword);
    await expect(page.getByRole("heading", { name: "Welcome, M4 Viewer" })).toBeVisible();
    await expect(page.getByTestId("published-dashboard-title")).toHaveText("Sales");
    await expect(page.getByText("Sales WIP")).toHaveCount(0);
    await page.reload();
    await expect(page.getByTestId("published-dashboard-title")).toHaveText("Sales");
    await assertNoHorizontalOverflow(page);

    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
  });

  test("AC-12: VCS drawer structural diff, field blame, and partial rollback to C3", async ({
    page,
  }) => {
    const pageErrors: string[] = [];
    const consoleErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(err.message));

    await signIn(page, server.baseUrl, editorEmail, editorPassword);
    await expect(page.getByRole("heading", { name: "Welcome, M4 Editor" })).toBeVisible();

    page.on("console", (msg) => {
      if (msg.type() === "error") {
        consoleErrors.push(msg.text());
      }
    });

    await page.getByRole("button", { name: "BI Studio" }).click();
    await page.getByRole("button", { name: "History & VCS" }).click();
    await expect(page.getByRole("heading", { name: "Commit history (2)" })).toBeVisible();
    await assertNoHorizontalOverflow(page);

    // Structural diff C1 -> C2 (defaults select previous -> HEAD).
    await page.getByRole("button", { name: "Compare commits" }).click();
    // `last()`: the BI Studio section around the drawer also has this text.
    const diffSection = page.locator("section", { hasText: "Structural diff" }).last();
    await expect(diffSection.getByRole("cell", { name: "/title", exact: true })).toBeVisible();
    await expect(diffSection.getByRole("cell", { name: "Sales", exact: true })).toBeVisible();
    await expect(diffSection.getByRole("cell", { name: "Sales WIP", exact: true })).toBeVisible();

    // Field blame on dashboard:sales.
    await page.getByLabel("Blame asset").selectOption("dashboard:sales");
    await page.getByRole("button", { name: "Inspect blame" }).click();
    const blameSection = page.locator("section", { hasText: "Field blame" }).last();
    const titleBlame = blameSection.getByRole("row").filter({
      has: page.getByRole("cell", { name: "/title", exact: true }),
    });
    await expect(titleBlame).toContainText("C2: rename dashboard to Sales WIP");

    // Partial rollback of dashboard:sales back to C1 -> creates immutable C3.
    await page.getByRole("checkbox", { name: "dashboard:sales" }).check();
    await page
      .getByPlaceholder("Restore previous version…")
      .fill("C3: restore Sales title");
    await page
      .getByRole("button", { name: "Partial rollback (selected assets)" })
      .click();

    await expect(page.getByRole("status")).toContainText("C3: restore Sales title");
    await expect(page.getByRole("heading", { name: "Commit history (3)" })).toBeVisible();
    await expect(page.getByText("C1: initial Sales dashboard").first()).toBeVisible();
    await expect(page.getByText("C2: rename dashboard to Sales WIP").first()).toBeVisible();
    await expect(page.getByText("C3: restore Sales title").first()).toBeVisible();
    await assertNoHorizontalOverflow(page);

    // Dashboard title in Dashboards sub-tab is restored to "Sales".
    await page.getByRole("button", { name: /^Dashboards \(/ }).click();
    await expect(page.getByLabel("Dashboard title", { exact: true })).toHaveValue("Sales");

    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
  });

  test("C2: commit of a chart whose echartsOptions carries HTML is rejected", async ({
    page,
  }) => {
    await signIn(page, server.baseUrl, editorEmail, editorPassword);
    await expect(page.getByRole("heading", { name: "Welcome, M4 Editor" })).toBeVisible();

    const wsRes = await page.request.get(`${server.baseUrl}/api/v1/workspace?mode=head`);
    expect(wsRes.status()).toBe(200);
    const ws = (await wsRes.json()) as {
      headCommitId: string;
      charts: { id: string; blobHash: string; definition: Record<string, unknown> }[];
    };
    const chartA = ws.charts.find((c) => c.id === "chart-a");
    expect(chartA).toBeDefined();

    const commitRes = await page.request.post(`${server.baseUrl}/api/v1/commits`, {
      headers: { Origin: server.baseUrl },
      data: {
        parentCommitId: ws.headCommitId,
        message: "XSS attempt via echartsOptions",
        mutations: [
          {
            assetType: "chart",
            assetId: "chart-a",
            action: "update",
            baseBlobHash: chartA!.blobHash,
            payload: {
              ...chartA!.definition,
              echartsOptions: {
                tooltip: { formatter: '<img src=x onerror="window.__calmaXss=1">' },
              },
            },
          },
        ],
      },
    });
    expect(commitRes.status(), await commitRes.text()).toBe(400);
    const body = (await commitRes.json()) as { error: { code: string; message: string } };
    expect(body.error.code).toBe("VALIDATION_ERROR");
    expect(body.error.message).toContain("echartsOptions");

    // HEAD is unchanged: the stored chart has no HTML payload.
    const after = (await (
      await page.request.get(`${server.baseUrl}/api/v1/workspace?mode=head`)
    ).json()) as typeof ws;
    expect(after.headCommitId).toBe(ws.headCommitId);
    expect(JSON.stringify(after.charts)).not.toContain("onerror");
  });

  test("Chart dimensions accept several columns typed key by key", async ({ page }) => {
    await signIn(page, server.baseUrl, editorEmail, editorPassword);
    await page.getByRole("button", { name: "BI Studio" }).click();
    await page.getByRole("button", { name: /^Charts \(/ }).click();
    await page.getByRole("button", { name: /^Chart A/ }).click();

    // Must be real keystrokes: `fill()` sets the whole value at once and hid the
    // bug where the comma was swallowed ("city,status" became "citystatus").
    const dimensions = page.getByLabel("Dimensions (comma-separated)");
    await expect(dimensions).toHaveValue("city");
    await dimensions.press("End");
    await dimensions.pressSequentially(", status");
    await expect(dimensions).toHaveValue("city, status");

    // The field follows changes made outside it: discard, and switching charts.
    await page.getByRole("button", { name: "Discard drafts" }).click();
    await expect(dimensions).toHaveValue("city");
    await dimensions.press("End");
    await dimensions.pressSequentially(",");
    await expect(page.getByTestId("dirty-badge")).toHaveCount(0);
    await page.getByRole("button", { name: /^Chart B/ }).click();
    await expect(dimensions).toHaveValue("");
    await page.getByRole("button", { name: /^Chart A/ }).click();
    await expect(dimensions).toHaveValue("city");

    await dimensions.press("End");
    await dimensions.pressSequentially(",status");
    await page.getByRole("button", { name: "Commit changes…" }).click();
    const modal = page.getByRole("dialog");
    await modal.getByLabel("Commit message").fill("C4: group Chart A by city and status");
    await modal.getByRole("button", { name: "Commit changes" }).click();
    await expect(modal).toHaveCount(0);

    const ws = (await (
      await page.request.get(`${server.baseUrl}/api/v1/workspace?mode=head`)
    ).json()) as { charts: { id: string; definition: { dimensionColumns: string[] } }[] };
    expect(ws.charts.find((c) => c.id === "chart-a")?.definition.dimensionColumns).toEqual([
      "city",
      "status",
    ]);
  });
});
