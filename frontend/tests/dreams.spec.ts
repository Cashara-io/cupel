import { test, expect, type Page } from "@playwright/test";
import { registerAndOnboard, uniqueEmail } from "./helpers";

// The Tidy-ups section of a space (issue #276). Runs come from agents on the real server, so each test
// answers the dreams routes itself and checks what the section makes of them.

const run = (over: Record<string, unknown> = {}) => ({
  id: "dream_run:aaa",
  user_id: "user:u1",
  user_email: "agent.owner@example.com",
  started_at: new Date(Date.now() - 12 * 60_000).toISOString(),
  ends_at: new Date(Date.now() + 18 * 60_000).toISOString(),
  changes: 3,
  undone: false,
  can_undo: true,
  ...over,
});

async function openSpace(page: Page) {
  await registerAndOnboard(page, uniqueEmail("dreams"));
  await page.goto("/vaults");
  const heading = page.getByRole("heading", { name: "Tidy-ups", level: 3 });
  if (!(await heading.isVisible({ timeout: 3000 }).catch(() => false))) {
    await page.getByRole("button", { name: /^Personal/ }).click();
  }
  await expect(heading).toBeVisible();
}

test("a space no agent has tidied says so", async ({ page }) => {
  await page.route("**/api/vaults/*/dreams", (route) => route.fulfill({ json: [] }));
  await openSpace(page);
  await expect(page.getByText("No tidy-ups yet.")).toBeVisible();
  await expect(page.getByRole("list", { name: "Tidy-ups" })).toHaveCount(0);
});

test("a tidy-up lists who ran it and how many changes, and Undo reverts it and says what was left", async ({ page }) => {
  let undone = false;
  const undoCalls: string[] = [];
  await page.route("**/api/vaults/*/dreams", (route) => route.fulfill({ json: [run(undone ? { undone: true, can_undo: false } : {})] }));
  await page.route("**/api/vaults/*/dreams/*/undo", async (route) => {
    undoCalls.push(route.request().url());
    undone = true;
    await route.fulfill({
      json: { run_id: "dream_run:aaa", undone: 2, skipped: [{ change: "name", id: "person:loner", reason: "It was changed by someone else since." }] },
    });
  });
  await openSpace(page);
  const list = page.getByRole("list", { name: "Tidy-ups" });
  await expect(list.getByText("agent.owner@example.com")).toBeVisible();
  await expect(list.getByText(/3 changes/)).toBeVisible();

  await list.getByRole("button", { name: "Undo the tidy-up by agent.owner@example.com" }).click();
  await expect(page.getByText("Undone: 2 changes reverted, 1 change left as it is because someone changed it since.")).toBeVisible();
  expect(undoCalls).toHaveLength(1);
  expect(undoCalls[0]).toMatch(/\/dreams\/dream_run(%3A|:)aaa\/undo$/);
  // the list refetches: the run is marked undone and has no button
  await expect(list.getByText(/undone/)).toBeVisible();
  await expect(list.getByRole("button", { name: /Undo/ })).toHaveCount(0);
});

test("someone who may not undo a tidy-up sees no Undo button, and a failed undo says so", async ({ page }) => {
  await page.route("**/api/vaults/*/dreams", (route) =>
    route.fulfill({ json: [run({ id: "dream_run:bbb", can_undo: false }), run({ id: "dream_run:ccc", changes: 0 })] }),
  );
  await page.route("**/api/vaults/*/dreams/*/undo", (route) => route.fulfill({ status: 400, json: { detail: "This dream was already undone.", code: "validation.invalid" } }));
  await openSpace(page);
  const list = page.getByRole("list", { name: "Tidy-ups" });
  await expect(list.getByText(/no changes/)).toBeVisible();
  await expect(list.getByRole("button", { name: /Undo/ })).toHaveCount(1);
  await list.getByRole("button", { name: /Undo/ }).click();
  await expect(page.getByRole("region", { name: "Tidy-ups" }).getByRole("alert")).toContainText("already undone");
});
