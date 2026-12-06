import { test, expect, type Page } from "@playwright/test";
import { registerAndOnboard, uniqueEmail } from "./helpers";

async function tool(page: Page, name: string, args: object) {
  const res = await page.request.post(`/api/tools/${name}`, { data: args });
  expect(res.ok()).toBeTruthy();
  return res.json();
}

/** Two people in Personal and one in a shared space, each with one fact. */
async function seed(page: Page) {
  await tool(page, "memory_write", { subject_name: "Ada Lovelace", subject_kind: "person", text: "Wrote the first published algorithm." });
  await tool(page, "memory_write", { subject_name: "Charles Babbage", subject_kind: "person", text: "Designed the Analytical Engine." });
  const team = await tool(page, "vault_create", { name: "Team" });
  await tool(page, "memory_write", { subject_name: "Grace Hopper", subject_kind: "person", text: "Built the first compiler.", vault_id: team.id });
}

test.describe("Search page", () => {
  test("the palette's last row opens every result, and a memory opens the entity it is about", async ({ page }) => {
    await registerAndOnboard(page, uniqueEmail("search"));
    await seed(page);
    await page.goto("/");
    await expect(page.getByText("Connected sources", { exact: true })).toBeVisible(); // hydrated

    await page.keyboard.press("ControlOrMeta+k");
    const palette = page.getByRole("dialog", { name: "Search", exact: true });
    await page.getByPlaceholder("Jump to a page…").fill("Analytical");
    await palette.getByRole("button", { name: /See all results for “Analytical”/ }).click();
    await expect(page).toHaveURL(/\/search\?q=Analytical$/);
    await expect(page.getByRole("searchbox", { name: "Search your memory" })).toHaveValue("Analytical");

    // The memory says who it is about and which space it is in, and opens that person at the memory.
    const memory = page.getByRole("region", { name: "Memories" }).getByRole("link", { name: /Designed the Analytical Engine/ });
    await expect(memory).toBeVisible();
    await expect(memory).toContainText("Charles Babbage");
    await expect(memory).toContainText("Personal");
    await memory.click();
    await expect(page).toHaveURL(/\/entities\?id=.+&memory=/);
  });

  test("tabs and filters narrow the results, and the address keeps the search", async ({ page }) => {
    await registerAndOnboard(page, uniqueEmail("search-filters"));
    await seed(page);

    await page.goto("/search?q=Lovelace");
    const topics = page.getByRole("region", { name: "People & topics" });
    await expect(topics.getByRole("link", { name: /Ada Lovelace/ })).toBeVisible();

    // The kind filter belongs to the people and topics tab.
    await expect(page.getByRole("combobox", { name: "Kind" })).toHaveCount(0);
    await page.getByRole("tab", { name: "People & topics" }).click();
    await expect(page).toHaveURL(/in=topics/);
    await page.getByRole("combobox", { name: "Kind" }).click();
    await page.getByRole("option", { name: "Organisation" }).click();
    await expect(page.getByText("Nothing matches “Lovelace”.")).toBeVisible();
    await expect(page).toHaveURL(/kind=organisation/);

    // A reload keeps the tab and the filter; clearing the filter brings the match back.
    await page.reload();
    await expect(page.getByText("Nothing matches “Lovelace”.")).toBeVisible();
    await page.getByRole("button", { name: "Search without filters" }).click();
    await expect(topics.getByRole("link", { name: /Ada Lovelace/ })).toBeVisible();

    // A space filter leaves out what is filed elsewhere.
    await page.getByRole("combobox", { name: "Memory space" }).click();
    await page.getByRole("option", { name: "Team" }).click();
    await expect(page.getByText("Nothing matches “Lovelace”.")).toBeVisible();
    await page.getByRole("searchbox", { name: "Search your memory" }).fill("Hopper");
    await expect(topics.getByRole("link", { name: /Grace Hopper/ })).toBeVisible();
    await expect(page).toHaveURL(/q=Hopper/);
  });

  test("asks for two letters, and leaves people out while a date is set", async ({ page }) => {
    await registerAndOnboard(page, uniqueEmail("search-edge"));
    await seed(page);

    await page.goto("/search?q=A");
    await expect(page.getByText("Type 2 or more letters.")).toBeVisible();
    await expect(page.getByRole("region", { name: "People & topics" })).toHaveCount(0);

    // Written today, so the past week holds the memory; people carry no date and are left out.
    await page.goto("/search?q=compiler&when=7");
    await expect(page.getByRole("region", { name: "Memories" }).getByText(/Built the first compiler/)).toBeVisible();
    await expect(page.getByRole("region", { name: "People & topics" })).toHaveCount(0);
    await expect(page.getByText("People and topics have no date, so they are left out while a date is set.")).toBeVisible();

    // A range that ended before the memory was written holds nothing.
    await page.goto("/search?q=compiler&when=custom&from=2020-01-01&to=2020-12-31");
    await expect(page.getByText("Nothing matches “compiler”.")).toBeVisible();
  });
  test("chats are found by their title, and a result opens that conversation", async ({ page }) => {
    await registerAndOnboard(page, uniqueEmail("search-chats"));
    await seed(page);
    // the older thread is the one searched for, so opening it is not just "the newest chat"
    for (const title of ["Harbour budget review", "Lovelace reading list"]) {
      expect((await page.request.post("/api/chat/threads", { data: { title } })).ok()).toBeTruthy();
    }

    await page.goto("/search?q=Harbour");
    const chats = page.getByRole("region", { name: "Chats" });
    await expect(chats.getByRole("link", { name: /Harbour budget review/ })).toBeVisible();
    await expect(chats.getByRole("link", { name: /Lovelace reading list/ })).toHaveCount(0);

    // Chats are in no memory space: picking one leaves them out of "All"; their own tab still lists them.
    await page.getByRole("combobox", { name: "Memory space" }).click();
    await page.getByRole("option", { name: "Team" }).click();
    await expect(page.getByText("Nothing matches “Harbour”.")).toBeVisible();
    await page.getByRole("tab", { name: "Chats" }).click();
    await expect(page).toHaveURL(/in=chats/);
    await expect(page.getByRole("combobox", { name: "Memory space" })).toHaveCount(0);
    const hit = page.getByRole("region", { name: "Chats" }).getByRole("link", { name: /Harbour budget review/ });
    await hit.click();

    await expect(page).toHaveURL(/\/chat$/);
    await expect(page.getByRole("navigation", { name: "Chat threads" }).getByRole("button", { name: /Harbour budget review/ })).toHaveAttribute("aria-current", "true");

    // and from Chat, the magnifier goes back to searching chats
    await page.getByRole("link", { name: "Search conversations" }).click();
    await expect(page).toHaveURL(/\/search\?in=chats$/);
    await expect(page.getByText("Type 2 or more letters.")).toBeVisible();
  });
});
