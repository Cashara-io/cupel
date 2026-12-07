import { test, expect, type Browser, type Page } from "@playwright/test";
import { registerAndOnboard, uniqueEmail } from "./helpers";

// "Add directly" beside "Send invite" in a shared space's Members section (#278), against the real backend.
// The colleague is added with no invitation to accept: no "Pending" row, and the space is on their list at once.

async function newUser(browser: Browser, prefix: string): Promise<{ page: Page; email: string }> {
  const page = await (await browser.newContext()).newPage();
  const email = uniqueEmail(prefix);
  await registerAndOnboard(page, email);
  return { page, email };
}

async function openNewSpace(page: Page, name: string) {
  await page.goto("/vaults");
  await page.getByRole("button", { name: "Create space" }).click();
  await page.getByLabel(/^Name the space/).fill(name);
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await page.getByRole("button", { name: new RegExp(`^${name}`) }).click();
}

test.describe("adding someone to a shared space directly", () => {
  test("an owner adds a colleague, who is in at once with nothing to accept", async ({ browser }) => {
    const owner = await newUser(browser, "directowner");
    const bob = await newUser(browser, "directbob");
    const name = `Direct ${Date.now()}`;
    await openNewSpace(owner.page, name);

    await owner.page.getByPlaceholder("person@example.com").fill(bob.email);
    await owner.page.getByRole("button", { name: "Add someone directly" }).click();
    await expect(owner.page.getByRole("status").filter({ hasText: "is in this space now" })).toBeVisible();
    await expect(owner.page.getByPlaceholder("person@example.com")).toHaveValue("");
    // a member, listed with the others, and not waiting on an answer
    await expect(owner.page.getByRole("list", { name: "People in this space" }).getByText(bob.email)).toBeVisible();
    await expect(owner.page.getByRole("list", { name: "Invitations not answered yet" })).toHaveCount(0);

    // bob has the space on his list without joining, and no invitation waiting
    await bob.page.goto("/vaults");
    await expect(bob.page.getByRole("button", { name: new RegExp(`^${name}`) })).toBeVisible();
    await expect(bob.page.getByRole("button", { name: "Join" })).toHaveCount(0);
  });

  test("the refusals say what to do, and add nobody", async ({ browser }) => {
    const owner = await newUser(browser, "directrefuse");
    const bob = await newUser(browser, "directbob2");
    const name = `Refuse ${Date.now()}`;
    await openNewSpace(owner.page, name);
    const box = owner.page.getByPlaceholder("person@example.com");
    const add = owner.page.getByRole("button", { name: "Add someone directly" });

    // no account with that address
    await box.fill(uniqueEmail("nobody"));
    await add.click();
    await expect(owner.page.getByRole("alert").filter({ hasText: "No one with this email has an account here yet" })).toBeVisible();

    // not an address at all: the button does nothing until it is one
    await box.fill("not-an-email");
    await add.click();
    await expect(owner.page.getByText("That isn't an email address")).toBeVisible();

    // already in
    await box.fill(bob.email);
    await add.click();
    await expect(owner.page.getByRole("status").filter({ hasText: "is in this space now" })).toBeVisible();
    await box.fill(bob.email);
    await add.click();
    await expect(owner.page.getByRole("alert").filter({ hasText: "already in this space" })).toBeVisible();

    // someone with an invitation waiting is not turned into a member behind their back
    const dan = await newUser(browser, "directdan");
    await box.fill(dan.email);
    await owner.page.getByRole("button", { name: "Send invite" }).click();
    await expect(owner.page.getByRole("list", { name: "Invitations not answered yet" })).toBeVisible();
    await box.fill(dan.email);
    await add.click();
    await expect(owner.page.getByRole("alert").filter({ hasText: "invitation waiting" })).toBeVisible();
  });

  test("a plain member sees no way to add anyone, and the server refuses them too", async ({ browser }) => {
    const owner = await newUser(browser, "directmemberowner");
    const bob = await newUser(browser, "directmember");
    const carol = await newUser(browser, "directcarol");
    const name = `Members ${Date.now()}`;
    await openNewSpace(owner.page, name);
    await owner.page.getByPlaceholder("person@example.com").fill(bob.email);
    await owner.page.getByRole("button", { name: "Add someone directly" }).click();
    await expect(owner.page.getByRole("status").filter({ hasText: "is in this space now" })).toBeVisible();

    await bob.page.goto("/vaults");
    await bob.page.getByRole("button", { name: new RegExp(`^${name}`) }).click();
    await expect(bob.page.getByRole("list", { name: "People in this space" })).toBeVisible();
    await expect(bob.page.getByRole("button", { name: "Add someone directly" })).toHaveCount(0);
    await expect(bob.page.getByRole("button", { name: "Send invite" })).toHaveCount(0);

    // the same call by hand is refused
    const list = await (await bob.page.request.get("/api/vaults")).json();
    const space = list.results.find((v: { name: string }) => v.name === name);
    const res = await bob.page.request.post(`/api/vaults/${space.id}/direct-members`, { data: { email: carol.email } });
    expect(res.status()).toBe(403);
  });
});
