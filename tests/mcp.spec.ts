import { test, expect } from "@playwright/test";

test("MCP page groups tool usage per Agent and server", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("agentlens.locale", "en-US"));
  await page.goto("http://127.0.0.1:1421");
  await page
    .getByRole("navigation", { name: "Main navigation" })
    .getByRole("button", { name: "MCP", exact: true })
    .click();
  await expect(page.getByRole("heading", { name: "MCP", exact: true })).toBeVisible();
  const usage = page.getByRole("region", { name: "MCP tool usage" });
  await expect(usage.locator(".mcp-server-row").first()).toContainText("github");
  await expect(usage.locator('[data-tool="claude:github.search_code"]')).toContainText("45");
  await expect(usage.getByRole("columnheader")).toHaveCount(6);
  await page.getByRole("button", { name: "Show extra metrics" }).click();
  await expect(usage.getByRole("columnheader")).toHaveCount(9);
  await page.getByRole("button", { name: "Hide extra metrics" }).click();

  const github = page.getByRole("button", { name: "Toggle server github for Claude Code" });
  await github.click();
  await expect(github).toHaveAttribute("aria-expanded", "false");
  await expect(usage.locator('[data-tool="claude:github.search_code"]')).toHaveCount(0);
  await github.click();
  await page.getByRole("combobox", { name: "Sort MCP tools" }).click();
  await page.getByRole("option", { name: "Slowest P95", exact: true }).click();
  await expect(usage.locator("[data-tool]").first()).toHaveAttribute(
    "data-tool",
    "claude:playwright.browser_navigate",
  );
  await page.getByRole("button", { name: "Errors & missing results" }).click();
  await expect(usage.locator('[data-tool="claude:docs.search"]')).toHaveCount(0);
  await page.getByRole("button", { name: "Errors & missing results" }).click();

  await page.getByRole("tab", { name: "Codex", exact: true }).click();
  await expect(usage.locator(".mcp-server-row")).toHaveCount(2);
  await expect(usage.locator('[data-tool="codex:node_repl.js"]')).toBeVisible();
  await expect(usage).not.toContainText("sessions used MCP");

  await page.getByRole("combobox", { name: "MCP time range" }).click();
  await page.getByRole("option", { name: "Last 24 hours", exact: true }).click();
  await expect(usage.locator('[data-tool="codex:node_repl.js"]')).toContainText("4");
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
  ).toBeTruthy();
  await page.screenshot({ path: "artifacts/screenshots/mcp.png", animations: "disabled" });
});

test("MCP page renders Chinese labels", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("agentlens.locale", "zh-CN"));
  await page.goto("http://127.0.0.1:1421");
  await page
    .getByRole("navigation", { name: "主导航" })
    .getByRole("button", { name: "MCP 工具", exact: true })
    .click();
  await expect(page.getByRole("heading", { name: "MCP 工具使用情况" })).toBeVisible();
  await expect(page.getByRole("columnheader", { name: "调用次数" })).toBeVisible();
  await expect(page.locator(".mcp-strip")).toContainText("错误率");
  await page.setViewportSize({ width: 900, height: 800 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
  ).toBeTruthy();
  await page.screenshot({
    path: "artifacts/screenshots/mcp-zh-compact.png",
    animations: "disabled",
  });
});
