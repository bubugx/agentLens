import { test, expect } from "@playwright/test";
test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("agentlens.locale", "en-US"));
});

test("trace viewer shows the call tree, highlights the slowest step and loops", async ({
  page,
}) => {
  await page.goto("http://127.0.0.1:1421");
  await page
    .getByRole("navigation", { name: "Main navigation" })
    .getByRole("button", { name: "Traces", exact: true })
    .click();
  await expect(page.getByRole("heading", { name: "Traces", exact: true })).toBeVisible();
  const list = page.getByRole("region", { name: "Traceable sessions" });
  await expect(list.getByRole("button")).toHaveCount(8);
  const tree = page.getByRole("tree", { name: "Call tree" });
  await expect(tree.getByRole("treeitem")).toHaveCount(17);
  await expect(tree.locator(".trace-row.slowest")).toHaveCount(1);
  await expect(tree.locator(".trace-row.slowest")).toContainText("Task");
  await expect(tree.locator(".trace-row.looping")).toHaveCount(3);
  await expect(
    page.getByRole("button", { name: "Bash repeated 3× with similar input" }),
  ).toBeVisible();
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
  ).toBeTruthy();
  await page.screenshot({ path: "artifacts/screenshots/traces.png", animations: "disabled" });

  await tree.getByRole("button", { name: "Collapse Task" }).click();
  await expect(tree.getByRole("treeitem")).toHaveCount(13);
  await tree.getByRole("button", { name: "Expand Task" }).click();
  await tree.getByRole("button", { name: "Collapse Turn 1" }).click();
  await expect(tree.getByRole("treeitem")).toHaveCount(6);
  await page.getByRole("button", { name: "Show slowest step" }).click();
  await expect(tree.getByRole("treeitem")).toHaveCount(17);
  await expect(tree.locator(".trace-row.focused")).toContainText("Task");

  for (const index of [1, 5, 6]) {
    await list.getByRole("button").nth(index).click();
    await expect(list.locator(".trace-session.active")).toHaveCount(1);
  }
  await list.getByRole("button").filter({ hasText: "Codex" }).first().click();
  await expect(tree.locator(".trace-row.mcp")).toContainText("node_repl.js");
  await expect(tree.locator(".trace-row.unpaired")).toContainText("No result recorded");
});

test("sessions link into their trace and Chinese labels render", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("agentlens.locale", "zh-CN"));
  await page.goto("http://127.0.0.1:1421");
  await page
    .getByRole("navigation", { name: "主导航" })
    .getByRole("button", { name: "会话记录", exact: true })
    .click();
  await page.getByRole("button", { name: "查看会话 codex-session-002 的执行轨迹" }).click();
  await expect(page.getByRole("heading", { name: "执行轨迹", exact: true })).toBeVisible();
  await expect(page.locator(".trace-session.active")).toContainText("codex-session-002");
  await expect(page.getByRole("tree", { name: "调用树" })).toContainText("第 1 轮");
  await page.screenshot({ path: "artifacts/screenshots/traces-zh.png", animations: "disabled" });
});

test("scan updates reload the selected trace and ignore older responses", async ({ page }) => {
  await page.addInitScript(() => {
    (window as any).__traceTest = { revision: 0, calls: 0 };
  });
  await page.route("**/src/lib/client.ts", async (route) => {
    const response = await route.fetch();
    const body = await response.text();
    const list = "export async function listTrajectories() {";
    const get = "export async function getTrajectory(sessionId) {";
    expect(body).toContain(list);
    expect(body).toContain(get);
    await route.fulfill({
      response,
      body: body
        .replace(
          list,
          `${list}
        window.__emitTraceScan = (revision) => {
          window.__traceTest.revision = revision;
          preview.scannedAt += 1;
          callbacks.forEach(callback => callback({...preview}));
        };
      `,
        )
        .replace(
          get,
          `${get}
        const state = window.__traceTest;
        state.calls += 1;
        const revision = state.revision;
        const result = demoTrajectory(preview.sessions, sessionId);
        result.nodes.find(node => node.kind === "tool").name = "Revision " + revision;
        if (revision === 2) await new Promise(resolve => { window.__releaseOldTrace = resolve; });
        (state.completed ??= []).push(revision);
        return result;
      `,
        ),
    });
  });
  await page.goto("http://127.0.0.1:1421");
  await page
    .getByRole("navigation", { name: "Main navigation" })
    .getByRole("button", { name: "Traces", exact: true })
    .click();
  const tree = page.getByRole("tree", { name: "Call tree" });
  await expect(tree).toContainText("Revision 0");
  const selected = await page.locator(".trace-session.active").textContent();
  await page.evaluate(() => (window as any).__emitTraceScan(1));
  await expect(tree).toContainText("Revision 1");
  await expect(page.locator(".trace-session.active")).toHaveText(selected!);
  await page.evaluate(() => (window as any).__emitTraceScan(2));
  await page.waitForFunction(() => typeof (window as any).__releaseOldTrace === "function");
  await page.evaluate(() => (window as any).__emitTraceScan(3));
  await expect(tree).toContainText("Revision 3");
  await page.evaluate(() => (window as any).__releaseOldTrace());
  await expect.poll(() => page.evaluate(() => (window as any).__traceTest.completed)).toContain(2);
  await expect(tree).toContainText("Revision 3");
  await expect(tree).not.toContainText("Revision 2");
  await expect.poll(() => page.evaluate(() => (window as any).__traceTest.calls)).toBe(4);
});
