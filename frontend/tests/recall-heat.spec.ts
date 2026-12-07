import { test, expect } from "@playwright/test";
import { registerAndOnboard, uniqueEmail } from "./helpers";

test.describe("Rank what I use higher", () => {
  test("the Settings switch saves and survives a reload", async ({ page }) => {
    await registerAndOnboard(page, uniqueEmail("heat"));
    await page.goto("/settings?tab=recall");
    const toggle = page.getByRole("switch", { name: "Rank what I use higher" });
    await expect(toggle).toBeChecked(); // on by default

    await toggle.click();
    await expect(toggle).not.toBeChecked();
    await expect.poll(async () => (await (await page.request.get("/api/settings")).json()).personalise_ranking).toBe(false);

    await page.reload();
    await expect(page.getByRole("switch", { name: "Rank what I use higher" })).not.toBeChecked();

    await page.getByRole("switch", { name: "Rank what I use higher" }).click();
    await expect(page.getByRole("switch", { name: "Rank what I use higher" })).toBeChecked();
    await expect.poll(async () => (await (await page.request.get("/api/settings")).json()).personalise_ranking).toBe(true);
  });
});
