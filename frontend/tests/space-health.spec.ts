import { test, expect, type Page } from "@playwright/test";
import { registerAndOnboard, uniqueEmail } from "./helpers";

// The Health section of a space (issue #271). The report comes from a background job on the real
// server, so each test answers the health route itself and checks what the section makes of it.

const READY = {
  status: "ready",
  vault: "vault:x",
  computed_at: new Date(Date.now() - 5 * 60_000).toISOString(),
  change_seq: 12,
  ontology_seq: 3,
  thin: { total: 1, examples: [{ id: "person:thinny", name: "Thinny", kind: "person" }] },
  no_links: {
    total: 1234,
    examples: [
      { id: "person:loner", name: "Loner", kind: "person" },
      { id: "entity:orders", name: "Orders", kind: "db" },
    ],
  },
  stuck_summary: { total: 0, examples: [], note: "Summaries are not being built: no chat model" },
  structural: {
    dangling_memories: { count: 2, capped: false, ids: ["memory:aaa", "memory:bbb"] },
    misfiled_memories: { count: 0, capped: false, ids: [] },
    dangling_relations: { count: 0, capped: false, ids: [] },
    change_log: { count: 1, behind: true, top: 40, counter: 12 },
  },
};

const CLEAR = {
  ...READY,
  thin: { total: 0, examples: [] },
  no_links: { total: 0, examples: [] },
  structural: {
    dangling_memories: { count: 0, capped: false, ids: [] },
    misfiled_memories: { count: 0, capped: false, ids: [] },
    dangling_relations: { count: 0, capped: false, ids: [] },
    change_log: { count: 0, behind: false, top: 40, counter: 40 },
  },
};

async function openSpace(page: Page, health: unknown) {
  await page.route("**/api/vaults/*/health", (route) => route.fulfill({ json: health }));
  await registerAndOnboard(page, uniqueEmail("health"));
  await page.goto("/vaults");
  const heading = page.getByRole("heading", { name: "Health", level: 3 });
  if (!(await heading.isVisible({ timeout: 3000 }).catch(() => false))) {
    await page.getByRole("button", { name: /^Personal/ }).click();
  }
  await expect(heading).toBeVisible();
}

test("a space's health shows each check with its total, folded until opened", async ({ page }) => {
  await openSpace(page, READY);
  const checks = page.getByRole("list", { name: "Health checks" });
  await expect(checks.getByText("No links", { exact: true })).toBeVisible();
  await expect(checks.getByText("1,234")).toBeVisible(); // the full total, though only some examples are kept
  await expect(page.getByText(/Checked \d+m ago/)).toBeVisible();
  await expect(checks.getByText("Summaries are not being built: no chat model")).toBeVisible();

  // entity examples link to the entity
  await expect(page.getByRole("link", { name: "Loner" })).toHaveCount(0);
  await checks.getByRole("button", { name: /No links/ }).click();
  await expect(page.getByRole("link", { name: "Loner" })).toHaveAttribute("href", /\/entities\?id=person%3Aloner/);
  await expect(page.getByText("and 1,232 more")).toBeVisible();

  // structural examples are record ids as text, and the counter problem is one line with no link
  await checks.getByRole("button", { name: /Memories with no entity/ }).click();
  await expect(page.getByText("memory:aaa")).toBeVisible();
  await expect(page.getByRole("link", { name: "memory:aaa" })).toHaveCount(0);
  await expect(checks.getByText("The change log counter (12) is behind the log (40).")).toBeVisible();
});

test("a space with no report yet says it is being checked", async ({ page }) => {
  await openSpace(page, { status: "pending" });
  await expect(page.getByText("Checking this space…")).toBeVisible();
  await expect(page.getByRole("list", { name: "Health checks" })).toHaveCount(0);
});

test("a space where every check is empty says nothing needs attention", async ({ page }) => {
  await openSpace(page, CLEAR);
  await expect(page.getByText("Nothing needs attention")).toBeVisible();
  await expect(page.getByRole("list", { name: "Health checks" })).toHaveCount(0);
  // the skipped check is still explained
  await expect(page.getByText("Summaries are not being built: no chat model")).toBeVisible();
});

// Missing links and likely duplicates (issue #272).

const alice = { id: "person:alice", name: "Alice", kind: "person", aliases: [] as string[] };
const acme = { id: "organisation:acme", name: "Acme Pty", kind: "organisation", aliases: ["Acme"] };
const MISSING = {
  total: 1,
  capped: false,
  skipped_names: 0,
  examples: [{ from: alice, to: acme, fact: { id: "memory:f1", text: "Alice works with Acme Pty on the new roof" } }],
};
const DUPLICATES = {
  total: 1,
  capped: false,
  examples: [{ left: { id: "person:bob", name: "Bob", kind: "person", aliases: [] }, right: { id: "person:robert", name: "Robert", kind: "person", aliases: ["Bob"] } }],
};

test("a missing link needs a label to link, and the pair is gone once linked", async ({ page }) => {
  let linked = false;
  const related: unknown[] = [];
  await page.route("**/api/entities/*/relations", async (route) => {
    related.push(route.request().postDataJSON());
    linked = true;
    await route.fulfill({ json: { id: "relates_to:x", from_id: alice.id, to_id: acme.id, label: "works with" } });
  });
  await page.route("**/api/vaults/*/health", (route) =>
    route.fulfill({ json: { ...CLEAR, missing_link: linked ? { ...MISSING, total: 0, examples: [] } : MISSING, likely_duplicate: DUPLICATES } }),
  );
  await registerAndOnboard(page, uniqueEmail("health-link"));
  await page.goto("/vaults");
  const heading = page.getByRole("heading", { name: "Health", level: 3 });
  if (!(await heading.isVisible({ timeout: 3000 }).catch(() => false))) {
    await page.getByRole("button", { name: /^Personal/ }).click();
  }
  const checks = page.getByRole("list", { name: "Health checks" });
  await checks.getByRole("button", { name: /Missing links/ }).click();
  await expect(page.getByText("Alice works with Acme Pty on the new roof")).toBeVisible();
  await expect(page.getByRole("link", { name: "Alice" })).toHaveAttribute("href", /\/entities\?id=person%3Aalice/);

  // the label is required: an empty submit says so and sends nothing
  await page.getByRole("button", { name: "Link them" }).click();
  await page.getByRole("button", { name: "Link", exact: true }).click();
  await expect(page.getByRole("alert").filter({ hasText: "Say how they are related" })).toBeVisible();
  expect(related).toHaveLength(0);

  await page.getByPlaceholder("works with, supplies, part of…").fill("works with");
  await page.getByRole("button", { name: "Link", exact: true }).click();
  await expect(page.getByText("Alice works with Acme Pty on the new roof")).toHaveCount(0);
  expect(related).toEqual([{ to_id: acme.id, label: "works with" }]);

  // duplicates show both names as links, with no merge button
  await checks.getByRole("button", { name: /Likely duplicates/ }).click();
  await expect(page.getByRole("link", { name: "Bob" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Robert" })).toBeVisible();
  await expect(page.getByRole("button", { name: /merge/i })).toHaveCount(0);
});
